//! Public transactions signed now and sent later: `send --export`, `spel sign`, `spel submit`.
//!
//! A public transaction carries one witness entry per signer, and since LEZ v0.4 rotates a
//! public account's key with every nonce, each entry signs the message together with every
//! signer's next key. So signing takes two rounds: every signer's wallet adds its next key
//! (a signer's next key follows from its secret and nonce), then, once all are in, each signs.
//! The exporter adds its signers' next keys, and signs if it holds every signer; `spel sign`
//! adds what its wallet can, and the last signer to add its next key signs right away. With
//! signers in two wallets: export (A's keys), sign in B (B's key, B signs), sign in A (A signs),
//! submit.
//!
//! The file is JSON:
//! - `version`: 4 (3 had no zone: LEZ v0.4.0-rc6; 2 was the single-key format of LEZ
//!   v0.4.0-rc3, 1 the instruction era);
//! - `zone`: the zone the signatures are bound to (LEZ v0.4.1), hex: the exporter's chain's,
//!   which `sign` and `submit` check against their own;
//! - `summary`: what the exporter meant to send, rendered by it. `sign` shows it, but decodes
//!   what the signatures cover from `message` itself;
//! - `message`: the Borsh-encoded `public_transaction::Message`, hex. Its signers are its nonces'
//!   accounts;
//! - `witnesses`: one row per signer whose next key is in, in the message's nonces (account id)
//!   order: the signer, its next key and, once it signed, its authentication data, hex.
//!
//! `sign` and `submit` check the signatures against the signers' keys on chain. A file goes
//! stale when a signer's nonce moves (it sends something else) or the fee no longer covers the
//! base fees: `sign` refuses it then, and the flow starts over with a fresh export.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::{self, BufRead as _, IsTerminal as _, Write as _};
use std::process;

use common::transaction::LeeTransaction;
use lee::privacy_preserving_transaction::circuit::{ProgramCatalog, Simulation};
use lee::public_transaction::{Message, WitnessEntry, WitnessSet};
use lee::signature::{authenticate, current_key, PublicAccountSecret, Signer};
use lee::{
    AccountId, Authority, FeeDeclaration, PublicAccountEvidence, PublicTransaction,
    SignedTransaction as _,
};
use lee_core::account::{Actor, Nonce};
use lee_core::native_token::NATIVE_TOKEN_PROGRAM_ID;
use lee_core::program::PROGRAM_LOADER_ACCOUNT_ID;
use lee_core::signing_key::{signature_program_id, KeyType, SigningKeyState};
use sequencer_service_rpc::RpcClient as _;
use serde::{Deserialize, Serialize};
use spel_framework_core::decode::decode_message;
use spel_framework_core::idl::SpelIdl;

use crate::hex::{hex_decode, hex_encode};
use crate::send::{Names, Wallet, EXIT_NO_CHANGE};

/// The file format this spel reads and writes.
pub const VERSION: u32 = 4;

pub const SIGN_USAGE: &str = "Usage: spel sign <FILE> [--yes]";
pub const SUBMIT_USAGE: &str = "Usage: spel submit <FILE>";

/// One signer's row: its next key, then, once every signer's next key is in, its authentication
/// data over the message and all of them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Witness {
    pub account: String,
    pub next: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub auth_data: String,
}

impl Witness {
    fn from_row(account: AccountId, row: &Row) -> Self {
        Self {
            account: account.to_string(),
            next: hex_encode(&borsh::to_vec(&row.next).unwrap_or_default()),
            auth_data: row.auth_data.as_deref().map(hex_encode).unwrap_or_default(),
        }
    }

    fn row(&self) -> Result<(AccountId, Row), String> {
        let account: AccountId = self
            .account
            .parse()
            .map_err(|e| format!("a witness's account '{}': {e}", self.account))?;
        let next = hex_decode(&self.next).map_err(|e| format!("{account}'s next key: {e}"))?;
        let next: SigningKeyState = borsh::from_slice(&next)
            .map_err(|e| format!("{account}'s next key: not a key state: {e}"))?;
        let auth_data = if self.auth_data.is_empty() {
            None
        } else {
            Some(hex_decode(&self.auth_data).map_err(|e| format!("{account}: {e}"))?)
        };
        Ok((account, Row { next, auth_data }))
    }
}

/// A signer's row, decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub next: SigningKeyState,
    /// Its witness entry's authentication data, once it signed.
    pub auth_data: Option<Vec<u8>>,
}

/// The rows by signer.
pub type Rows = BTreeMap<AccountId, Row>;

/// A public transaction on its way to every signer's witness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TxFile {
    pub version: u32,
    /// The zone the signatures are bound to, hex. A file of an earlier version has none, so it
    /// defaults: the version check refuses it, not a missing field.
    #[serde(default)]
    pub zone: String,
    pub summary: String,
    pub message: String,
    #[serde(default)]
    pub witnesses: Vec<Witness>,
}

impl TxFile {
    /// A file for `message` in `zone`, with no rows yet.
    #[must_use]
    pub fn new(message: &Message, zone: &[u8; 32], summary: String) -> Self {
        Self {
            version: VERSION,
            zone: hex_encode(zone),
            summary,
            message: hex_encode(&message.to_bytes()),
            witnesses: Vec::new(),
        }
    }

    /// # Errors
    /// If the file can't be read, isn't a transaction file, or is another version.
    pub fn load(path: &str) -> Result<Self, String> {
        let text = fs::read_to_string(path).map_err(|e| format!("reading {path}: {e}"))?;
        let file: Self = serde_json::from_str(&text)
            .map_err(|e| format!("{path}: not a transaction file: {e}"))?;
        if file.version != VERSION {
            return Err(format!(
                "{path}: format version {}, this spel reads version {VERSION}",
                file.version
            ));
        }
        Ok(file)
    }

    /// # Errors
    /// If the file can't be written.
    pub fn save(&self, path: &str) -> Result<(), String> {
        let mut text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        text.push('\n');
        fs::write(path, text).map_err(|e| format!("writing {path}: {e}"))
    }

    /// The zone the signatures are bound to.
    ///
    /// # Errors
    /// If `zone` isn't 32 bytes of hex.
    pub fn zone(&self) -> Result<[u8; 32], String> {
        hex_decode(&self.zone)
            .map_err(|e| format!("zone: {e}"))?
            .try_into()
            .map_err(|bytes: Vec<u8>| format!("zone: {} bytes, not 32", bytes.len()))
    }

    /// The message the witnesses cover. Its bytes must be its canonical encoding, so what a
    /// signer is shown is exactly what they sign.
    ///
    /// # Errors
    /// If `message` isn't the hex of an encoded message.
    pub fn message(&self) -> Result<Message, String> {
        let bytes = hex_decode(&self.message).map_err(|e| format!("message: {e}"))?;
        let message: Message =
            borsh::from_slice(&bytes).map_err(|e| format!("message: not a public message: {e}"))?;
        if message.to_bytes() != bytes {
            return Err("message: not canonically encoded".into());
        }
        Ok(message)
    }

    /// The rows by signer, checked for shape: each names a signer of the message, at most one per
    /// signer, in the message's nonces order, and none is signed before every signer's next key
    /// is in (a signature covers them all). [`verify`] checks the signatures.
    ///
    /// # Errors
    /// On the first row that fails one of those checks.
    pub fn rows(&self, message: &Message) -> Result<Rows, String> {
        let mut rows = Rows::new();
        let mut last: Option<AccountId> = None;
        for witness in &self.witnesses {
            let (account, row) = witness.row()?;
            if !message.nonces.contains_key(&account) {
                return Err(format!(
                    "{account} has a witness, but isn't a signer of this transaction"
                ));
            }
            if last.is_some_and(|last| last >= account) {
                return Err(format!(
                    "{account}'s witness is out of order or repeated: one per signer, in account \
                     order"
                ));
            }
            last = Some(account);
            rows.insert(account, row);
        }
        if rows.len() < message.nonces.len() {
            if let Some(account) = rows
                .iter()
                .find_map(|(account, row)| row.auth_data.is_some().then_some(account))
            {
                return Err(format!(
                    "{account} signed before every signer's next key was in, and a signature \
                     covers them all"
                ));
            }
        }
        Ok(rows)
    }

    /// Replace the rows with `rows`.
    pub fn set_rows(&mut self, rows: &Rows) {
        self.witnesses = rows
            .iter()
            .map(|(account, row)| Witness::from_row(*account, row))
            .collect();
    }

    /// The transaction, once every signer signed.
    ///
    /// # Errors
    /// If a row is malformed, or a signer hasn't signed.
    pub fn transaction(&self) -> Result<PublicTransaction, String> {
        let message = self.message()?;
        let rows = self.rows(&message)?;
        let unsigned = unsigned(&message, &rows);
        if !unsigned.is_empty() {
            return Err(format!(
                "not signed by {}",
                unsigned
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        let entries = rows
            .into_values()
            .map(|row| WitnessEntry {
                auth_data: row.auth_data.unwrap_or_default(),
                next: row.next,
            })
            .collect();
        let tx = PublicTransaction::new(message, WitnessSet::from_raw_parts(entries));
        tx.check_stateless()
            .map_err(|e| format!("not a valid transaction: {e}"))?;
        Ok(tx)
    }
}

/// Every signer's next key, in the message's nonces order, once all are in.
#[must_use]
pub fn next_keys(message: &Message, rows: &Rows) -> Option<Vec<SigningKeyState>> {
    message
        .nonces
        .keys()
        .map(|account| rows.get(account).map(|row| row.next))
        .collect()
}

/// The signers whose next key isn't in yet.
#[must_use]
pub fn without_next_key(message: &Message, rows: &Rows) -> Vec<AccountId> {
    message
        .nonces
        .keys()
        .filter(|account| !rows.contains_key(account))
        .copied()
        .collect()
}

/// The signers that haven't signed.
#[must_use]
pub fn unsigned(message: &Message, rows: &Rows) -> Vec<AccountId> {
    message
        .nonces
        .keys()
        .filter(|account| rows.get(account).is_none_or(|row| row.auth_data.is_none()))
        .copied()
        .collect()
}

/// Add `signer`'s next key, if its row isn't in yet.
pub fn add_next_key(rows: &mut Rows, signer: &Signer) {
    rows.entry(signer.account_id()).or_insert(Row {
        next: signer.next(),
        auth_data: None,
    });
}

/// Sign `message` with every signer's next key, for each of `signers`.
///
/// # Errors
/// If a signer's next key is missing, or the file's next key for one of `signers` isn't the one
/// it rotates to.
pub fn sign<'a>(
    message: &Message,
    zone: &[u8; 32],
    rows: &mut Rows,
    signers: impl IntoIterator<Item = &'a Signer>,
) -> Result<(), String> {
    let keys = next_keys(message, rows).ok_or_else(|| {
        format!(
            "every signer's next key must be in before signing; missing: {}",
            list(&without_next_key(message, rows))
        )
    })?;
    let message_with_keys = message.message_with_keys(zone, &keys);
    for signer in signers {
        let account = signer.account_id();
        let row = rows
            .get_mut(&account)
            .ok_or_else(|| format!("{account} isn't a signer of this transaction"))?;
        if row.next != signer.next() {
            return Err(format!(
                "{account}'s next key in the file isn't the one its key rotates to at this nonce"
            ));
        }
        row.auth_data = Some(signer.auth_data(&message_with_keys));
    }
    Ok(())
}

/// Check every signature in `rows` against its signer's current key: `stored` is the key the
/// chain holds for it, none before its first signature (then the row carries its initial key).
///
/// # Errors
/// On the first signature that doesn't verify.
pub fn verify(
    message: &Message,
    zone: &[u8; 32],
    rows: &Rows,
    stored: impl Fn(AccountId) -> Option<SigningKeyState>,
) -> Result<(), String> {
    let Some(keys) = next_keys(message, rows) else {
        // `TxFile::rows` refuses a signature before every next key is in.
        return Ok(());
    };
    let message_with_keys = message.message_with_keys(zone, &keys);
    for (account, row) in rows {
        let Some(auth_data) = &row.auth_data else {
            continue;
        };
        let verified =
            current_key(stored(*account), *account, auth_data).and_then(|(current, auth_data)| {
                authenticate(&current, &message_with_keys, auth_data, &row.next)
            });
        if verified.is_err() {
            return Err(format!(
                "{account}'s signature doesn't verify: the message or a next key changed after it \
                 signed, or its key rotated since"
            ));
        }
    }
    Ok(())
}

fn list(accounts: &[AccountId]) -> String {
    accounts
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// This wallet's signer for `account` at `nonce`, if it holds the account's secret. Like the
/// wallet's own sends, it rotates to a Schnorr key.
///
/// # Errors
/// If the account's current key type can't be read.
pub async fn signer(
    wallet: &Wallet,
    account: AccountId,
    nonce: Nonce,
) -> Result<Option<Signer>, String> {
    let Some(secret) = wallet
        .storage()
        .key_chain()
        .pub_account_secret(account)
        .cloned()
    else {
        return Ok(None);
    };
    let current = wallet
        .current_key_type(account)
        .await
        .map_err(|e| format!("reading {account}'s key: {e:#}"))?;
    Ok(Some(Signer::new(&secret, nonce, current, KeyType::Schnorr)))
}

/// Why a transaction can't be built.
#[derive(Debug)]
pub enum BuildError {
    /// The simulation reverts: sent, it would be charged and change nothing.
    Refused(String),
    Failed(String),
}

/// What [`build`] measured.
#[derive(Debug)]
pub struct Built {
    pub message: Message,
    pub cycles: u64,
}

/// Build the public message of a call signed by `signers` (which must include `payer`), declaring
/// `actors` with the authority each carries, with its fee measured as the wallet measures
/// its own sends, priced at the base fees the configured headroom of full blocks could reach. A
/// payer with no authorized actor signs for the fee alone.
///
/// # Errors
/// If the sequencer can't be read, a program can't be loaded, or the simulation reverts.
pub async fn build(
    wallet: &Wallet,
    root: Actor,
    bytes: Vec<u8>,
    actors: &[(Actor, Authority)],
    signers: &BTreeSet<AccountId>,
    payer: AccountId,
    programs: &mut crate::private::Programs,
    names: &Names<'_>,
) -> Result<Built, BuildError> {
    let failed = BuildError::Failed;
    let mut declared: Vec<Actor> = Vec::new();
    for actor in std::iter::once(&root).chain(actors.iter().map(|(actor, _)| actor)) {
        if !declared.contains(actor) {
            declared.push(*actor);
        }
    }

    // The declared actors' states, and which accounts exist.
    let mut states = HashMap::new();
    let mut present = BTreeSet::new();
    for actor in &declared {
        let view = wallet.get_account_view(*actor).await.map_err(|e| {
            failed(format!(
                "reading {}: {e:#}",
                names.account_name(actor.account_id)
            ))
        })?;
        if view.is_some() {
            present.insert(actor.account_id);
        }
        let state = view
            .map(|account| account.data.actor_state(actor.program_account_id).clone())
            .unwrap_or_default();
        states.insert(*actor, state);
    }

    // A new account is admitted by its signature, or by evidence that it's public: its initial
    // key, when this wallet holds it.
    let mut evidence = Vec::new();
    let mut admitted: BTreeSet<AccountId> = present.union(signers).copied().collect();
    for account in declared
        .iter()
        .map(|a| a.account_id)
        .collect::<BTreeSet<_>>()
    {
        if admitted.contains(&account) {
            continue;
        }
        if let Some(key) = wallet.get_account_initial_key(account) {
            evidence.push(PublicAccountEvidence::Key(key));
            admitted.insert(account);
        }
    }

    let signer_ids: Vec<AccountId> = signers.iter().copied().collect();
    let nonces = wallet
        .get_accounts_nonces(&signer_ids)
        .await
        .map_err(|e| failed(format!("reading the signers' nonces: {e:#}")))?;
    let nonces: BTreeMap<_, _> = signer_ids.into_iter().zip(nonces).collect();

    for program in declared
        .iter()
        .map(|a| a.program_account_id)
        .collect::<BTreeSet<_>>()
    {
        if program == NATIVE_TOKEN_PROGRAM_ID || program == PROGRAM_LOADER_ACCOUNT_ID {
            continue;
        }
        if !programs.has(program) {
            let from = programs.load(wallet, program).await.map_err(failed)?;
            eprintln!("  program {}: from {from}", names.program_name(program));
        }
    }

    let config = wallet.config();
    let budget = config.gas_limit.min(fee_core::market::MAX_GAS_EXEC);
    // A signature authorizes only the actors the plan marks.
    let authorities: Vec<(Actor, Authority)> = declared
        .iter()
        .map(|actor| {
            let authority = actors
                .iter()
                .find(|(declared, _)| declared == actor)
                .map_or(Authority::None, |(_, authority)| *authority);
            (*actor, authority)
        })
        .collect();
    let mut message = Message::new(
        root,
        bytes,
        authorities,
        nonces.clone(),
        Some(FeeDeclaration::new(payer, budget, 0, 0)),
        evidence,
    );
    let simulation = Simulation {
        public_actor_states: states,
        admitted_accounts: Some(admitted),
    };

    // Storage gas is priced on the signed transaction's wire size: signed by a stand-in key at each
    // signer's nonce (a nonce-0 entry carries its initial key), its entries are the size the real
    // ones will be.
    let unsigned = PublicTransaction::new(message.clone(), WitnessSet::from_raw_parts(Vec::new()));
    let stand_in = PublicAccountSecret::new([1; 32]);
    let stand_ins: Vec<Signer> = nonces
        .values()
        .map(|nonce| Signer::new(&stand_in, *nonce, KeyType::Schnorr, KeyType::Schnorr))
        .collect();
    // The zone a signature binds doesn't change its size.
    let signed = PublicTransaction::new(
        message.clone(),
        WitnessSet::sign(&message, &[0; 32], &stand_ins),
    );
    let wire_bytes = borsh::to_vec(&LeeTransaction::Public(signed))
        .map_err(|e| failed(e.to_string()))?
        .len();
    let wire_bytes = u64::try_from(wire_bytes).unwrap_or(u64::MAX);

    let cycles = simulate(&unsigned, &simulation, &programs.catalog, budget, None)?;
    let quote = wallet
        .client_owned()
        .get_fee_state()
        .await
        .map_err(|e| failed(format!("reading the fee state: {e:#}")))?;
    let gas_limit = cycles
        .saturating_mul(config.public_gas_margin_percent.saturating_add(100))
        .div_ceil(100)
        .min(budget);
    let (exec_ceiling, stor_ceiling) = base_fee_ceilings(&quote, config.fee_headroom_blocks);
    let max_fee = fee_core::assess::fee_for(gas_limit, wire_bytes, 0, exec_ceiling, stor_ceiling);

    // Settlement holds the reserve from the payer before the call runs: a call that spends the
    // payer's balance runs on what's left.
    let reserve = fee_core::assess::fee_for(
        gas_limit,
        wire_bytes,
        0,
        quote.base_fee_exec,
        quote.base_fee_stor,
    );
    if simulation
        .public_actor_states
        .contains_key(&Actor::native_balance(payer))
    {
        simulate(
            &unsigned,
            &simulation,
            &programs.catalog,
            gas_limit,
            Some((payer, reserve)),
        )?;
    }

    message.fee = Some(FeeDeclaration::new(payer, gas_limit, 0, max_fee));
    Ok(Built { message, cycles })
}

/// Simulate `tx` within `budget` cycles, with `held` taken from its payer's balance first.
fn simulate(
    tx: &PublicTransaction,
    simulation: &Simulation,
    programs: &ProgramCatalog,
    budget: u64,
    held: Option<(AccountId, u128)>,
) -> Result<u64, BuildError> {
    let mut simulation = simulation.clone();
    if let Some((payer, amount)) = held {
        if let Some(state) = simulation
            .public_actor_states
            .get_mut(&Actor::native_balance(payer))
        {
            let balance = lee_core::native_token::decode_balance(state).unwrap_or_default();
            *state = lee_core::native_token::encode_balance(balance.saturating_sub(amount));
        }
    }
    let (cycles, result) = tokio::task::block_in_place(|| {
        lee::simulate_public_transaction(tx, &simulation, programs, budget)
    });
    match result {
        Ok(()) => Ok(cycles),
        Err(error) if error.is_chargeable() => Err(BuildError::Refused(format!(
            "{:#}",
            anyhow::Error::from(error)
        ))),
        Err(error) => Err(BuildError::Failed(format!(
            "{:#}",
            anyhow::Error::from(error)
        ))),
    }
}

/// The execution and storage base fees after `blocks` full blocks past `quote`: the steepest
/// climb the fee market allows. As the wallet prices its reserves.
fn base_fee_ceilings(quote: &sequencer_service_rpc::FeeStateQuote, blocks: u64) -> (u64, u64) {
    use fee_core::market::{
        next_base_fee, BASE_FEE_EXEC_MAX, BASE_FEE_EXEC_MIN, BASE_FEE_STOR_MAX, BASE_FEE_STOR_MIN,
        D_EXEC, D_STOR, MAX_GAS_EXEC, MAX_GAS_STOR, TARGET_GAS_EXEC, TARGET_GAS_STOR,
    };
    let climb = |base, max_gas, target, damping, lo, hi| {
        (0..blocks).fold(base, |fee, _| {
            next_base_fee(fee, max_gas, target, damping, lo, hi)
        })
    };
    (
        climb(
            quote.base_fee_exec,
            MAX_GAS_EXEC,
            TARGET_GAS_EXEC,
            D_EXEC,
            BASE_FEE_EXEC_MIN,
            BASE_FEE_EXEC_MAX,
        ),
        climb(
            quote.base_fee_stor,
            MAX_GAS_STOR,
            TARGET_GAS_STOR,
            D_STOR,
            BASE_FEE_STOR_MIN,
            BASE_FEE_STOR_MAX,
        ),
    )
}

/// The signers' nonces and stored keys on chain.
struct ChainKeys {
    nonces: BTreeMap<AccountId, Nonce>,
    stored: BTreeMap<AccountId, SigningKeyState>,
}

impl ChainKeys {
    async fn read(wallet: &Wallet, message: &Message) -> Result<Self, String> {
        let accounts: Vec<AccountId> = message.nonces.keys().copied().collect();
        let nonces = wallet
            .get_accounts_nonces(&accounts)
            .await
            .map_err(|e| format!("reading the signers' nonces: {e:#}"))?;
        let mut stored = BTreeMap::new();
        for account in &accounts {
            let view = wallet
                .get_account_view(Actor::new(*account, signature_program_id()))
                .await
                .map_err(|e| format!("reading {account}'s key: {e:#}"))?;
            let state = view.map(|view| view.data.actor_state(signature_program_id()).clone());
            if let Some(state) = state.filter(|state| !state.is_empty()) {
                let key = SigningKeyState::decode(&state)
                    .map_err(|e| format!("{account}'s stored key doesn't decode: {e}"))?;
                stored.insert(*account, key);
            }
        }
        Ok(Self {
            nonces: accounts.into_iter().zip(nonces).collect(),
            stored,
        })
    }

    /// The signers whose nonce moved since the export, so the transaction can't land.
    fn moved(&self, message: &Message, names: &Names<'_>) -> Option<String> {
        let moved: Vec<String> = message
            .nonces
            .iter()
            .filter_map(|(account, nonce)| {
                let now = self.nonces.get(account)?;
                (now != nonce).then(|| {
                    format!(
                        "{} (nonce {} in the file, {} on chain)",
                        names.account_name(*account),
                        nonce.0,
                        now.0
                    )
                })
            })
            .collect();
        (!moved.is_empty()).then(|| moved.join(", "))
    }

    fn verify(&self, message: &Message, zone: &[u8; 32], rows: &Rows) -> Result<(), String> {
        verify(message, zone, rows, |account| {
            self.stored.get(&account).copied()
        })
    }
}

/// The zone `file`'s signatures are bound to, which must be the zone of the chain `wallet` talks
/// to: a signature bound to another zone doesn't verify there.
///
/// # Errors
/// If the file's zone is malformed, the chain's can't be read, or they differ.
pub async fn file_zone(wallet: &Wallet, file: &TxFile) -> Result<[u8; 32], String> {
    let zone = file.zone()?;
    let chain = wallet
        .zone()
        .await
        .map_err(|e| format!("reading the chain's zone: {e:?}"))?;
    if zone != chain {
        return Err(format!(
            "the file is for zone {}, but this wallet signs for zone {}: export it on this chain",
            hex_encode(&zone),
            hex_encode(&chain)
        ));
    }
    Ok(zone)
}

/// This wallet's signers of `message`.
async fn held_signers(wallet: &Wallet, message: &Message) -> Result<Vec<Signer>, String> {
    let mut held = Vec::new();
    for (account, nonce) in &message.nonces {
        if let Some(signer) = signer(wallet, *account, *nonce).await? {
            held.push(signer);
        }
    }
    Ok(held)
}

/// Add the next keys of this wallet's signers to `file`, sign once every signer's is in, and write
/// it to `path`.
///
/// # Errors
/// If a key can't be read, or the file can't be written.
pub async fn export(
    wallet: &Wallet,
    mut file: TxFile,
    path: &str,
    names: &Names<'_>,
) -> Result<(), String> {
    let message = file.message()?;
    let zone = file.zone()?;
    let held = held_signers(wallet, &message).await?;
    let mut rows = Rows::new();
    for signer in &held {
        add_next_key(&mut rows, signer);
    }
    if next_keys(&message, &rows).is_some() {
        sign(&message, &zone, &mut rows, &held)?;
    }
    file.set_rows(&rows);
    file.save(path)?;
    eprintln!("✅ Written to {path}, not sent.");
    print_signers(&message, &rows, names);
    eprintln!("{}", next_step(path, &message, &rows, names));
    Ok(())
}

fn print_signers(message: &Message, rows: &Rows, names: &Names<'_>) {
    eprintln!("Signers:");
    for (account, nonce) in &message.nonces {
        eprintln!(
            "  {} {} (nonce {})",
            match rows.get(account) {
                Some(Row {
                    auth_data: Some(_), ..
                }) => "✅ signed      ",
                Some(_) => "🔑 next key in",
                None => "⏳ missing    ",
            },
            names.account_name(*account),
            nonce.0
        );
    }
}

/// What the file needs next, and from whom.
fn next_step(path: &str, message: &Message, rows: &Rows, names: &Names<'_>) -> String {
    let named = |accounts: Vec<AccountId>| {
        accounts
            .into_iter()
            .map(|account| names.account_name(account))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let without_next = without_next_key(message, rows);
    if !without_next.is_empty() {
        return format!(
            "Next: spel sign {path} in the wallet of {}. Each signer adds its next key; signing \
             starts once every one is in.",
            named(without_next)
        );
    }
    let unsigned = unsigned(message, rows);
    if unsigned.is_empty() {
        format!("Every signer signed: spel submit {path}")
    } else {
        format!(
            "Next: spel sign {path} in the wallet of {}, to sign.",
            named(unsigned)
        )
    }
}

/// What a file's message says, decoded from its bytes, for the signer to check.
fn print_message(message: &Message, idl: Option<&SpelIdl>, names: &Names<'_>) {
    let root = &message.execution.root;
    let to = names.program_name(root.to.program_account_id);
    eprintln!(
        "To:      ({}, {to})",
        names.account_name(root.to.account_id)
    );
    // An IDL decodes the message only when it's the root program's, as far as spel.toml knows.
    let idl = idl.filter(|idl| {
        names
            .programs
            .iter()
            .all(|(_, address)| *address != root.to.program_account_id)
            || idl.name == to
    });
    match idl.map(|idl| (idl, decode_message(&root.message, idl))) {
        Some((idl, Ok((name, fields)))) => {
            eprintln!(
                "Message: {name} {fields} (decoded with the {} IDL)",
                idl.name
            );
        },
        Some((idl, Err(e))) => {
            eprintln!(
                "Message: {} (not a {} message: {e})",
                hex_encode(&root.message),
                idl.name
            );
        },
        None => eprintln!(
            "Message: {} (pass the program's IDL to decode it)",
            hex_encode(&root.message)
        ),
    }
    eprintln!("Actors:");
    for (actor, authority) in &message.public_context.actors {
        let authorized = *authority == Authority::Signer;
        eprintln!(
            "  ({}, {}){}",
            names.account_name(actor.account_id),
            names.program_name(actor.program_account_id),
            if authorized { ", authorized" } else { "" }
        );
    }
    match &message.fee {
        Some(fee) => eprintln!(
            "Fee:     paid by {}, at most {} (gas limit {}, tip {})",
            names.account_name(fee.payer),
            fee.max_fee,
            fee.gas_limit,
            fee.tip
        ),
        None => eprintln!("Fee:     none"),
    }
}

fn fail(message: impl std::fmt::Display) -> ! {
    eprintln!("❌ {message}");
    process::exit(1);
}

/// `spel sign FILE [--yes]`: check the file's signatures, show what its message says, and add
/// what this wallet can: its signers' next keys, then, once every signer's is in, their
/// signatures.
pub async fn sign_command(
    args: &[String],
    wallet: &Wallet,
    idl: Option<&SpelIdl>,
    names: &Names<'_>,
) {
    let mut path = None;
    let mut yes = false;
    for arg in args {
        match arg.as_str() {
            "--yes" | "-y" => yes = true,
            flag if flag.starts_with('-') => {
                fail(format!("unknown sign option '{flag}'\n{SIGN_USAGE}"))
            },
            file if path.is_none() => path = Some(file.to_owned()),
            _ => fail(SIGN_USAGE),
        }
    }
    let path = path.unwrap_or_else(|| fail(SIGN_USAGE));
    let mut file = TxFile::load(&path).unwrap_or_else(|e| fail(e));
    let zone = file_zone(wallet, &file)
        .await
        .unwrap_or_else(|e| fail(format!("{path}: {e}")));
    let message = file.message().unwrap_or_else(|e| fail(e));
    let mut rows = file.rows(&message).unwrap_or_else(|e| fail(e));
    let chain = ChainKeys::read(wallet, &message)
        .await
        .unwrap_or_else(|e| fail(e));
    if let Some(moved) = chain.moved(&message, names) {
        fail(format!(
            "{path} is stale: a signer's nonce moved since the export, so it can't land: \
             {moved}. Export it again"
        ));
    }
    chain
        .verify(&message, &zone, &rows)
        .unwrap_or_else(|e| fail(format!("{path}: {e}")));

    eprintln!("The exporter's summary (unchecked):");
    for line in file.summary.lines() {
        eprintln!("  {line}");
    }
    eprintln!();
    eprintln!("What the signatures cover, decoded from the message:");
    print_message(&message, idl, names);
    print_signers(&message, &rows, names);
    if unsigned(&message, &rows).is_empty() {
        eprintln!("Every signer signed: spel submit {path}");
        return;
    }

    let held = held_signers(wallet, &message)
        .await
        .unwrap_or_else(|e| fail(e));
    if held.is_empty() {
        fail("this wallet holds the key of no signer of this transaction");
    }
    let adds: Vec<&Signer> = held
        .iter()
        .filter(|signer| !rows.contains_key(&signer.account_id()))
        .collect();
    let complete = without_next_key(&message, &rows).len() == adds.len();
    let signs: Vec<&Signer> = if complete {
        held.iter()
            .filter(|signer| {
                rows.get(&signer.account_id())
                    .is_none_or(|row| row.auth_data.is_none())
            })
            .collect()
    } else {
        Vec::new()
    };
    let named = |signers: &[&Signer]| {
        signers
            .iter()
            .map(|signer| names.account_name(signer.account_id()))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let action = if !signs.is_empty() {
        format!("Sign for {}", named(&signs))
    } else if !adds.is_empty() {
        format!(
            "Add the next key of {} (signing starts once every signer's is in)",
            named(&adds)
        )
    } else {
        fail(format!(
            "nothing for this wallet to add: {}.\n   {}",
            if complete {
                "its signers signed, and others haven't yet"
            } else {
                "its signers' next keys are in, and not every signer's is"
            },
            next_step(&path, &message, &rows, names)
        ));
    };
    if !yes {
        if !io::stdin().is_terminal() {
            fail(format!("not signed: confirm with --yes. {action}"));
        }
        eprint!("{action}? [y/N] ");
        io::stderr().flush().ok();
        let mut answer = String::new();
        io::stdin().lock().read_line(&mut answer).ok();
        if !matches!(answer.trim().to_lowercase().as_str(), "y" | "yes") {
            eprintln!("Not signed, nothing written.");
            process::exit(1);
        }
    }
    for signer in &adds {
        add_next_key(&mut rows, signer);
    }
    if !signs.is_empty() {
        sign(&message, &zone, &mut rows, signs).unwrap_or_else(|e| fail(e));
    }
    file.set_rows(&rows);
    file.save(&path).unwrap_or_else(|e| fail(e));
    eprintln!("✅ {action}: {path}");
    print_signers(&message, &rows, names);
    eprintln!("{}", next_step(&path, &message, &rows, names));
}

/// `spel submit FILE`: exit `0` included, `2` included but reverted, `1` otherwise.
pub async fn submit_command(args: &[String], wallet: &mut Wallet) {
    let [path] = args else { fail(SUBMIT_USAGE) };
    if path.starts_with('-') {
        fail(SUBMIT_USAGE);
    }
    let file = TxFile::load(path).unwrap_or_else(|e| fail(e));
    let zone = file_zone(wallet, &file)
        .await
        .unwrap_or_else(|e| fail(format!("{path}: {e}")));
    let tx = file.transaction().unwrap_or_else(|e| {
        fail(format!(
            "{path}: {e}; collect the rest with spel sign {path}"
        ))
    });
    // While every nonce is the file's, the signatures are checked against the signers' keys. Once
    // one moved, the transaction may already be in (submitted before): the sequencer decides.
    let message = tx.message();
    let chain = ChainKeys::read(wallet, message)
        .await
        .unwrap_or_else(|e| fail(e));
    let names = Names {
        wallet: Some(&*wallet),
        programs: Vec::new(),
    };
    if chain.moved(message, &names).is_none() {
        let rows = file.rows(message).unwrap_or_else(|e| fail(e));
        chain
            .verify(message, &zone, &rows)
            .unwrap_or_else(|e| fail(format!("{path}: {e}")));
    }
    let tx = LeeTransaction::Public(tx);
    let hash = match wallet.client_owned().send_transaction(tx.clone()).await {
        Ok(hash) => {
            eprintln!("Submitted {hash}, waiting for a block...");
            hash
        },
        // Submitted before: its nonces are spent, so the sequencer refuses it again. If it's in a
        // block, that's its inclusion.
        Err(e) => {
            let hash = tx.hash();
            match wallet.get_transaction(hash).await {
                Ok(Some(_)) => {
                    eprintln!("Already submitted: {hash}");
                    hash
                },
                _ => fail(format!(
                    "the sequencer refused it: {e:#}\n   A signer's nonce may have moved since \
                     the export, or the fee no longer covers the base fees: export it again"
                )),
            }
        },
    };
    // A public transaction: nothing for the wallet's private accounts to catch up with.
    let landed = crate::private::landed(wallet, hash)
        .await
        .unwrap_or_else(|e| fail(e));
    let block = landed.block;
    println!("{hash}");
    landed.report_fee();
    if landed.reverted() {
        eprintln!(
            "⚠️  Included in block {block}, but it reverted: its fee was charged and nothing else \
             applied."
        );
        process::exit(EXIT_NO_CHANGE);
    }
    eprintln!("Included in block {block}.");
}
