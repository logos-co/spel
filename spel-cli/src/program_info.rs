//! `spel program-info`: what is deployed at a program's address.
//!
//! A program is a header account (its ImageID, its first bytecode segment, whether it's
//! immutable) and the chain of segment accounts that header points at. This reads both, says
//! whether this wallet holds the header's key (only that wallet can upgrade or finalize the
//! program), and with `--verify` compares the deployed ImageID with a local build's.

use std::path::Path;
use std::process;

use lee::program::Program;
use lee::AccountId;
use lee_core::account::Actor;
use lee_core::program::{ProgramHeader, ProgramId, PROGRAM_LOADER_ACCOUNT_ID};
use program_loader_core::{LoaderActorState as _, ProgramSegment, MAX_PROGRAM_SEGMENTS};
use serde_json::{json, Value};
use wallet::WalletCore;

use crate::deploy::{image_hex, StdoutToStderr};
use crate::private::program_header;
use crate::send::Wallet;

pub const USAGE: &str =
    "Usage: spel program-info [<NAME|ADDRESS>] [--verify [BINARY]] [--format text|json]";

/// Exit code when `--verify` finds the deployed code differs from the local build.
pub const EXIT_MISMATCH: i32 = 2;

pub const HELP: &str = "\
Show what is deployed at a program's address: its ImageID, whether it is
immutable, its bytecode segments, and whether this wallet holds the
header's key (only that wallet can `spel upgrade` or `spel finalize` it).

The program is NAME|ADDRESS (a spel.toml name or an address), else
--program, else the spel.toml program. --verify compares the deployed
ImageID with BINARY's (default: --binary, else the program's spel.toml
`binary`) and exits 2 if they differ.";

/// What `program-info` found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramInfo {
    pub address: AccountId,
    /// The spel.toml name whose address this is.
    pub name: Option<String>,
    pub header: ProgramHeader,
    /// The segment chain from the first segment, with each one's bytecode length.
    pub segments: Vec<(AccountId, usize)>,
    /// Whether this wallet holds the header's key.
    pub holds_key: bool,
    /// `--verify`: the local binary and its ImageID.
    pub local: Option<(String, ProgramId)>,
}

impl ProgramInfo {
    /// `--verify`'s verdict: whether the local build is the deployed code.
    #[must_use]
    pub fn verified(&self) -> Option<bool> {
        self.local
            .as_ref()
            .map(|(_, image)| *image == self.header.image_id)
    }

    #[must_use]
    pub fn to_json(&self) -> Value {
        let verify = self.local.as_ref().map(|(path, image)| {
            json!({
                "binary": path,
                "image_id": image_hex(image),
                "matches": *image == self.header.image_id,
            })
        });
        json!({
            "address": self.address.to_string(),
            "name": self.name,
            "image_id": image_hex(&self.header.image_id),
            "immutable": self.header.immutable,
            "segments": self.segments.iter().map(|(id, len)| json!({
                "account": id.to_string(),
                "bytes": len,
            })).collect::<Vec<_>>(),
            "bytecode_bytes": self.bytecode_len(),
            "upgradable_by_this_wallet": !self.header.immutable && self.holds_key,
            "verify": verify,
        })
    }

    #[must_use]
    pub fn to_text(&self) -> String {
        let mut lines = Vec::new();
        match &self.name {
            Some(name) => lines.push(format!("program   {} ({name})", self.address)),
            None => lines.push(format!("program   {}", self.address)),
        }
        lines.push(format!("ImageID   {}", image_hex(&self.header.image_id)));
        lines.push(format!(
            "code      {} bytes in {} segment{}",
            self.bytecode_len(),
            self.segments.len(),
            if self.segments.len() == 1 { "" } else { "s" }
        ));
        for (id, len) in &self.segments {
            lines.push(format!("          {id} ({len} bytes)"));
        }
        lines.push(format!(
            "upgrades  {}",
            match (self.header.immutable, self.holds_key) {
                (true, _) => "none: immutable",
                (false, true) => "mutable; this wallet holds the header's key",
                (false, false) =>
                    "mutable, by the wallet that holds the header's key (not this one)",
            }
        ));
        if let Some((path, image)) = &self.local {
            if *image == self.header.image_id {
                lines.push(format!("verify    ✅ {path} is the deployed code"));
            } else {
                lines.push(format!(
                    "verify    ❌ {path} is not the deployed code (ImageID {})",
                    image_hex(image)
                ));
            }
        }
        lines.join("\n")
    }

    fn bytecode_len(&self) -> usize {
        self.segments.iter().map(|(_, len)| len).sum()
    }
}

/// Walk the segment chain from `first`, reading each segment's bytecode length.
async fn segment_chain(
    wallet: &Wallet,
    first: AccountId,
) -> Result<Vec<(AccountId, usize)>, String> {
    let mut chain = Vec::new();
    let mut next = Some(first);
    while let Some(id) = next {
        if chain.len() >= MAX_PROGRAM_SEGMENTS {
            return Err(format!(
                "the segment chain from {first} runs past the loader's cap of \
                 {MAX_PROGRAM_SEGMENTS}"
            ));
        }
        let segment = wallet
            .get_account_view(Actor::new(id, PROGRAM_LOADER_ACCOUNT_ID))
            .await
            .map_err(|e| format!("reading segment {id}: {e:#}"))?
            .and_then(|account| {
                ProgramSegment::from_loader_actor_state(
                    account.data.actor_state(PROGRAM_LOADER_ACCOUNT_ID),
                )
            })
            .ok_or_else(|| format!("{id}, in the program's segment chain, holds no segment"))?;
        chain.push((id, segment.bytecode.len()));
        next = segment.next_segment;
    }
    Ok(chain)
}

fn local_image(binary: &Path) -> Result<ProgramId, String> {
    let bytes = std::fs::read(binary)
        .map_err(|e| format!("reading the binary {}: {e}", binary.display()))?;
    Program::new(bytes.into())
        .map(|program| program.id())
        .map_err(|e| format!("{} is not a program binary: {e:?}", binary.display()))
}

fn fail(message: impl std::fmt::Display) -> ! {
    eprintln!("❌ {message}");
    process::exit(1);
}

/// Print what is deployed at `address`; with `verify`, compare it with that local binary.
pub async fn program_info_command(
    address: AccountId,
    name: Option<String>,
    verify: Option<&Path>,
    json: bool,
) {
    // Read the local binary first: a bad path fails before any request.
    let local = verify.map(|path| {
        let image = local_image(path).unwrap_or_else(|e| fail(e));
        (path.display().to_string(), image)
    });

    let quiet = StdoutToStderr::new();
    let wallet: Wallet = WalletCore::from_env().unwrap_or_else(|e| {
        eprintln!("❌ Failed to initialize wallet: {e:?}");
        eprintln!("   Set LEE_WALLET_HOME_DIR environment variable");
        process::exit(1);
    });
    let header = program_header(&wallet, address)
        .await
        .unwrap_or_else(|e| fail(e));
    let segments = segment_chain(&wallet, header.program_first_segment)
        .await
        .unwrap_or_else(|e| fail(e));
    let holds_key = wallet.get_account_initial_key(address).is_some();
    drop(quiet);

    let info = ProgramInfo {
        address,
        name,
        header,
        segments,
        holds_key,
        local,
    };
    if json {
        println!("{:#}", info.to_json());
    } else {
        println!("{}", info.to_text());
    }
    if info.verified() == Some(false) {
        process::exit(EXIT_MISMATCH);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(immutable: bool, holds_key: bool, local: Option<ProgramId>) -> ProgramInfo {
        ProgramInfo {
            address: AccountId::new([7; 32]),
            name: Some("counter".to_owned()),
            header: ProgramHeader {
                image_id: [1; 8],
                program_first_segment: AccountId::new([8; 32]),
                immutable,
            },
            segments: vec![
                (AccountId::new([8; 32]), 100),
                (AccountId::new([9; 32]), 20),
            ],
            holds_key,
            local: local.map(|image| ("counter.bin".to_owned(), image)),
        }
    }

    #[test]
    fn the_json_names_the_code_and_who_can_upgrade_it() {
        let value = info(false, true, None).to_json();
        assert_eq!(value["name"], "counter");
        assert_eq!(value["image_id"], image_hex(&[1; 8]));
        assert_eq!(value["immutable"], false);
        assert_eq!(value["bytecode_bytes"], 120);
        assert_eq!(value["segments"].as_array().unwrap().len(), 2);
        assert_eq!(value["upgradable_by_this_wallet"], true);
        assert!(value["verify"].is_null());
        assert_eq!(
            info(true, true, None).to_json()["upgradable_by_this_wallet"],
            false
        );
        assert_eq!(
            info(false, false, None).to_json()["upgradable_by_this_wallet"],
            false
        );
    }

    #[test]
    fn verify_compares_the_local_image_with_the_deployed_one() {
        assert_eq!(info(false, true, None).verified(), None);
        let same = info(false, true, Some([1; 8]));
        assert_eq!(same.verified(), Some(true));
        assert_eq!(same.to_json()["verify"]["matches"], true);
        assert!(same.to_text().contains("is the deployed code"));
        let other = info(false, true, Some([2; 8]));
        assert_eq!(other.verified(), Some(false));
        assert_eq!(other.to_json()["verify"]["matches"], false);
        assert!(other.to_text().contains("is not the deployed code"));
    }

    #[test]
    fn the_text_says_who_can_upgrade() {
        assert!(info(true, true, None).to_text().contains("none: immutable"));
        assert!(info(false, true, None)
            .to_text()
            .contains("this wallet holds"));
        assert!(info(false, false, None).to_text().contains("not this one"));
    }
}
