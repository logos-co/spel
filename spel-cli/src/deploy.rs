//! `spel deploy`, `spel upgrade`, `spel finalize`: put a program on chain through LEZ's
//! `program_loader`, and change it later.
//!
//! Since LEZ v0.2.5 there is no `wallet deploy-program`. A program is a chain of
//! segment accounts holding its bytecode plus a header account pointing at the
//! chain, and the program is addressed by that header account from then on. The
//! wallet's `program-loader deploy` does the upload but takes every account as an
//! argument, so a caller first has to create one header and exactly
//! `ceil(len / MAX_SEGMENT_DATA_LEN)` segment accounts by hand. This command does
//! that bookkeeping and prints the header address.
//!
//! An upgrade uploads a fresh segment chain (segments are write-once) and rewrites the header to
//! point at it (`UpdateHeader`), so the address stays. The header's key signs, so only the wallet
//! that deployed the program can upgrade it, and only while the header isn't immutable.
//! Finalizing rewrites the header with its current chain and `immutable` set: the code stays,
//! and no upgrade is possible after it.

use std::path::Path;
use std::process;

use lee::program::Program;
use lee::AccountId;
use lee_core::program::{ProgramHeader, ProgramId};
use program_loader_core::{
    loadable_memory, MAX_LOADABLE_MEMORY, MAX_LOAD_SEGMENTS, MAX_PROGRAM_SEGMENTS,
    MAX_SEGMENT_DATA_LEN,
};
use wallet::program_facades::program_loader::ProgramLoader;
use wallet::WalletCore;

use crate::hex::{decode_bytes_32, hex_encode};
use crate::private::program_header;
use crate::send::Wallet;

pub const DEPLOY_USAGE: &str =
    "Usage: spel deploy [BINARY] --fee-payer <ADDRESS> [--immutable] [--no-save]";
pub const UPGRADE_USAGE: &str =
    "Usage: spel [--program <NAME|ADDRESS>] upgrade [BINARY] --fee-payer <ADDRESS> [--immutable]";
pub const FINALIZE_USAGE: &str =
    "Usage: spel [--program <NAME|ADDRESS>] finalize --fee-payer <ADDRESS>";

/// Segment accounts `program_loader` needs for a program binary.
///
/// The loader segments the *user ELF* inside a packaged `.bin` (the R0BF container also holds
/// the kernel), so the count is taken over that, not over the whole file. A file that is not a
/// packaged binary is counted as is.
fn segments_for(bytes: &[u8]) -> usize {
    match risc0_binfmt::ProgramBinary::decode(bytes) {
        Ok(binary) => segment_count(binary.user_elf.len()),
        Err(_) => segment_count(bytes.len()),
    }
}

/// Why `program_loader` would refuse to load `bytes`, if it would: since LEZ v0.4.1 it refuses a
/// user ELF with more than `MAX_LOAD_SEGMENTS` `PT_LOAD` segments or more than
/// `MAX_LOADABLE_MEMORY` bytes of loadable memory. It finds out only when it creates or rewrites
/// the header, after every segment is written and paid for, so this is checked first.
///
/// A file that isn't a packaged binary isn't checked: the wallet refuses it before sending
/// anything.
fn load_refusal(bytes: &[u8]) -> Option<String> {
    let binary = risc0_binfmt::ProgramBinary::decode(bytes).ok()?;
    let Some((segments, memory)) = loadable_memory(binary.user_elf) else {
        return Some("its program headers don't parse, so program_loader can't load it".into());
    };
    if segments > MAX_LOAD_SEGMENTS {
        return Some(format!(
            "it has {segments} PT_LOAD segments, over program_loader's cap of {MAX_LOAD_SEGMENTS}"
        ));
    }
    (memory > MAX_LOADABLE_MEMORY).then(|| {
        format!(
            "it loads {memory} bytes of memory, over program_loader's cap of \
             {MAX_LOADABLE_MEMORY} bytes ({} MiB)",
            MAX_LOADABLE_MEMORY >> 20
        )
    })
}

/// Number of segment accounts `program_loader` needs for a binary of `len` bytes.
pub fn segment_count(len: usize) -> usize {
    len.div_ceil(MAX_SEGMENT_DATA_LEN)
}

/// An ImageID as `program-id --format hex` prints it: its words' little-endian bytes.
pub(crate) fn image_hex(id: &ProgramId) -> String {
    let bytes: Vec<u8> = id.iter().flat_map(|w| w.to_le_bytes()).collect();
    hex_encode(&bytes)
}

fn fail(message: impl std::fmt::Display) -> ! {
    eprintln!("❌ {message}");
    process::exit(1);
}

/// Read `binary` and count its segments, refusing an empty file or one over the loader's caps.
fn read_binary(binary: &Path) -> (Vec<u8>, usize) {
    let bytes = std::fs::read(binary).unwrap_or_else(|e| {
        fail(format!(
            "Cannot read program binary '{}': {}",
            binary.display(),
            e
        ))
    });
    if bytes.is_empty() {
        fail(format!("Program binary '{}' is empty", binary.display()));
    }
    let n_segments = segments_for(&bytes);
    if n_segments > MAX_PROGRAM_SEGMENTS {
        fail(format!(
            "'{}' is {} bytes: {} segments of {} bytes, over program_loader's cap of {}",
            binary.display(),
            bytes.len(),
            n_segments,
            MAX_SEGMENT_DATA_LEN,
            MAX_PROGRAM_SEGMENTS
        ));
    }
    if let Some(refusal) = load_refusal(&bytes) {
        fail(format!(
            "'{}': {refusal}. Nothing was sent",
            binary.display()
        ));
    }
    (bytes, n_segments)
}

/// The funded account paying for a loader command's transactions.
fn payer(command: &str, fee_payer: Option<&str>) -> AccountId {
    match fee_payer {
        Some(raw) => AccountId::new(
            decode_bytes_32(raw).unwrap_or_else(|e| fail(format!("--fee-payer '{raw}': {e}"))),
        ),
        None => {
            eprintln!("❌ spel {command} needs --fee-payer <ADDRESS>.");
            eprintln!("   The header and segment accounts hold nothing, so a funded account in");
            eprintln!("   this wallet has to pay for the transactions.");
            process::exit(1);
        },
    }
}

fn open_wallet() -> Wallet {
    WalletCore::from_env().unwrap_or_else(|e| {
        eprintln!("❌ Failed to initialize wallet: {:?}", e);
        eprintln!("   Set LEE_WALLET_HOME_DIR environment variable");
        process::exit(1);
    })
}

/// Create `n` fresh public accounts for segments and save them before anything is uploaded:
/// once a segment lands it is claimed for good, and its key has to survive a failed upload.
fn new_segments(wallet: &mut Wallet, n: usize) -> Vec<AccountId> {
    let segments = (0..n)
        .map(|_| wallet.create_new_account_public(None).0)
        .collect();
    wallet.store_persistent_data().unwrap_or_else(|e| {
        fail(format!(
            "Failed to save the new accounts to the wallet: {e:?}"
        ))
    });
    segments
}

/// Deploy `binary`, print its program address on stdout and return it. Everything else,
/// including what the wallet library prints, goes to stderr, so
/// `ADDR=$(spel deploy ...)` works.
///
/// The header and segment accounts are created fresh in the wallet and hold
/// nothing, so they cannot pay their own fees: `fee_payer` names a funded account
/// in the same wallet that pays for every segment and header transaction.
pub async fn deploy_command(binary: &Path, fee_payer: Option<&str>, immutable: bool) -> AccountId {
    let (bytes, n_segments) = read_binary(binary);
    // What the header should say once deployed. A file that isn't a program binary is left to
    // the loader to refuse.
    let expected = Program::new(bytes.clone().into())
        .ok()
        .map(|program| program.id());
    let payer = payer("deploy", fee_payer);

    // The wallet prints progress (whole transactions, storage paths) on stdout.
    // Send it to stderr for the rest of the deploy, so stdout carries nothing
    // but the address printed at the end.
    let quiet = StdoutToStderr::new();

    let mut wallet_core = open_wallet();
    let (header, _) = wallet_core.create_new_account_public(None);
    let segments = new_segments(&mut wallet_core, n_segments);

    eprintln!(
        "📦 Deploying {} ({} bytes, {} segment{}), fee payer {}",
        binary.display(),
        bytes.len(),
        n_segments,
        plural(n_segments),
        payer
    );
    eprintln!("   header account: {}", header);

    let address = ProgramLoader(&wallet_core)
        .deploy(header, &segments, bytes, immutable, Some(payer))
        .await
        .unwrap_or_else(|e| fail(format!("Deploy failed: {e:?}")));
    // The loader waits for each transaction's inclusion, not that it applied: a header
    // transaction that landed reverted leaves no program at the address. Check before reporting
    // success (and before spel.toml records it).
    let deployed = program_header(&wallet_core, address).await.ok();
    if let Some(refusal) = deployed_refusal(address, deployed.as_ref(), expected, immutable) {
        fail(refusal);
    }

    drop(quiet);
    eprintln!("✅ Program deployed at {address}.");
    println!("{address}");
    address
}

/// Why `address` doesn't hold the program just deployed, if it doesn't: no header (the header
/// transaction didn't apply), or a header with another ImageID or mutability.
fn deployed_refusal(
    address: AccountId,
    header: Option<&ProgramHeader>,
    expected: Option<ProgramId>,
    immutable: bool,
) -> Option<String> {
    let Some(header) = header else {
        return Some(format!(
            "the deploy's transactions were included, but {address} holds no program header: the \
             header transaction didn't apply (reverted?). Nothing was deployed; deploy again"
        ));
    };
    if expected.is_some_and(|image| image != header.image_id) {
        return Some(format!(
            "{address} holds ImageID {}, not the deployed binary's",
            image_hex(&header.image_id)
        ));
    }
    (header.immutable != immutable).then(|| {
        format!(
            "{address}'s header says immutable = {}, not what was deployed",
            header.immutable
        )
    })
}

fn plural(n: usize) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

/// Why the header at `program` can't be rewritten by this wallet, if it can't: it's immutable,
/// or the wallet doesn't hold its key (the program was deployed from another wallet).
fn rewrite_refusal(program: AccountId, header: &ProgramHeader, holds_key: bool) -> Option<String> {
    if header.immutable {
        return Some(format!(
            "program {program} is immutable: its code can't change"
        ));
    }
    if !holds_key {
        return Some(format!(
            "this wallet doesn't hold the key of program {program}'s header, which has to sign: \
             only the wallet that deployed it can change it"
        ));
    }
    None
}

/// Why uploading `new_image` over a header holding `current` is pointless, if it is.
fn same_code(current: &ProgramId, new_image: &ProgramId, immutable: bool) -> Option<String> {
    (current == new_image).then(|| {
        let instead = if immutable {
            "; to make it immutable as it is, run `spel finalize`"
        } else {
            ""
        };
        format!(
            "the binary is the code already deployed (ImageID {}){instead}",
            image_hex(current)
        )
    })
}

/// The header at `program`, refused unless this wallet can rewrite it.
async fn rewritable_header(wallet: &Wallet, program: AccountId) -> ProgramHeader {
    let header = program_header(wallet, program)
        .await
        .unwrap_or_else(|e| fail(e));
    let holds_key = wallet.get_account_initial_key(program).is_some();
    if let Some(refusal) = rewrite_refusal(program, &header, holds_key) {
        fail(refusal);
    }
    header
}

fn program_address(command: &str, program: Option<&str>, usage: &str) -> AccountId {
    let Some(raw) = program else {
        eprintln!("❌ spel {command} needs the program: --program <NAME|ADDRESS>, or a spel.toml");
        eprintln!("   program with an `address`.");
        eprintln!("   {usage}");
        process::exit(1);
    };
    AccountId::new(decode_bytes_32(raw).unwrap_or_else(|e| fail(format!("program '{raw}': {e}"))))
}

/// Upload `binary` as the new code of the deployed `program`, keeping its address.
///
/// Before paying for anything, the header is checked: it must exist, be mutable, and its key be
/// in this wallet; and the binary must differ from the deployed code.
pub async fn upgrade_command(
    binary: &Path,
    program: Option<&str>,
    fee_payer: Option<&str>,
    immutable: bool,
) {
    let program = program_address("upgrade", program, UPGRADE_USAGE);
    let (bytes, n_segments) = read_binary(binary);
    let new_image = Program::new(bytes.clone().into())
        .unwrap_or_else(|e| {
            fail(format!(
                "{} is not a program binary: {e:?}",
                binary.display()
            ))
        })
        .id();
    let payer = payer("upgrade", fee_payer);

    let quiet = StdoutToStderr::new();
    let mut wallet_core = open_wallet();
    let header = rewritable_header(&wallet_core, program).await;
    if let Some(refusal) = same_code(&header.image_id, &new_image, immutable) {
        fail(refusal);
    }
    let segments = new_segments(&mut wallet_core, n_segments);

    eprintln!(
        "📦 Upgrading program {program} with {} ({} bytes, {} segment{}), fee payer {payer}",
        binary.display(),
        bytes.len(),
        n_segments,
        plural(n_segments),
    );
    eprintln!(
        "   ImageID {} → {}",
        image_hex(&header.image_id),
        image_hex(&new_image)
    );

    ProgramLoader(&wallet_core)
        .update(program, &segments, bytes, immutable, Some(payer))
        .await
        .unwrap_or_else(|e| fail(format!("Upgrade failed: {e:?}")));
    let after = program_header(&wallet_core, program)
        .await
        .unwrap_or_else(|e| fail(e));
    if after.image_id != new_image {
        fail(format!(
            "program {program} still runs ImageID {} after the upgrade",
            image_hex(&after.image_id)
        ));
    }

    drop(quiet);
    eprintln!("✅ Program {program} upgraded; its address is unchanged.");
    if immutable {
        eprintln!("   It is now immutable: it can't be upgraded again.");
    }
    eprintln!("   Group private PDAs derived from now on use the new ImageID: one derived");
    eprintln!("   afresh gets another address; those already registered keep working.");
    println!("{program}");
}

/// Make the deployed `program` immutable, keeping its code.
pub async fn finalize_command(program: Option<&str>, fee_payer: Option<&str>) {
    let program = program_address("finalize", program, FINALIZE_USAGE);
    let payer = payer("finalize", fee_payer);

    let quiet = StdoutToStderr::new();
    let wallet_core = open_wallet();
    let header = rewritable_header(&wallet_core, program).await;
    eprintln!(
        "🔒 Making program {program} immutable (ImageID {}), fee payer {payer}",
        image_hex(&header.image_id)
    );

    let loader = ProgramLoader(&wallet_core);
    let tx = loader
        .update_header(program, header.program_first_segment, true, Some(payer))
        .await
        .unwrap_or_else(|e| fail(format!("Finalize failed: {e:?}")));
    wallet_core
        .poll_transaction(tx)
        .await
        .unwrap_or_else(|e| fail(format!("The finalize transaction wasn't included: {e:#}")));
    let after = program_header(&wallet_core, program)
        .await
        .unwrap_or_else(|e| fail(e));
    if !after.immutable {
        fail(format!(
            "program {program} is still mutable after the finalize transaction"
        ));
    }

    drop(quiet);
    eprintln!("✅ Program {program} is immutable: it can't be upgraded any more.");
    println!("{program}");
}

/// Points file descriptor 1 at stderr until dropped, then restores it.
/// A no-op where that isn't possible (non-Unix, or dup failing).
pub(crate) struct StdoutToStderr {
    #[cfg(unix)]
    saved: Option<i32>,
}

impl StdoutToStderr {
    pub(crate) fn new() -> Self {
        use std::io::Write as _;
        // Best effort: a failed flush only reorders output between the streams.
        std::io::stdout().flush().ok();
        #[cfg(unix)]
        {
            // SAFETY: dup/dup2/close on the process's own standard descriptors.
            let saved = unsafe {
                let saved = libc::dup(1);
                if saved >= 0 && libc::dup2(2, 1) < 0 {
                    libc::close(saved);
                    -1
                } else {
                    saved
                }
            };
            Self {
                saved: (saved >= 0).then_some(saved),
            }
        }
        #[cfg(not(unix))]
        Self {}
    }
}

impl Drop for StdoutToStderr {
    fn drop(&mut self) {
        use std::io::Write as _;
        // Best effort: a failed flush only reorders output between the streams.
        std::io::stdout().flush().ok();
        #[cfg(unix)]
        if let Some(saved) = self.saved.take() {
            // SAFETY: restores the descriptor saved in `new`.
            unsafe {
                libc::dup2(saved, 1);
                libc::close(saved);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments_are_counted_over_the_user_elf_not_the_kernel() {
        let user_elf = vec![1u8; MAX_SEGMENT_DATA_LEN * 2 - 10];
        let kernel = vec![2u8; MAX_SEGMENT_DATA_LEN];
        let packaged = risc0_binfmt::ProgramBinary::new(&user_elf, &kernel).encode();
        assert!(
            segment_count(packaged.len()) > 2,
            "the whole file spills over"
        );
        assert_eq!(segments_for(&packaged), 2);
        // Not a packaged binary: counted as is.
        assert_eq!(segments_for(&user_elf), 2);
    }

    /// An ELF32 whose program headers are `headers`: each a `p_type` and a `p_memsz`.
    fn elf(headers: &[(u32, u32)]) -> Vec<u8> {
        const HEADER: usize = 52;
        const ENTRY: usize = 32;
        let mut elf = vec![0u8; HEADER];
        elf[..4].copy_from_slice(b"\x7fELF");
        elf[28..32].copy_from_slice(&(HEADER as u32).to_le_bytes());
        elf[42..44].copy_from_slice(&(ENTRY as u16).to_le_bytes());
        elf[44..46].copy_from_slice(&(headers.len() as u16).to_le_bytes());
        for (p_type, p_memsz) in headers {
            let mut entry = [0u8; ENTRY];
            entry[..4].copy_from_slice(&p_type.to_le_bytes());
            entry[20..24].copy_from_slice(&p_memsz.to_le_bytes());
            elf.extend_from_slice(&entry);
        }
        elf
    }

    fn packaged(user_elf: &[u8]) -> Vec<u8> {
        risc0_binfmt::ProgramBinary::new(user_elf, &[2u8; 64]).encode()
    }

    const PT_LOAD: u32 = 1;

    #[test]
    fn a_program_within_the_loader_caps_is_not_refused() {
        let memory = u32::try_from(MAX_LOADABLE_MEMORY).unwrap();
        let mut headers = vec![(PT_LOAD, memory / 8); MAX_LOAD_SEGMENTS];
        // Other program headers don't count.
        headers.push((2, memory));
        assert_eq!(load_refusal(&packaged(&elf(&headers))), None);
        // A real program.
        assert_eq!(load_refusal(::programs::fee().elf()), None);
    }

    #[test]
    fn more_load_segments_than_the_loader_caps_are_refused() {
        let headers = vec![(PT_LOAD, 1); MAX_LOAD_SEGMENTS + 1];
        let refusal = load_refusal(&packaged(&elf(&headers))).unwrap();
        assert!(refusal.contains("9 PT_LOAD segments"), "{refusal}");
    }

    #[test]
    fn more_loadable_memory_than_the_loader_caps_is_refused() {
        let memory = u32::try_from(MAX_LOADABLE_MEMORY).unwrap();
        let headers = [(PT_LOAD, memory), (PT_LOAD, 1)];
        let refusal = load_refusal(&packaged(&elf(&headers))).unwrap();
        assert!(refusal.contains("4 MiB"), "{refusal}");
    }

    #[test]
    fn a_user_elf_whose_headers_do_not_parse_is_refused() {
        let refusal = load_refusal(&packaged(&[1u8; 10])).unwrap();
        assert!(refusal.contains("don't parse"), "{refusal}");
        // Not a packaged binary: the wallet refuses it, not this check.
        assert_eq!(load_refusal(&[1u8; 10]), None);
    }

    const PROGRAM: AccountId = AccountId::new([7; 32]);

    fn header(immutable: bool) -> ProgramHeader {
        ProgramHeader {
            image_id: [1; 8],
            program_first_segment: AccountId::new([8; 32]),
            immutable,
        }
    }

    #[test]
    fn a_mutable_header_whose_key_the_wallet_holds_can_be_rewritten() {
        assert_eq!(rewrite_refusal(PROGRAM, &header(false), true), None);
    }

    #[test]
    fn an_immutable_header_is_refused() {
        let refusal = rewrite_refusal(PROGRAM, &header(true), true).unwrap();
        assert!(refusal.contains("immutable"), "{refusal}");
    }

    #[test]
    fn a_header_whose_key_is_elsewhere_is_refused() {
        let refusal = rewrite_refusal(PROGRAM, &header(false), false).unwrap();
        assert!(
            refusal.contains("only the wallet that deployed it"),
            "{refusal}"
        );
    }

    #[test]
    fn a_deploy_is_checked_against_the_header_it_left() {
        assert_eq!(
            deployed_refusal(PROGRAM, Some(&header(false)), Some([1; 8]), false),
            None
        );
        // Not a program binary locally: only the header's presence and mutability count.
        assert_eq!(
            deployed_refusal(PROGRAM, Some(&header(false)), None, false),
            None
        );
        let refusal = deployed_refusal(PROGRAM, None, Some([1; 8]), false).unwrap();
        assert!(refusal.contains("holds no program header"), "{refusal}");
        let refusal = deployed_refusal(PROGRAM, Some(&header(false)), Some([2; 8]), false).unwrap();
        assert!(refusal.contains("not the deployed binary's"), "{refusal}");
        let refusal = deployed_refusal(PROGRAM, Some(&header(false)), Some([1; 8]), true).unwrap();
        assert!(refusal.contains("immutable"), "{refusal}");
    }

    #[test]
    fn the_deployed_code_is_not_uploaded_again() {
        assert_eq!(same_code(&[1; 8], &[2; 8], false), None);
        let refusal = same_code(&[1; 8], &[1; 8], false).unwrap();
        assert!(refusal.contains(&image_hex(&[1; 8])), "{refusal}");
        assert!(!refusal.contains("finalize"), "{refusal}");
        let refusal = same_code(&[1; 8], &[1; 8], true).unwrap();
        assert!(refusal.contains("spel finalize"), "{refusal}");
    }

    #[test]
    fn segment_count_rounds_up() {
        assert_eq!(segment_count(1), 1);
        assert_eq!(segment_count(MAX_SEGMENT_DATA_LEN), 1);
        assert_eq!(segment_count(MAX_SEGMENT_DATA_LEN + 1), 2);
        assert_eq!(segment_count(3 * MAX_SEGMENT_DATA_LEN), 3);
    }
}
