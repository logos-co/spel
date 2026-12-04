//! `spel send`: deliver one message to an actor on LEZ's actor model.
//!
//! ```text
//! spel send --idl token.json --root alice@token --signer alice -- transfer --to bob --amount 300
//! ```
//!
//! The message is encoded from the IDL. The access list holds the root, each `--actor`, and
//! (unless `--no-auto-actors`) an actor on the root's program for every account-typed field.
//! Authority is per actor: `--signer ACCOUNT` authorizes its account's declared actors (a public
//! account with a signature, a private one with this wallet's authorization key), and
//! `--signer ACCOUNT@PROGRAM` that one actor; no other actor, not even another of the same
//! account. The guardrail printed before sending lists
//! them. Nothing else authorizes: not `--actor`, not the root.
//!
//! The wallet simulates the transaction first and doesn't send one that would be refused, by the
//! program or by LEZ's rules; `send` prints the reason and exits with [`EXIT_NO_CHANGE`].
//! Otherwise it reads every declared actor before and after inclusion and reports what changed.
//! Inclusion with no change (a no-op, or a refusal the simulation didn't foresee), or a revert,
//! also exits with [`EXIT_NO_CHANGE`].
//!
//! `--dry-run` prints the plan and sends nothing; `--export FILE` writes the signed public
//! transaction for its `--co-signer`s instead of sending it ([`crate::exchange`]).
//!
//! A call that declares a private account, or credits one with `--seal` / `--recover`, is a
//! privacy-preserving transaction ([`crate::private`]). Its access list isn't filled from the
//! message's fields: the wallet's simulation names each actor the call reaches that isn't
//! declared, and `send` adds it, without authority, and simulates again.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::process;

use lee::AccountId;
use lee_core::account::Actor;
use lee_core::native_token::NATIVE_TOKEN_PROGRAM_ID;
use serde_json::{json, Value};
use spel_framework_core::decode::decode_state;
use spel_framework_core::idl::{to_kebab, IdlMessage, IdlType, SpelIdl};
use wallet::account::{AccountIdWithPrivacy, Label};
use wallet::config::WalletConfigOverrides;
use wallet::{AccountIdentity, AccountMention, ExecutionFailureKind, FeeParams, WalletCore};

/// The wallet over the sequencer's RPC client.
pub type Wallet = WalletCore<sequencer_service_rpc::SequencerClient>;

use crate::cli::{encode_message, field_flag, parse_message_args};
use crate::deploy::StdoutToStderr;
use crate::hex::{decode_bytes_32, hex_encode};

/// Exit code when nothing changed: the message was refused in simulation (so it wasn't sent), or
/// it was included and changed no declared actor (a no-op, or a late refusal).
pub const EXIT_NO_CHANGE: i32 = 2;

pub const USAGE: &str =
    "Usage: spel [--idl <IDL>] send --root <ACCOUNT>[@<PROGRAM>] [--actor <ACCOUNT>[@<PROGRAM>]]... \
     [--signer <ACCOUNT>]... [--co-signer <ACCOUNT>]... [--seal <DEST>]... [--recover <DEST>]... \
     [--no-auto-actors] [--fee-payer <ACCOUNT>] [--binary <FILE>]... [--gas-limit <N>] \
     [--dry-run[=json]] [--export <FILE>] [--] <MESSAGE> [--field value]...";

/// How many undeclared actors a private send adds from simulation before giving up.
const MAX_INFERRED: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DryRun {
    Text,
    Json,
}

/// The flags after `send`, as given.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SendFlags {
    pub root: String,
    pub actors: Vec<String>,
    pub signers: Vec<String>,
    /// Signers whose keys are in other wallets: they sign the exported transaction (`spel sign`).
    pub co_signers: Vec<String>,
    /// Write the transaction to this file, signed by this wallet's signers, instead of sending.
    pub export: Option<String>,
    /// Credits sealed to their recipient: sent by private execution.
    pub seals: Vec<String>,
    /// Credits published with a recovery binding: sent by public execution.
    pub recovers: Vec<String>,
    pub no_auto_actors: bool,
    pub gas_limit: Option<u64>,
    pub dry_run: Option<DryRun>,
    pub message: String,
    pub message_args: Vec<String>,
    /// The global options the call was given (`--idl`, `--program`, `--fee-payer`, `--binary`),
    /// for the commands `send` prints. Not parsed from the send arguments.
    pub globals: Vec<String>,
}

/// The send flags that take a value: what comes after one is its value, not the message name.
pub const VALUE_FLAGS: &[&str] = &[
    "--root",
    "--actor",
    "--signer",
    "--co-signer",
    "--export",
    "--seal",
    "--recover",
    "--gas-limit",
];

/// Parse the arguments after `send`: send flags up to the message name, then the message's
/// own `--field value` pairs. A `--` before the message name is optional.
///
/// # Errors
/// A missing `--root` or message name, an unknown flag, or a flag without its value.
pub fn parse_send_args(args: &[String]) -> Result<SendFlags, String> {
    let mut flags = SendFlags::default();
    let mut root = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let mut value = |flag: &str| {
            iter.next()
                .filter(|v| !v.starts_with("--"))
                .cloned()
                .ok_or_else(|| format!("{flag} needs a value"))
        };
        match arg.as_str() {
            "--" => {},
            "--root" => root = Some(value("--root")?),
            "--actor" => flags.actors.push(value("--actor")?),
            "--signer" => flags.signers.push(value("--signer")?),
            "--co-signer" => flags.co_signers.push(value("--co-signer")?),
            "--export" => flags.export = Some(value("--export")?),
            "--seal" => flags.seals.push(value("--seal")?),
            "--recover" => flags.recovers.push(value("--recover")?),
            "--no-auto-actors" => flags.no_auto_actors = true,
            "--gas-limit" => {
                let raw = value("--gas-limit")?;
                flags.gas_limit = Some(
                    raw.parse()
                        .map_err(|e| format!("--gas-limit '{raw}': {e}"))?,
                );
            },
            "--dry-run" | "--dry-run=text" => flags.dry_run = Some(DryRun::Text),
            "--dry-run=json" => flags.dry_run = Some(DryRun::Json),
            flag if flag.starts_with('-') => return Err(format!("unknown send option '{flag}'")),
            message => {
                flags.message = message.to_owned();
                flags.message_args = iter.cloned().collect();
                break;
            },
        }
    }
    flags.root = root.ok_or("missing --root <ACCOUNT>[@<PROGRAM>]")?;
    if !flags.co_signers.is_empty() && flags.export.is_none() {
        return Err(
            "--co-signer signs in another wallet: pass --export <FILE> to write the \
                    transaction for it"
                .into(),
        );
    }
    if flags.export.is_some() && flags.dry_run.is_some() {
        return Err("pass --export or --dry-run, not both".into());
    }
    if flags.message.is_empty() {
        return Err("missing the message to send".into());
    }
    Ok(flags)
}

/// `alice@token` → (`alice`, `Some("token")`).
pub fn split_actor(raw: &str) -> (&str, Option<&str>) {
    match raw.rsplit_once('@') {
        Some((account, program)) => (account, Some(program)),
        None => (raw, None),
    }
}

/// Turns names into ids and back: base58 or hex ids, wallet labels for accounts, `spel.toml`
/// names for programs.
pub struct Names<'a> {
    pub wallet: Option<&'a Wallet>,
    pub programs: Vec<(String, AccountId)>,
}

impl Names<'_> {
    /// An account's id, public or private.
    ///
    /// # Errors
    /// If `raw` is neither an id nor a label in the wallet.
    pub fn account(&self, raw: &str) -> Result<AccountId, String> {
        Ok(match self.account_with_privacy(raw)? {
            AccountIdWithPrivacy::Public(id) | AccountIdWithPrivacy::Private(id) => id,
        })
    }

    /// An account and whether it's private: `Private/<id>`, `Public/<id>`, a wallet label, or a
    /// bare id (private when this wallet can witness it as a private account).
    ///
    /// # Errors
    /// If `raw` is neither an id nor a label in the wallet.
    pub fn account_with_privacy(&self, raw: &str) -> Result<AccountIdWithPrivacy, String> {
        if let Ok(bytes) = decode_bytes_32(raw) {
            let id = AccountId::new(bytes);
            return Ok(if raw.starts_with("Private/") {
                AccountIdWithPrivacy::Private(id)
            } else if raw.starts_with("Public/") || !self.is_private(id) {
                AccountIdWithPrivacy::Public(id)
            } else {
                AccountIdWithPrivacy::Private(id)
            });
        }
        let wallet = self.wallet.ok_or_else(|| {
            format!("'{raw}' is not an account id, and no wallet is open to resolve it as a label")
        })?;
        wallet
            .storage()
            .resolve_label(&Label::new(raw))
            .ok_or_else(|| format!("'{raw}' is not an account id or a wallet label"))
    }

    /// Whether this wallet witnesses `id` as a private account.
    pub fn is_private(&self, id: AccountId) -> bool {
        self.wallet
            .is_some_and(|w| w.resolve_private_account(id).is_some())
    }

    /// Whether this wallet witnesses `id` as a private PDA (owner-keyed or a group's).
    pub fn is_private_pda(&self, id: AccountId) -> bool {
        self.wallet.is_some_and(|w| {
            w.storage()
                .key_chain()
                .managed_private_account(id)
                .is_some_and(|m| matches!(m.kind, lee_core::PrivateAccountKind::Pda { .. }))
        })
    }

    /// A program: a `spel.toml` name, an id, or `native` (the native token program, whose actor
    /// on an account is its balance).
    ///
    /// # Errors
    /// If `raw` is neither an id nor a program named in `spel.toml`.
    pub fn program(&self, raw: &str) -> Result<AccountId, String> {
        if let Some((_, id)) = self.programs.iter().find(|(name, _)| name == raw) {
            return Ok(*id);
        }
        if raw == "native" {
            return Ok(NATIVE_TOKEN_PROGRAM_ID);
        }
        decode_bytes_32(raw).map(AccountId::new).map_err(|e| {
            format!("'{raw}' is not a program named in spel.toml, nor a program id: {e}")
        })
    }

    pub fn account_name(&self, id: AccountId) -> String {
        let label = self.wallet.and_then(|w| {
            [
                AccountIdWithPrivacy::Public(id),
                AccountIdWithPrivacy::Private(id),
            ]
            .into_iter()
            .find_map(|account| {
                w.storage()
                    .labels_for_account(account)
                    .next()
                    .map(|l| l.as_ref().to_owned())
            })
        });
        match label {
            Some(label) => format!("{label} ({id})"),
            None => id.to_string(),
        }
    }

    pub fn program_name(&self, id: AccountId) -> String {
        if id == NATIVE_TOKEN_PROGRAM_ID {
            return "native".into();
        }
        self.programs
            .iter()
            .find(|(_, p)| *p == id)
            .map_or_else(|| id.to_string(), |(name, _)| name.clone())
    }
}

/// One declared actor and why it is in the access list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Planned {
    pub account: AccountId,
    pub program: AccountId,
    /// Its account signs: a public `--signer`. The signature authorizes only the actors that
    /// `authorizes`.
    pub signs: bool,
    /// Witnessed through this wallet's keys in a privacy-preserving transaction.
    pub private: bool,
    /// Authorized: by its account's signature (public) or authorization key (private). Only a
    /// `--signer`'s declared actors are; an actor reached in simulation never is.
    pub authorizes: bool,
    /// A private PDA. Its keys never authorize it: only its program's seed grant can.
    pub pda: bool,
    pub reason: String,
}

impl Planned {
    /// Whether this transaction authorizes the actor: its account's signature, or a regular
    /// private account's authorization key.
    pub const fn authorized(&self) -> bool {
        self.authorizes && !self.pda
    }

    /// How the guardrail describes the actor's authority.
    fn authority(&self) -> &'static str {
        match (self.private, self.pda, self.authorizes, self.signs) {
            (true, true, _, _) => ", private PDA: only its program's seed grant can authorize it",
            (true, false, true, _) => ", private: authorized by this wallet's keys",
            (true, false, false, _) => ", private: not authorized",
            (false, _, true, _) => ", signs",
            (false, _, false, true) => ", not authorized: its account signs for other actors",
            (false, _, false, false) => "",
        }
    }
}

/// The access list, root first. Rules:
/// - the root, then each explicit actor;
/// - unless `auto` is off, an actor on the root's program for each account field, except an
///   account that already has an actor in the list;
/// - an actor on the root's program for each signer whose account has none yet, and each scoped
///   signer's actor;
/// - an actor is declared once. Its account signs when it is a signer, whole or scoped; it is
///   authorized when its account is a whole signer or it is a scoped signer's actor.
pub fn plan_access_list(
    root: Actor,
    explicit: &[Actor],
    field_accounts: &[(String, AccountId)],
    signers: &[AccountId],
    scoped: &[Actor],
    auto: bool,
) -> Vec<Planned> {
    let mut list: Vec<Planned> = Vec::new();
    let add = |list: &mut Vec<Planned>, account: AccountId, program: AccountId, reason: String| {
        if !list
            .iter()
            .any(|p| p.account == account && p.program == program)
        {
            let authorizes =
                signers.contains(&account) || scoped.contains(&Actor::new(account, program));
            list.push(Planned {
                account,
                program,
                signs: signers.contains(&account) || scoped.iter().any(|a| a.account_id == account),
                private: false,
                authorizes,
                pda: false,
                reason,
            });
        }
    };
    add(
        &mut list,
        root.account_id,
        root.program_account_id,
        "root".into(),
    );
    for actor in explicit {
        add(
            &mut list,
            actor.account_id,
            actor.program_account_id,
            "--actor".into(),
        );
    }
    if auto {
        for (field, account) in field_accounts {
            if !list.iter().any(|p| p.account == *account) {
                add(
                    &mut list,
                    *account,
                    root.program_account_id,
                    format!("field `{field}`"),
                );
            }
        }
    }
    for signer in signers {
        if !list.iter().any(|p| p.account == *signer) {
            add(
                &mut list,
                *signer,
                root.program_account_id,
                "--signer".into(),
            );
        }
    }
    for actor in scoped {
        add(
            &mut list,
            actor.account_id,
            actor.program_account_id,
            "--signer".into(),
        );
    }
    list
}

/// The account-typed field values of `message` (`account_id`, or `Option<account_id>` when not
/// `none`), as given in `args` after label resolution.
fn account_fields(
    message: &IdlMessage,
    args: &HashMap<String, Vec<String>>,
) -> Vec<(String, AccountId)> {
    message
        .fields
        .iter()
        .filter(|f| is_account_field(&f.type_))
        .filter_map(|f| {
            let raw = args.get(&field_flag(&f.name))?.last()?;
            let bytes = decode_bytes_32(raw).ok()?;
            Some((f.name.clone(), AccountId::new(bytes)))
        })
        .collect()
}

fn is_account_field(ty: &IdlType) -> bool {
    match ty {
        IdlType::Primitive(p) => p == "account_id",
        IdlType::Option { option } => {
            matches!(option.as_ref(), IdlType::Primitive(p) if p == "account_id")
        },
        _ => false,
    }
}

fn is_account_list(ty: &IdlType) -> bool {
    matches!(ty, IdlType::Vec { vec } if matches!(vec.as_ref(), IdlType::Primitive(p) if p == "account_id"))
}

/// Replace wallet labels and `keys:<FILE>` in account-typed fields (and in `Vec<account_id>`
/// elements) with their ids, so `--to bob` and `--to keys:bob.keys` work. Returns the accounts
/// named by their keys, with the `keys:<FILE>` that named them: foreign private accounts, which
/// no actor of this transaction can be.
fn resolve_account_fields(
    message: &IdlMessage,
    args: &mut HashMap<String, Vec<String>>,
    names: &Names<'_>,
) -> Result<BTreeMap<AccountId, String>, String> {
    let mut keyed = BTreeMap::new();
    for field in &message.fields {
        let list = is_account_list(&field.type_);
        if !list && !is_account_field(&field.type_) {
            continue;
        }
        let flag = field_flag(&field.name);
        let Some(values) = args.get_mut(&flag) else {
            continue;
        };
        for value in values.iter_mut() {
            if matches!(value.as_str(), "none" | "null" | "") {
                continue;
            }
            let mut resolve = |raw: &str| {
                let raw = raw.trim();
                let id = field_account(names, raw).map_err(|e| format!("--{flag}: {e}"))?;
                if raw.starts_with("keys:") {
                    keyed.insert(id, raw.to_owned());
                }
                Ok::<_, String>(id.to_string())
            };
            *value = if list {
                value
                    .split(',')
                    .map(&mut resolve)
                    .collect::<Result<Vec<_>, _>>()?
                    .join(",")
            } else {
                resolve(value)?
            };
        }
    }
    Ok(keyed)
}

/// The account a message field names: a wallet label, an id, or `keys:<FILE>` (a regular private
/// account known by its keys, `wallet account show-keys` output, whose id they derive).
///
/// Naming a recipient by its keys doesn't seal a credit to it: that stays `--seal`.
fn field_account(names: &Names<'_>, raw: &str) -> Result<AccountId, String> {
    match raw.strip_prefix("keys:") {
        Some(path) => {
            let (npk, vpk) =
                wallet::cli::read_keys_file(path).map_err(|e| format!("{raw}: {e:#}"))?;
            Ok(AccountId::from((&npk, &vpk)))
        },
        None => names.account(raw),
    }
}

/// Everything `send` would do, resolved.
struct Prepared {
    message_name: String,
    tag: u8,
    bytes: Vec<u8>,
    list: Vec<Planned>,
    /// Every signer, this wallet's and the co-signers.
    signers: Vec<AccountId>,
    /// The signers whose keys are in other wallets.
    co_signers: Vec<AccountId>,
    fee_payer: Option<AccountId>,
    /// A private call's `fee_payer` is public: it declares the fee in the message and signs,
    /// rather than paying in the proof.
    payer_declares: bool,
    /// Sent as a privacy-preserving transaction: an actor is private, a credit is sealed, or a
    /// credit's recovery binding isn't on chain yet.
    private: bool,
    /// The `--recover` destinations whose recovery binding is already on chain. The wallet reuses
    /// it, so they add nothing private: a call with nothing else private is sent publicly.
    bound_recovers: Vec<String>,
    /// The accounts message fields name by `keys:<FILE>`, with that value.
    keyed: BTreeMap<AccountId, String>,
}

///
/// `bound` are the `--recover` values whose destination already has a recovery binding on chain
/// ([`bound_recoveries`]).
fn prepare(
    flags: &SendFlags,
    idl: &SpelIdl,
    default_program: Option<&str>,
    fee_payer: Option<&str>,
    names: &Names<'_>,
    bound: &[String],
) -> Result<Prepared, String> {
    let message = idl.message(&flags.message).ok_or_else(|| {
        let known: Vec<String> = idl.messages.iter().map(|m| to_kebab(&m.name)).collect();
        format!(
            "no message '{}' in the {} IDL (messages: {})",
            flags.message,
            idl.name,
            known.join(", ")
        )
    })?;
    let mut args = parse_message_args(&flags.message_args, message);
    let keyed = resolve_account_fields(message, &mut args, names)?;
    let bytes = encode_message(idl, message, &args)?;

    let (root_account, root_program) = split_actor(&flags.root);
    let root_program = match root_program.or(default_program) {
        Some(program) => names.program(program)?,
        None => names.program(&idl.name).ok().ok_or_else(|| {
            format!(
                "--root {}: no program. Write {}@<PROGRAM>, pass --program, or name a \
                 [programs.{}] in spel.toml",
                flags.root, root_account, idl.name
            )
        })?,
    };
    let program_name = names.program_name(root_program);
    if names.programs.iter().any(|(name, _)| *name == program_name) && program_name != idl.name {
        return Err(format!(
            "the root is on the '{program_name}' program but the IDL is '{}'; pass the \
             {program_name} IDL",
            idl.name
        ));
    }
    // The accounts the caller declares, and which of them are private.
    let mut private_accounts = BTreeSet::new();
    let mut declared = |raw: &str| -> Result<AccountId, String> {
        Ok(match names.account_with_privacy(raw)? {
            AccountIdWithPrivacy::Public(id) => id,
            AccountIdWithPrivacy::Private(id) => {
                private_accounts.insert(id);
                id
            },
        })
    };
    let root = Actor::new(declared(root_account)?, root_program);
    let explicit = flags
        .actors
        .iter()
        .map(|raw| {
            let (account, program) = split_actor(raw);
            let program = match program {
                Some(p) => names.program(p)?,
                None => root_program,
            };
            Ok(Actor::new(declared(account)?, program))
        })
        .collect::<Result<Vec<_>, String>>()?;
    // A signer authorizes its account's declared actors, or with @PROGRAM that one actor: a
    // public account with a signature, a private one with this wallet's authorization key. A
    // private PDA has no such key: only its program's seed grant authorizes it.
    let signer_actors = flags
        .signers
        .iter()
        .map(|raw| {
            let (account, program) = split_actor(raw);
            let program = program.map(|p| names.program(p)).transpose()?;
            Ok((declared(account)?, program))
        })
        .collect::<Result<Vec<_>, String>>()?;
    let mut signers: Vec<AccountId> = signer_actors.iter().map(|(id, _)| *id).collect();
    let whole_signers: Vec<AccountId> = signer_actors
        .iter()
        .filter(|(_, program)| program.is_none())
        .map(|(id, _)| *id)
        .collect();
    let scoped_signers: Vec<Actor> = signer_actors
        .iter()
        .filter_map(|(id, program)| program.map(|program| Actor::new(*id, program)))
        .collect();
    let co_signers = flags
        .co_signers
        .iter()
        .map(|raw| declared(raw))
        .collect::<Result<Vec<_>, String>>()?;
    for (raw, id) in flags.co_signers.iter().zip(&co_signers) {
        if private_accounts.contains(id) {
            return Err(format!(
                "--co-signer {raw}: a co-signer signs, so it's a public account"
            ));
        }
        if signers.contains(id) {
            return Err(format!("--co-signer {raw} is a --signer too; pass one"));
        }
    }
    signers.extend(&co_signers);
    for (raw, id) in flags.signers.iter().zip(&signers) {
        if private_accounts.contains(id) && names.is_private_pda(*id) {
            return Err(format!(
                "--signer {raw}: a private PDA's keys don't authorize it, only its program's \
                 seed grant can; drop --signer"
            ));
        }
    }
    // The wallet publishes a recovery binding only for an address that has none: one already on
    // chain is reused, and its credit can go in a public transaction.
    let bound_recovers: Vec<String> = flags
        .recovers
        .iter()
        .filter(|raw| bound.contains(raw))
        .cloned()
        .collect();
    let private = !private_accounts.is_empty()
        || !flags.seals.is_empty()
        || flags.recovers.len() > bound_recovers.len();
    if private && flags.export.is_some() {
        return Err(
            "--export writes a public transaction, and this call is private (a private \
                    actor, --seal or --recover)"
                .into(),
        );
    }
    // A credit's recipient must be private. Without a wallet, a bare id can't be told apart, so
    // the check waits for the send.
    for raw in flags.seals.iter().chain(&flags.recovers) {
        if raw.starts_with("keys:") || (names.wallet.is_none() && !raw.starts_with("Public/")) {
            continue;
        }
        if let AccountIdWithPrivacy::Public(_) = names.account_with_privacy(raw)? {
            return Err(crate::private::public_destination(raw));
        }
    }
    // A public transaction's fee is paid by a public account. A private one's is paid in the
    // proof by a private account of this wallet, or declared by a public account that signs.
    let fee_payer = fee_payer
        .map(|raw| match (names.account_with_privacy(raw)?, private) {
            (AccountIdWithPrivacy::Public(id), _) | (AccountIdWithPrivacy::Private(id), true) => {
                Ok((raw, id))
            },
            (AccountIdWithPrivacy::Private(_), false) if !flags.recovers.is_empty() => {
                Err(format!(
                    "--fee-payer {raw}: every --recover destination's recovery binding is already \
                     on chain, so nothing in this call is private and it's sent as a public \
                     transaction, whose fee a public account pays; name one"
                ))
            },
            (AccountIdWithPrivacy::Private(_), false) => Err(format!(
                "--fee-payer {raw}: a public call's fee is paid by a public account; name one"
            )),
        })
        .transpose()?;
    let payer_declares = private
        && fee_payer.is_some_and(|(raw, _)| {
            matches!(
                names.account_with_privacy(raw),
                Ok(AccountIdWithPrivacy::Public(_))
            )
        });

    // A private call's undeclared actors come from simulation, not from the message's fields: a
    // field may name a private account no one in this transaction can witness.
    let mut fields = account_fields(message, &args);
    fields.retain(|(_, account)| !keyed.contains_key(account));
    let mut whole: Vec<AccountId> = whole_signers;
    whole.extend(&co_signers);
    let mut list = plan_access_list(
        root,
        &explicit,
        &fields,
        &whole,
        &scoped_signers,
        !flags.no_auto_actors && !private,
    );
    // Each signing account once, in the order given.
    let mut unique: Vec<AccountId> = Vec::with_capacity(signers.len());
    for signer in signers {
        if !unique.contains(&signer) {
            unique.push(signer);
        }
    }
    let signers = unique;
    for planned in &mut list {
        planned.private = private_accounts.contains(&planned.account);
        // A private signer authorizes with its key, not a signature.
        planned.signs &= !planned.private;
        planned.pda = planned.private && names.is_private_pda(planned.account);
        // A private PDA's keys never authorize it.
        planned.authorizes &= !planned.pda;
    }
    // A proof's public payer signs only through an actor of the call it authorizes.
    if let Some((raw, payer)) = fee_payer.filter(|_| payer_declares) {
        if !list
            .iter()
            .any(|p| p.account == payer && p.signs && p.authorized())
        {
            return Err(format!(
                "--fee-payer {raw}: a public account pays a private call's fee by declaring it, \
                 under a signature that authorizes one of its actors in the call; authorize one \
                 (--signer {raw}, or --signer {raw}@<PROGRAM>), or name a private account of \
                 this wallet. The authority isn't scoped to the fee: the programs the call runs \
                 can act for that actor (authorizing {raw}@native lets them spend its balance)"
            ));
        }
    }
    let fee_payer = fee_payer.map(|(_, id)| id);
    Ok(Prepared {
        message_name: message.name.clone(),
        tag: message.tag,
        bytes,
        list,
        signers,
        co_signers,
        fee_payer,
        payer_declares,
        private,
        bound_recovers,
        keyed,
    })
}

/// The `--recover` values whose destination already has a recovery binding on chain, looked up
/// as the wallet does before it sends. A value that names no private account is left for
/// [`prepare`] to refuse.
///
/// # Errors
/// If the sequencer can't be asked.
async fn bound_recoveries(
    wallet: &Wallet,
    names: &Names<'_>,
    recovers: &[String],
) -> Result<Vec<String>, String> {
    let mut bound = Vec::new();
    for raw in recovers {
        // spel addresses a credit to the destination's account id, never a blinded address.
        let address = match field_account(names, raw) {
            Ok(id) if raw.starts_with("keys:") => id,
            Ok(_) => match names.account_with_privacy(raw) {
                Ok(AccountIdWithPrivacy::Private(id)) => id,
                _ => continue,
            },
            Err(_) => continue,
        };
        let binding = wallet
            .get_recovery_binding(address)
            .await
            .map_err(|e| format!("--recover {raw}: looking up its recovery binding: {e:#}"))?;
        if binding.is_some() {
            bound.push(raw.clone());
        }
    }
    Ok(bound)
}

fn actor_name(names: &Names<'_>, account: AccountId, program: AccountId) -> String {
    format!(
        "({}, {})",
        names.account_name(account),
        names.program_name(program)
    )
}

/// The access list, then per signer every actor its signature authorizes.
fn print_guardrail(prepared: &Prepared, flags: &SendFlags, names: &Names<'_>) {
    eprint!("{}", guardrail(prepared, flags, names));
}

/// What [`print_guardrail`] prints; an exported transaction's summary.
fn guardrail(prepared: &Prepared, flags: &SendFlags, names: &Names<'_>) -> String {
    #[expect(
        clippy::indexing_slicing,
        reason = "plan puts the root first in every access list"
    )]
    let root = &prepared.list[0];
    let mut out: Vec<String> = Vec::new();
    out.push(format!(
        "{} (tag {}, {} bytes) to {}{}",
        to_kebab(&prepared.message_name),
        prepared.tag,
        prepared.bytes.len(),
        actor_name(names, root.account, root.program),
        if prepared.private {
            ", as a privacy-preserving transaction"
        } else {
            ""
        }
    ));
    out.push("Access list:".to_owned());
    for planned in &prepared.list {
        out.push(format!(
            "  {:<60} {}{}",
            actor_name(names, planned.account, planned.program),
            planned.reason,
            planned.authority()
        ));
    }
    for seal in &flags.seals {
        out.push(format!("Credit sealed to {seal}"));
    }
    for recover in &flags.recovers {
        out.push(if !prepared.bound_recovers.contains(recover) {
            format!("Credit to {recover}, with a recovery binding")
        } else if prepared.private {
            format!(
                "Credit to {recover}: its recovery binding is already on chain, and the wallet \
                 reuses it (--recover {recover} adds nothing)"
            )
        } else {
            format!(
                "Credit to {recover}: its recovery binding is already on chain, so it is \
                 published by a public transaction (--recover {recover} adds nothing)"
            )
        });
    }
    if prepared.signers.is_empty() {
        out.push("No signers: no actor is authorized.".to_owned());
    }
    for signer in &prepared.signers {
        let private = prepared
            .list
            .iter()
            .any(|p| p.account == *signer && p.private);
        out.push(format!(
            "{} {}. In this transaction that authorizes:",
            names.account_name(*signer),
            if private {
                "authorizes with this wallet's key"
            } else if prepared.co_signers.contains(signer) {
                "co-signs, from another wallet (spel sign)"
            } else {
                "signs"
            }
        ));
        for planned in prepared
            .list
            .iter()
            .filter(|p| p.account == *signer && p.authorized())
        {
            let role = if planned.reason == "root" {
                "root"
            } else {
                "reachable: any program in the conversation can send it owner messages"
            };
            out.push(format!(
                "  {:<60} {role}",
                actor_name(names, planned.account, planned.program)
            ));
        }
    }
    if let Some(payer) = prepared.fee_payer {
        out.push(format!(
            "Fee payer: {}{}",
            names.account_name(payer),
            if prepared.payer_declares {
                " (public: declares the fee and signs, outside the proof)"
            } else {
                ""
            }
        ));
    } else if prepared.private && !prepared.list.iter().any(|p| p.private && p.authorized()) {
        // With no authorized private account, the wallet picks the payer among its own.
        out.push(
            "Fee payer: an owned private account the wallet picks (no private signer; \
             --fee-payer chooses one)"
                .to_owned(),
        );
    }
    out.iter().map(|line| format!("{line}\n")).collect()
}

fn dry_run_json(prepared: &Prepared, flags: &SendFlags) -> Value {
    #[expect(
        clippy::indexing_slicing,
        reason = "plan puts the root first in every access list"
    )]
    let root = &prepared.list[0];
    json!({
        "message": { "name": prepared.message_name, "tag": prepared.tag, "hex": hex_encode(&prepared.bytes) },
        "root": { "account": root.account.to_string(), "program": root.program.to_string() },
        "actors": prepared.list.iter().map(|p| json!({
            "account": p.account.to_string(),
            "program": p.program.to_string(),
            "authorizes": p.authorized(),
            "private": p.private,
            "pda": p.pda,
            "reason": p.reason,
        })).collect::<Vec<_>>(),
        "signers": prepared.signers.iter().map(ToString::to_string).collect::<Vec<_>>(),
        "fee_payer": prepared.fee_payer.map(|p| p.to_string()),
        "private": prepared.private,
        "seal": flags.seals,
        "recover": flags.recovers,
        "recover_bound": prepared.bound_recovers,
    })
}

/// Open the wallet `LEE_WALLET_HOME_DIR` names, with its password from `LEE_WALLET_PASSWORD` or a
/// prompt.
///
/// # Errors
/// If the wallet can't be found or opened.
pub fn open_wallet(gas_limit: Option<u64>) -> Result<Wallet, String> {
    let overrides = gas_limit.map(|gas_limit| WalletConfigOverrides {
        gas_limit: Some(gas_limit),
        ..Default::default()
    });
    let config_path = wallet::utils::fetch_config_path().map_err(|e| format!("{e:#}"))?;
    let storage_path =
        wallet::utils::fetch_persistent_storage_path().map_err(|e| format!("{e:#}"))?;
    let password = wallet::utils::read_password(&storage_path).map_err(|e| format!("{e:#}"))?;
    Wallet::new_update_chain(config_path, storage_path, overrides, &password)
        .map_err(|e| format!("{e:#}"))
}

async fn read_states(wallet: &Wallet, list: &[Planned]) -> Result<Vec<Vec<u8>>, String> {
    let mut states = Vec::with_capacity(list.len());
    for planned in list {
        let view = wallet
            .get_account_view(Actor::new(planned.account, planned.program))
            .await
            .map_err(|e| format!("reading {}: {e:#}", planned.account))?;
        states.push(
            view.map(|account| account.data.actor_state(planned.program).to_vec())
                .unwrap_or_default(),
        );
    }
    Ok(states)
}

/// An actor state as JSON when the IDL describes its program, else its size.
fn render_state(bytes: &[u8], program: AccountId, idl_program: AccountId, idl: &SpelIdl) -> String {
    if program == NATIVE_TOKEN_PROGRAM_ID {
        return lee_core::native_token::decode_balance(bytes).map_or_else(
            |_| format!("{} bytes", bytes.len()),
            |balance| format!("balance {balance}"),
        );
    }
    if bytes.is_empty() {
        return "none".into();
    }
    if program == idl_program {
        if let Ok(value) = decode_state(bytes, idl) {
            return value.to_string();
        }
    }
    format!("{} bytes", bytes.len())
}

/// Run `spel send`. Exits non-zero on any error, and with [`EXIT_NO_CHANGE`] when the message
/// was refused in simulation, reverted, or the included transaction changed no declared actor.
///
/// A privacy-preserving transaction loads the programs it runs from `binaries` (the `--binary`
/// files) and `configured` (spel.toml's), each matched by ImageID to the deployed code, else from
/// the chain.
#[allow(clippy::too_many_arguments)]
pub async fn send_command(
    args: &[String],
    idl: &SpelIdl,
    default_program: Option<&str>,
    fee_payer: Option<&str>,
    programs: Vec<(String, AccountId)>,
    binaries: Vec<String>,
    configured: Vec<String>,
    globals: Vec<String>,
) {
    let mut flags = parse_send_args(args).unwrap_or_else(|e| {
        eprintln!("❌ {e}");
        eprintln!("{USAGE}");
        process::exit(1);
    });
    flags.globals = globals;

    // The wallet resolves labels and signs. A dry run works without one, on raw ids.
    let mut wallet = match open_wallet(flags.gas_limit) {
        Ok(wallet) => Some(wallet),
        Err(e) if flags.dry_run.is_some() => {
            eprintln!("⚠️  No wallet ({e}): labels won't resolve and signing keys aren't checked.");
            None
        },
        Err(e) => fail(format!(
            "Failed to open the wallet: {e}\n   Set LEE_WALLET_HOME_DIR"
        )),
    };
    let prepared = {
        let names = Names {
            wallet: wallet.as_ref(),
            programs: programs.clone(),
        };
        // Without a wallet (a dry run), bindings can't be looked up: every --recover counts.
        let bound = match &wallet {
            Some(wallet) => bound_recoveries(wallet, &names, &flags.recovers)
                .await
                .unwrap_or_else(|e| fail(e)),
            None => Vec::new(),
        };
        let prepared = prepare(&flags, idl, default_program, fee_payer, &names, &bound)
            .unwrap_or_else(|e| fail(e));
        if let Some(wallet) = &wallet {
            // A co-signer signs in its own wallet.
            let public_signers = prepared
                .list
                .iter()
                .filter(|p| p.signs && !prepared.co_signers.contains(&p.account))
                .map(|p| p.account)
                .collect::<BTreeSet<_>>();
            for signer in &public_signers {
                if wallet.get_account_initial_key(*signer).is_none() {
                    fail(format!(
                        "--signer {}: this wallet doesn't hold its signing key",
                        names.account_name(*signer)
                    ));
                }
            }
            // The payer authorizes its fee: a public one signs, a private one is an owned regular
            // account (a PDA has no authorization key).
            if let Some(payer) = prepared
                .fee_payer
                .filter(|payer| !prepared.co_signers.contains(payer))
            {
                let in_proof = prepared.private && !prepared.payer_declares;
                let held = if in_proof {
                    wallet
                        .storage()
                        .key_chain()
                        .managed_private_account(payer)
                        .is_some_and(|m| matches!(m.kind, lee_core::PrivateAccountKind::Regular))
                } else {
                    wallet.get_account_initial_key(payer).is_some()
                };
                if !held {
                    fail(format!(
                        "--fee-payer {}: this wallet doesn't hold its {}",
                        names.account_name(payer),
                        if in_proof {
                            "keys (a private fee payer is an owned account, not a PDA)"
                        } else {
                            "signing key"
                        }
                    ));
                }
            }
        }
        match flags.dry_run {
            Some(DryRun::Json) => {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&dry_run_json(&prepared, &flags))
                        .unwrap_or_default()
                );
                return;
            },
            Some(DryRun::Text) => {
                print_guardrail(&prepared, &flags, &names);
                eprintln!("Message: {}", hex_encode(&prepared.bytes));
                if prepared.private && !flags.no_auto_actors {
                    eprintln!(
                        "Private: the actors the call reaches beyond these are found when it's \
                         sent (the wallet simulates before proving)."
                    );
                }
                eprintln!("Dry run: nothing sent.");
                return;
            },
            None => print_guardrail(&prepared, &flags, &names),
        }
        prepared
    };
    let Some(wallet) = wallet.as_mut() else {
        unreachable!("only a dry run proceeds without a wallet")
    };
    if let Some(path) = &flags.export {
        let loader = crate::private::Programs::new(binaries, configured);
        send_export(wallet, &prepared, &flags, path, programs, loader).await;
        return;
    }
    if prepared.private {
        let loader = crate::private::Programs::new(binaries, configured);
        send_private(wallet, prepared, &flags, idl, programs, loader).await;
    } else {
        send_public(wallet, &prepared, idl, programs).await;
    }
}

fn fail(msg: impl std::fmt::Display) -> ! {
    eprintln!("❌ {msg}");
    process::exit(1);
}

async fn send_public(
    wallet: &Wallet,
    prepared: &Prepared,
    idl: &SpelIdl,
    programs: Vec<(String, AccountId)>,
) {
    let names = Names {
        wallet: Some(wallet),
        programs,
    };
    let before = read_states(wallet, &prepared.list)
        .await
        .unwrap_or_else(|e| fail(e));
    let mentions: Vec<AccountMention> = prepared
        .list
        .iter()
        .map(|p| AccountMention {
            identity: if p.signs {
                AccountIdentity::Public(p.account)
            } else {
                AccountIdentity::PublicNoSign(p.account)
            },
            program_account_id: p.program,
            authorizes: p.authorizes,
            address_openings: BTreeSet::new(),
        })
        .collect();

    let hash = {
        // The wallet prints on stdout; keep stdout for the transaction hash.
        let _quiet = StdoutToStderr::new();
        let hash = match wallet
            .send_pub_tx_paid_by(mentions, 0, prepared.bytes.clone(), prepared.fee_payer)
            .await
        {
            Ok(hash) => hash,
            // The wallet simulates first and won't send a transaction that would be refused
            // (by the program or LEZ's rules), since it would still pay its fee.
            Err(ExecutionFailureKind::SimulatedRevert(reason)) => {
                eprintln!("⚠️  Refused in simulation, so not sent: {reason}");
                process::exit(EXIT_NO_CHANGE);
            },
            Err(e) => fail(format!("send refused by the wallet: {e:#}")),
        };
        eprintln!("Submitted {hash}, waiting for a block...");
        hash
    };
    // A public transaction can land reverted too: it passed simulation, but the state it ran on
    // changed before its block. Its fee is charged, nothing else applies.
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

    let after = read_states(wallet, &prepared.list)
        .await
        .unwrap_or_else(|e| fail(e));
    report_changes(&names, &prepared.list, &before, &after, block, idl);
}

/// Write the public transaction to `path` for its co-signers: measured with every signer
/// authorized, signed by this wallet's.
async fn send_export(
    wallet: &Wallet,
    prepared: &Prepared,
    flags: &SendFlags,
    path: &str,
    programs: Vec<(String, AccountId)>,
    mut loader: crate::private::Programs,
) {
    let names = Names {
        wallet: Some(wallet),
        programs,
    };
    let signers: BTreeSet<AccountId> = prepared.signers.iter().copied().collect();
    // The payer signs: --fee-payer, else the first signer, ours before the co-signers.
    let payer = prepared
        .fee_payer
        .or_else(|| prepared.signers.first().copied())
        .unwrap_or_else(|| fail("--export: no signer to pay the fee; pass --fee-payer"));
    let mut signers = signers;
    signers.insert(payer);
    // A signature authorizes only the actors the plan marks.
    let actors: Vec<(Actor, lee::Authority)> = prepared
        .list
        .iter()
        .map(|p| {
            let authority = if p.authorized() {
                lee::Authority::Signer
            } else {
                lee::Authority::None
            };
            (Actor::new(p.account, p.program), authority)
        })
        .collect();
    let Some(&(root, _)) = actors.first() else {
        unreachable!("the access list starts with the root")
    };
    let built = match crate::exchange::build(
        wallet,
        root,
        prepared.bytes.clone(),
        &actors,
        &signers,
        payer,
        &mut loader,
        &names,
    )
    .await
    {
        Ok(built) => built,
        Err(crate::exchange::BuildError::Refused(reason)) => {
            eprintln!("⚠️  Refused in simulation, so not written: {reason}");
            process::exit(EXIT_NO_CHANGE);
        },
        Err(crate::exchange::BuildError::Failed(e)) => fail(e),
    };
    if let Some(fee) = &built.message.fee {
        eprintln!(
            "Fee: at most {} from {} ({} cycles measured, gas limit {})",
            fee.max_fee,
            names.account_name(payer),
            built.cycles,
            fee.gas_limit
        );
    }
    let zone = wallet
        .zone()
        .await
        .unwrap_or_else(|e| fail(format!("reading the chain's zone: {e:?}")));
    let file =
        crate::exchange::TxFile::new(&built.message, &zone, guardrail(prepared, flags, &names));
    crate::exchange::export(wallet, file, path, &names)
        .await
        .unwrap_or_else(|e| fail(e));
}

/// A privacy-preserving transaction: proved with the programs it runs, with private actors
/// witnessed through this wallet's keys. Undeclared actors the simulation reaches are added, one
/// at a time.
async fn send_private(
    wallet: &mut Wallet,
    mut prepared: Prepared,
    flags: &SendFlags,
    idl: &SpelIdl,
    programs: Vec<(String, AccountId)>,
    mut loader: crate::private::Programs,
) {
    // Every program a declared actor is on, before the first simulation.
    {
        let names = Names {
            wallet: Some(&*wallet),
            programs: programs.clone(),
        };
        for planned in &prepared.list {
            load_program(&mut loader, wallet, &names, planned.program).await;
        }
    }

    let mut before = Vec::with_capacity(prepared.list.len());
    for planned in &prepared.list {
        before.push(
            crate::private::actor_state(wallet, planned.account, planned.program, planned.private)
                .await
                .unwrap_or_else(|e| fail(e)),
        );
    }
    // A public payer declares the fee: the wallet takes it from its fee parameters, not as the
    // in-proof payer.
    let in_proof_payer = if prepared.payer_declares {
        wallet.set_fee_params(FeeParams {
            payer: prepared.fee_payer.map(AccountIdWithPrivacy::Public),
            ..FeeParams::default()
        });
        None
    } else {
        prepared.fee_payer
    };
    let mut inferred = 0;
    let hash = loop {
        let names = Names {
            wallet: Some(&*wallet),
            programs: programs.clone(),
        };
        let mentions = prepared
            .list
            .iter()
            .map(|planned| mention(wallet, planned))
            .collect::<Result<Vec<_>, String>>()
            .unwrap_or_else(|e| fail(e));
        let destinations = |raws: &[String]| {
            raws.iter()
                .map(|raw| crate::private::destination(&names, raw))
                .collect::<Result<Vec<_>, String>>()
                .unwrap_or_else(|e| fail(e))
        };
        let delivery = crate::private::delivery(
            wallet,
            destinations(&flags.recovers),
            destinations(&flags.seals),
        )
        .unwrap_or_else(|e| fail(e));

        let sent = {
            let _quiet = StdoutToStderr::new();
            wallet
                .send_tx_with_pre_check(
                    mentions,
                    0,
                    prepared.bytes.clone(),
                    &loader.catalog,
                    None,
                    delivery,
                    in_proof_payer,
                    |_| Ok(()),
                )
                .await
        };
        let error = match sent {
            Ok((hash, _)) => break hash,
            Err(error) => error,
        };
        // A program the call reaches is loaded, whatever --no-auto-actors says: code grants no
        // authority.
        if let Some(program) = crate::private::undeclared_program(&error) {
            if loader.has(program) {
                fail(format!(
                    "the simulation reaches program {}, which is loaded: {error:#}",
                    names.program_name(program)
                ));
            }
            load_program(&mut loader, wallet, &names, program).await;
            continue;
        }
        let reached = (!flags.no_auto_actors)
            .then(|| crate::private::undeclared_actor(&error))
            .flatten();
        if let Some(actor) = reached.filter(|_| inferred >= MAX_INFERRED) {
            // Past the cap: show what was added and what's next, and let the caller decide.
            eprintln!("{}", cap_report(&prepared.list, actor, flags, &names));
            process::exit(EXIT_NO_CHANGE);
        }
        let Some(actor) = reached else {
            if let Some(reason) = crate::private::refusal(&error) {
                eprintln!("⚠️  Refused in simulation, so not sent: {reason}");
                process::exit(EXIT_NO_CHANGE);
            }
            let error = format!("{error:#}");
            // The wallet's only report of it is this text (`InvalidInput`).
            if let Some(to) = crate::private::unsealed_destination(&error) {
                fail(format!(
                    "send refused by the wallet: {error}\n{}",
                    seal_hint(to, &prepared, flags, &names)
                ));
            }
            if error.contains("no private account to pay its fee") {
                fail(format!(
                    "send refused by the wallet: {error}\n   No private account of this wallet \
                     can pay the fee: authorize one that can (--signer <PRIVATE ACCOUNT>), or \
                     name the payer (--fee-payer <PRIVATE ACCOUNT>)"
                ));
            }
            fail(format!("send refused by the wallet: {error}"))
        };
        let (account, program) = (actor.account_id, actor.program_account_id);
        if prepared
            .list
            .iter()
            .any(|p| p.account == account && p.program == program)
        {
            fail(format!(
                "the simulation reaches {}, which is declared: {error:#}",
                actor_name(&names, account, program)
            ));
        }
        let reached = reached_actor(&prepared.list, account, program, &names);
        eprintln!(
            "  + {:<58} reached in simulation{}",
            actor_name(&names, account, program),
            reached.authority()
        );
        before.push(
            crate::private::actor_state(wallet, account, program, reached.private)
                .await
                .unwrap_or_else(|e| fail(e)),
        );
        prepared.list.push(reached);
        load_program(&mut loader, wallet, &names, program).await;
        inferred += 1;
    };
    for path in loader.unused() {
        eprintln!(
            "⚠️  --binary {path} is the code of no program this call ran, so it wasn't used (a \
             stale build?)"
        );
    }
    eprintln!("Submitted {hash}, waiting for a block...");
    let crate::private::Settled { landed, synced } = crate::private::settle(wallet, hash)
        .await
        .unwrap_or_else(|e| fail(e));
    let block = landed.block;
    println!("{hash}");
    landed.report_fee();

    let names = Names {
        wallet: Some(&*wallet),
        programs,
    };
    if inferred > 0 {
        eprintln!(
            "The same call, declared: {}",
            explicit_command(&prepared.list, flags, &names, false)
        );
    }
    if landed.reverted() {
        eprintln!(
            "⚠️  Included in block {block}, but it reverted: its fee was charged and nothing else \
             applied."
        );
        process::exit(EXIT_NO_CHANGE);
    }
    if !synced {
        // The private states would be the wallet's stale copy: no diff rather than a wrong one.
        eprintln!("Included in block {block}; what changed can't be shown until the wallet syncs.");
        return;
    }
    let mut after = Vec::with_capacity(prepared.list.len());
    for planned in &prepared.list {
        after.push(
            crate::private::actor_state(wallet, planned.account, planned.program, planned.private)
                .await
                .unwrap_or_else(|e| fail(e)),
        );
    }
    report_changes(&names, &prepared.list, &before, &after, block, idl);
}

/// An actor of a privacy-preserving transaction, with its account's authority only if
/// `planned.authorizes`.
fn mention(wallet: &Wallet, planned: &Planned) -> Result<AccountMention, String> {
    let identity = if planned.private {
        crate::private::private_identity(wallet, planned.account)?
    } else if planned.signs {
        AccountIdentity::Public(planned.account)
    } else {
        AccountIdentity::PublicNoSign(planned.account)
    };
    let mention = identity.select_program_actor_state(planned.program);
    Ok(if planned.authorizes {
        mention
    } else {
        mention.without_authorization()
    })
}

/// How to add an actor the simulation reached, `(account, program)`, which isn't declared: always
/// without authority, since LEZ scopes authority to the actors that carry it.
/// - a new account comes in as a regular private account with only its nullifier key, or a public
///   one unsigned;
/// - an account already in the list comes in as it is there (signing, or witnessed by this
///   wallet's keys), but the new actor isn't authorized.
fn reached_actor(
    list: &[Planned],
    account: AccountId,
    program: AccountId,
    names: &Names<'_>,
) -> Planned {
    let reason = "reached in simulation".to_owned();
    match list.iter().find(|p| p.account == account) {
        Some(holder) => Planned {
            program,
            reason,
            authorizes: false,
            ..holder.clone()
        },
        None => {
            let private = names.is_private(account);
            Planned {
                account,
                program,
                signs: false,
                private,
                authorizes: false,
                pda: private && names.is_private_pda(account),
                reason,
            }
        },
    }
}

/// Why a private send stopped at [`MAX_INFERRED`] inferred actors: those added, `next` (the one
/// past the cap), and the command that declares them all and still infers.
fn cap_report(list: &[Planned], next: Actor, flags: &SendFlags, names: &Names<'_>) -> String {
    let (account, program) = (next.account_id, next.program_account_id);
    let mut declared = list.to_vec();
    declared.push(reached_actor(&declared, account, program, names));
    let added = list
        .iter()
        .filter(|p| p.reason == "reached in simulation")
        .map(|p| format!("\n   + {}", actor_name(names, p.account, p.program)))
        .collect::<String>();
    format!(
        "⚠️  Not sent: the call reaches more than {MAX_INFERRED} undeclared actors, the most spel \
         adds by itself. Added:{added}\n   next: {}\nIf these are expected, declare them; spel \
         infers any further ones from there:\n   {}",
        actor_name(names, account, program),
        explicit_command(&declared, flags, names, true)
    )
}

/// What to do when private execution sends an async message to `to` and nothing seals it: the
/// recipient's keys are missing (or, for a public account, its declaration).
fn seal_hint(to: AccountId, prepared: &Prepared, flags: &SendFlags, names: &Names<'_>) -> String {
    let with_seal = |seal: &str| {
        let mut flags = flags.clone();
        flags.seals.push(seal.to_owned());
        explicit_command(&prepared.list, &flags, names, !flags.no_auto_actors)
    };
    let intro = format!(
        "   The call sends an async message from private execution to {}, and no --seal names its \
         recipient, so the wallet can't seal it.",
        names.account_name(to)
    );
    if let Some(keys) = prepared.keyed.get(&to) {
        return format!(
            "{intro} Seal it to the keys the message names:\n   {}",
            with_seal(keys)
        );
    }
    if names.is_private(to) {
        let mut hint = format!(
            "{intro} Seal it to this wallet's account:\n   {}",
            with_seal(&format!("Private/{to}"))
        );
        if flags.seals.is_empty() && flags.recovers.is_empty() {
            hint.push_str(&format!(
                "\n   Or, for it to apply in this transaction, declare the actor it goes to: --actor \
                 Private/{to}@<PROGRAM>"
            ));
        }
        return hint;
    }
    format!(
        "{intro} If it's a private account, add its keys (`wallet account show-keys` output from \
         its owner):\n   {}\n   If it's a public account, declare the actor it goes to: --actor \
         {to}@<PROGRAM>",
        with_seal("keys:<FILE>")
    )
}

/// Load `program` for a private call unless it's ready, and say where it came from.
async fn load_program(
    loader: &mut crate::private::Programs,
    wallet: &Wallet,
    names: &Names<'_>,
    program: AccountId,
) {
    if loader.has(program) {
        return;
    }
    let source = loader
        .load(wallet, program)
        .await
        .unwrap_or_else(|e| fail(e));
    eprintln!("  program {}: from {source}", names.program_name(program));
}

/// `spel send` with every actor of `list` (root first) declared, and nothing more inferred unless
/// `infer`.
fn explicit_command(list: &[Planned], flags: &SendFlags, names: &Names<'_>, infer: bool) -> String {
    let actor = |p: &Planned| {
        let account = if p.private {
            format!("Private/{}", p.account)
        } else {
            p.account.to_string()
        };
        format!("{account}@{}", names.program_name(p.program))
    };
    let mut words = vec!["spel".to_owned()];
    words.extend(flags.globals.iter().cloned());
    #[expect(
        clippy::indexing_slicing,
        reason = "plan puts the root first in every access list"
    )]
    let (root, others) = (&list[0], &list[1..]);
    words.extend(["send".to_owned(), "--root".to_owned(), actor(root)]);
    for planned in others {
        if planned.reason != "--signer" {
            words.extend(["--actor".to_owned(), actor(planned)]);
        }
    }
    // Authority is per actor, so each authorized actor is a scoped --signer: the command
    // authorizes exactly what this call did, and no actor it reached.
    for planned in list.iter().filter(|p| p.authorized()) {
        words.extend(["--signer".to_owned(), actor(planned)]);
    }
    let repeated = |flag: &str, values: &[String]| {
        values
            .iter()
            .flat_map(|value| [flag.to_owned(), value.clone()])
            .collect::<Vec<_>>()
    };
    words.extend(repeated("--seal", &flags.seals));
    words.extend(repeated("--recover", &flags.recovers));
    if let Some(gas_limit) = flags.gas_limit {
        words.extend(["--gas-limit".to_owned(), gas_limit.to_string()]);
    }
    if !infer {
        words.push("--no-auto-actors".to_owned());
    }
    words.push("--".to_owned());
    words.push(flags.message.clone());
    words.extend(flags.message_args.iter().cloned());
    words
        .iter()
        .map(|word| shell_word(word))
        .collect::<Vec<_>>()
        .join(" ")
}

/// `word` as a POSIX shell reads it back: as is when it holds only safe characters, else
/// single-quoted.
fn shell_word(word: &str) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || "@%+=:,./_-".contains(c);
    if !word.is_empty() && word.chars().all(safe) {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

/// Each declared actor whose state changed, before and after. Exits with [`EXIT_NO_CHANGE`] when
/// none did.
fn report_changes(
    names: &Names<'_>,
    list: &[Planned],
    before: &[Vec<u8>],
    after: &[Vec<u8>],
    block: u64,
    idl: &SpelIdl,
) {
    #[expect(
        clippy::indexing_slicing,
        reason = "plan puts the root first in every access list"
    )]
    let root_program = list[0].program;
    let changed: Vec<_> = list
        .iter()
        .zip(before.iter().zip(after))
        .filter(|(_, (b, a))| b != a)
        .collect();
    if changed.is_empty() {
        eprintln!(
            "⚠️  Included in block {block}, but no declared actor changed: a no-op, or the \
             program refused it after the simulation passed."
        );
        process::exit(EXIT_NO_CHANGE);
    }
    eprintln!("Included in block {block}. Changed:");
    for (planned, (b, a)) in changed {
        eprintln!("  {}", actor_name(names, planned.account, planned.program));
        eprintln!(
            "    before: {}",
            render_state(b, planned.program, root_program, idl)
        );
        eprintln!(
            "    after:  {}",
            render_state(a, planned.program, root_program, idl)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    fn id(byte: u8) -> AccountId {
        AccountId::new([byte; 32])
    }

    #[test]
    fn every_value_flag_takes_a_value() {
        // VALUE_FLAGS tells the global parser where send's flags end; it has to match this one.
        for flag in VALUE_FLAGS {
            let args: Vec<String> = ["--root", "a", flag, "--", "m"]
                .iter()
                .map(|s| (*s).to_owned())
                .collect();
            let error = parse_send_args(&args).err().unwrap_or_default();
            assert!(error.contains("needs a value"), "{flag}: {error}");
        }
    }

    #[test]
    fn send_flags_end_at_the_message_name() {
        let flags = parse_send_args(&args(
            "--root alice@token --signer alice --actor usdc --dry-run=json -- transfer --to bob --amount 3",
        ))
        .unwrap();
        assert_eq!(flags.root, "alice@token");
        assert_eq!(flags.signers, ["alice"]);
        assert_eq!(flags.actors, ["usdc"]);
        assert_eq!(flags.dry_run, Some(DryRun::Json));
        assert_eq!(flags.message, "transfer");
        assert_eq!(flags.message_args, args("--to bob --amount 3"));
    }

    #[test]
    fn credits_repeat_and_stay_apart() {
        let flags = parse_send_args(&args(
            "--root seat@payroll --seal emp --seal keys:/tmp/b.keys --recover bob pay --employee emp",
        ))
        .unwrap();
        assert_eq!(flags.seals, ["emp", "keys:/tmp/b.keys"]);
        assert_eq!(flags.recovers, ["bob"]);
        assert_eq!(flags.message_args, args("--employee emp"));
    }

    #[test]
    fn native_names_the_balance_program() {
        let names = Names {
            wallet: None,
            programs: vec![],
        };
        assert_eq!(names.program("native").unwrap(), NATIVE_TOKEN_PROGRAM_ID);
        assert_eq!(names.program_name(NATIVE_TOKEN_PROGRAM_ID), "native");
        let id = id(4);
        assert_eq!(
            names
                .account_with_privacy(&format!("Private/{id}"))
                .unwrap(),
            AccountIdWithPrivacy::Private(id)
        );
        assert_eq!(
            names.account_with_privacy(&id.to_string()).unwrap(),
            AccountIdWithPrivacy::Public(id),
            "a bare id with no wallet to witness it privately is public"
        );
    }

    #[test]
    fn the_separator_is_optional() {
        let flags = parse_send_args(&args("--root a --no-auto-actors burn --amount 1")).unwrap();
        assert!(flags.no_auto_actors);
        assert_eq!(flags.message, "burn");
    }

    #[test]
    fn root_and_message_are_required() {
        assert!(parse_send_args(&args("transfer"))
            .unwrap_err()
            .contains("--root"));
        assert!(parse_send_args(&args("--root a"))
            .unwrap_err()
            .contains("message"));
        assert!(parse_send_args(&args("--root a --sign b x"))
            .unwrap_err()
            .contains("--sign"));
    }

    #[test]
    fn actor_splits_at_the_last_at() {
        assert_eq!(split_actor("alice@token"), ("alice", Some("token")));
        assert_eq!(split_actor("alice"), ("alice", None));
    }

    #[test]
    fn programs_resolve_by_config_name_or_id() {
        let names = Names {
            wallet: None,
            programs: vec![("token".into(), id(9))],
        };
        assert_eq!(names.program("token").unwrap(), id(9));
        assert_eq!(names.program(&id(3).to_string()).unwrap(), id(3));
        assert!(names.program("nft").is_err());
        assert!(names.account("alice").unwrap_err().contains("no wallet"));
    }

    /// Transfer from alice to bob, alice signing: root plus bob from the `to` field.
    #[test]
    fn fields_add_actors_on_the_roots_program() {
        let (alice, bob, token) = (id(1), id(2), id(9));
        let list = plan_access_list(
            Actor::new(alice, token),
            &[],
            &[("to".into(), bob)],
            &[alice],
            &[],
            true,
        );
        assert_eq!(
            list,
            [
                Planned {
                    account: alice,
                    program: token,
                    signs: true,
                    private: false,
                    authorizes: true,
                    pda: false,
                    reason: "root".into()
                },
                Planned {
                    account: bob,
                    program: token,
                    signs: false,
                    private: false,
                    authorizes: false,
                    pda: false,
                    reason: "field `to`".into()
                },
            ]
        );
    }

    #[test]
    fn an_explicit_actor_replaces_the_field_default() {
        let (alice, bob, token, amm) = (id(1), id(2), id(9), id(8));
        let list = plan_access_list(
            Actor::new(alice, amm),
            &[Actor::new(bob, token)],
            &[("to".into(), bob)],
            &[],
            &[],
            true,
        );
        assert_eq!(list.len(), 2);
        assert_eq!((list[1].account, list[1].program), (bob, token));
    }

    #[test]
    fn a_field_naming_the_root_adds_nothing() {
        let (definition, token) = (id(1), id(9));
        let list = plan_access_list(
            Actor::new(definition, token),
            &[],
            &[("mint_authority".into(), definition)],
            &[definition],
            &[],
            true,
        );
        assert_eq!(list.len(), 1);
    }

    #[test]
    fn no_auto_actors_keeps_only_root_explicit_and_signers() {
        let (alice, bob, carol, token) = (id(1), id(2), id(3), id(9));
        let list = plan_access_list(
            Actor::new(alice, token),
            &[],
            &[("to".into(), bob)],
            &[carol],
            &[],
            false,
        );
        let accounts: Vec<_> = list
            .iter()
            .map(|p| (p.account, p.reason.as_str(), p.signs))
            .collect();
        assert_eq!(
            accounts,
            [(alice, "root", false), (carol, "--signer", true)]
        );
    }

    #[test]
    fn a_signer_authorizes_every_declared_actor_of_its_account() {
        let (alice, token, amm) = (id(1), id(9), id(8));
        let list = plan_access_list(
            Actor::new(alice, amm),
            &[Actor::new(alice, token)],
            &[],
            &[alice],
            &[],
            true,
        );
        assert!(list.iter().all(|p| p.signs && p.authorized()));
        assert_eq!(list.len(), 2);
    }

    #[test]
    fn a_scoped_signer_authorizes_its_actor_alone() {
        let (alice, token, amm, nft) = (id(1), id(9), id(8), id(7));
        let list = plan_access_list(
            Actor::new(alice, amm),
            &[Actor::new(alice, token)],
            &[],
            &[],
            &[Actor::new(alice, token), Actor::new(alice, nft)],
            true,
        );
        let by_program = |program| list.iter().find(|p| p.program == program).unwrap();
        // alice signs, for the two actors named, not for the root.
        assert!(list.iter().all(|p| p.signs));
        assert!(!by_program(amm).authorized());
        assert!(by_program(token).authorized());
        // A scoped signer's actor not otherwise declared is added.
        assert!(by_program(nft).authorized());
        assert_eq!(by_program(nft).reason, "--signer");
        assert_eq!(list.len(), 3);
    }

    fn planned(account: AccountId, program: AccountId, reason: &str) -> Planned {
        Planned {
            account,
            program,
            signs: false,
            private: false,
            authorizes: false,
            pda: false,
            reason: reason.into(),
        }
    }

    fn no_wallet() -> Names<'static> {
        Names {
            wallet: None,
            programs: Vec::new(),
        }
    }

    #[test]
    fn a_reached_actor_of_a_new_account_comes_without_authority() {
        let (alice, bob, payroll, native) = (id(1), id(2), id(9), id(7));
        let list = [planned(alice, payroll, "root")];
        let reached = reached_actor(&list, bob, native, &no_wallet());
        assert_eq!((reached.account, reached.program), (bob, native));
        assert!(!reached.authorizes && !reached.signs && !reached.authorized());
        assert_eq!(reached.reason, "reached in simulation");
    }

    #[test]
    fn a_reached_actor_of_a_signer_joins_unauthorized() {
        let (alice, nft, amm) = (id(1), id(9), id(8));
        let root = Planned {
            signs: true,
            authorizes: true,
            ..planned(alice, amm, "root")
        };
        let reached = reached_actor(std::slice::from_ref(&root), alice, nft, &no_wallet());
        // Its account still signs (for the root), but the signature doesn't reach this actor.
        assert!(reached.signs && !reached.authorizes && !reached.authorized());
        assert_eq!(reached.program, nft);
        assert!(reached.authority().contains("not authorized"));
    }

    #[test]
    fn a_reached_actor_of_a_declared_private_account_joins_unauthorized() {
        let (seat, payroll, native) = (id(1), id(9), id(7));
        let root = Planned {
            private: true,
            authorizes: true,
            ..planned(seat, payroll, "root")
        };
        assert!(root.authorized());
        let reached = reached_actor(std::slice::from_ref(&root), seat, native, &no_wallet());
        assert!(reached.private && !reached.authorized());
        assert_eq!(reached.program, native);
    }

    #[test]
    fn a_reached_actor_of_an_unauthorized_account_comes_as_it_is_there() {
        let (alice, bob, token, native) = (id(1), id(2), id(9), id(7));
        let list = [
            planned(alice, token, "root"),
            Planned {
                private: true,
                ..planned(bob, token, "reached in simulation")
            },
        ];
        let reached = reached_actor(&list, bob, native, &no_wallet());
        assert!(reached.private && !reached.authorizes);
        assert_eq!(reached.program, native);
    }

    #[test]
    fn a_private_pda_is_never_authorized_by_its_keys() {
        let (seat, treasury, payroll, native) = (id(1), id(3), id(9), id(7));
        let pda = Planned {
            private: true,
            authorizes: true,
            pda: true,
            ..planned(treasury, payroll, "--actor")
        };
        assert!(
            !pda.authorized(),
            "only its program's seed grant authorizes it"
        );
        assert!(pda.authority().contains("seed grant"));
        // Another of its actors joins as a PDA, and unauthorized: a seed authorizes only the
        // actor it addresses.
        let list = [planned(seat, payroll, "root"), pda];
        let reached = reached_actor(&list, treasury, native, &no_wallet());
        assert!(reached.pda && !reached.authorized());
    }

    #[test]
    fn the_guardrail_names_each_actors_authority() {
        let (a, p) = (id(1), id(9));
        let private = |authorizes| Planned {
            private: true,
            authorizes,
            ..planned(a, p, "root")
        };
        assert!(private(true)
            .authority()
            .contains("authorized by this wallet's keys"));
        assert!(private(false).authority().contains("not authorized"));
        let signer = Planned {
            signs: true,
            authorizes: true,
            ..planned(a, p, "root")
        };
        assert_eq!(signer.authority(), ", signs");
        let unauthorized = Planned {
            authorizes: false,
            ..signer
        };
        assert!(unauthorized
            .authority()
            .contains("its account signs for other actors"));
        assert_eq!(planned(a, p, "root").authority(), "");
    }

    /// The access list after `count` actors reached in simulation, as the inference loop builds
    /// it, with alice signing the root.
    fn inferred(count: u8, names: &Names<'_>) -> Vec<Planned> {
        let (alice, payroll) = (id(1), id(9));
        let mut list = vec![Planned {
            signs: true,
            authorizes: true,
            ..planned(alice, payroll, "root")
        }];
        for byte in 0..count {
            let reached = reached_actor(&list, id(10 + byte), payroll, names);
            list.push(reached);
        }
        list
    }

    fn cap_flags() -> SendFlags {
        parse_send_args(&args(
            "--root alice@payroll --signer alice -- pay-all --period 1",
        ))
        .unwrap()
    }

    #[test]
    fn past_the_cap_send_lists_what_it_added_and_the_next_actor() {
        let names = no_wallet();
        let list = inferred(MAX_INFERRED as u8, &names);
        let next = Actor::new(id(30), id(9));
        let report = cap_report(&list, next, &cap_flags(), &names);

        assert!(report.contains(&format!("more than {MAX_INFERRED} undeclared actors")));
        for p in &list[1..] {
            assert!(report.contains(&format!("+ ({}, {})", p.account, p.program)));
        }
        assert!(report.contains(&format!("next: ({}, {})", id(30), id(9))));

        let command = report.lines().last().unwrap();
        assert_eq!(command.matches("--actor ").count(), MAX_INFERRED + 1);
        assert!(command.contains(&format!("--actor {}@{}", id(30), id(9))));
        // The root alone is authorized, so it alone is a signer.
        assert!(command.contains(&format!("--signer {}@{}", id(1), id(9))));
        assert_eq!(command.matches("--signer ").count(), 1);
        // Declared actors don't count towards the cap, so the command keeps inferring.
        assert!(!command.contains("--no-auto-actors"));
        assert!(command.ends_with("-- pay-all --period 1"));
    }

    #[test]
    fn past_the_cap_an_actor_of_the_signer_is_declared_unauthorized() {
        let names = no_wallet();
        let list = inferred(MAX_INFERRED as u8, &names);
        let (alice, payroll, native) = (id(1), id(9), id(7));
        let report = cap_report(&list, Actor::new(alice, native), &cap_flags(), &names);
        let command = report.lines().last().unwrap();
        assert!(command.contains(&format!("--actor {alice}@{native}")));
        // alice signs for her root actor only, not for the one the call reached.
        assert!(command.contains(&format!("--signer {alice}@{payroll}")));
        assert!(!command.contains(&format!("--signer {alice}@{native}")));
    }

    #[test]
    fn a_printed_command_repeats_the_global_options_and_quotes_what_needs_it() {
        let names = no_wallet();
        let mut flags = parse_send_args(&args(
            "--root alice@payroll --signer alice --gas-limit 900 -- set-meta --meta x",
        ))
        .unwrap();
        flags.message_args = vec!["--meta".into(), r#"{"uri":"ipfs://a b"}"#.into()];
        flags.globals = args("--program payroll --fee-payer savings --binary");
        flags.globals.push("my guests/payroll.bin".into());
        let list = inferred(1, &names);

        let command = explicit_command(&list, &flags, &names, false);
        assert!(command.starts_with(
            "spel --program payroll --fee-payer savings --binary 'my guests/payroll.bin' send --root "
        ));
        assert!(command.contains(&format!(
            " --signer {}@{} --gas-limit 900 --no-auto-actors -- set-meta ",
            id(1),
            id(9)
        )));
        assert!(command.ends_with(r#" --meta '{"uri":"ipfs://a b"}'"#));
    }

    #[test]
    fn a_shell_word_is_quoted_only_when_it_has_to_be() {
        assert_eq!(shell_word("Private/9Wj@payroll"), "Private/9Wj@payroll");
        assert_eq!(shell_word("keys:/tmp/b.keys,abc"), "keys:/tmp/b.keys,abc");
        assert_eq!(shell_word(""), "''");
        assert_eq!(shell_word("a b"), "'a b'");
        assert_eq!(shell_word("it's"), r"'it'\''s'");
        assert_eq!(shell_word("$HOME"), "'$HOME'");
    }

    fn prepared_with(keyed: BTreeMap<AccountId, String>) -> Prepared {
        Prepared {
            message_name: "Pay".into(),
            tag: 0,
            bytes: Vec::new(),
            list: inferred(0, &no_wallet()),
            signers: vec![id(1)],
            co_signers: Vec::new(),
            fee_payer: None,
            payer_declares: false,
            private: true,
            bound_recovers: Vec::new(),
            keyed,
        }
    }

    #[test]
    fn a_missing_seal_for_a_keys_field_names_that_file() {
        let bob = id(5);
        let prepared = prepared_with(BTreeMap::from([(bob, "keys:bob.keys".to_owned())]));
        let flags = parse_send_args(&args(
            "--root alice@payroll --signer alice -- pay --employee keys:bob.keys",
        ))
        .unwrap();
        let hint = seal_hint(bob, &prepared, &flags, &no_wallet());
        assert!(hint.contains(&format!("async message from private execution to {bob}")));
        assert!(hint.contains(&format!(
            " --signer {}@{} --seal keys:bob.keys -- pay --employee keys:bob.keys",
            id(1),
            id(9)
        )));
        assert!(!hint.contains("--no-auto-actors"));
    }

    #[test]
    fn a_missing_seal_for_an_unknown_account_offers_keys_or_a_public_actor() {
        let carol = id(6);
        let prepared = prepared_with(BTreeMap::new());
        let flags = parse_send_args(&args("--root alice@payroll --signer alice -- pay")).unwrap();
        let hint = seal_hint(carol, &prepared, &flags, &no_wallet());
        assert!(hint.contains("--seal 'keys:<FILE>' -- pay"));
        assert!(hint.contains(&format!("--actor {carol}@<PROGRAM>")));
    }

    #[test]
    fn the_unsealed_destination_is_read_from_the_wallets_refusal() {
        let bob = id(5);
        let error = format!(
            "Failed to build transaction: Invalid input: No recipient material seals an async \
             message to {bob}"
        );
        assert_eq!(crate::private::unsealed_destination(&error), Some(bob));
        assert_eq!(
            crate::private::unsealed_destination("Program violated execution rules"),
            None
        );
    }

    mod prepare_ {
        use super::*;

        const IDL: &str = r#"{"version":"2","name":"payroll","messages":[
            {"name":"Transfer","tag":0,"fields":[{"name":"to","type":"account_id"},{"name":"amount","type":"u128"}]},
            {"name":"PayAll","tag":1,"fields":[{"name":"employees","type":{"vec":"account_id"}}]}],
            "types":[]}"#;

        fn hex(byte: u8) -> String {
            hex_encode(&[byte; 32])
        }

        /// `spel send <args>` prepared against the payroll IDL, with no wallet (raw ids only).
        fn prepared(args_: &str, fee_payer: Option<&str>) -> Result<Prepared, String> {
            prepared_bound(args_, fee_payer, &[])
        }

        /// The same, with `bound` the --recover values whose recovery binding is on chain.
        fn prepared_bound(
            args_: &str,
            fee_payer: Option<&str>,
            bound: &[String],
        ) -> Result<Prepared, String> {
            let idl = SpelIdl::from_json(IDL)?;
            let flags = parse_send_args(&args(args_))?;
            prepare(&flags, &idl, None, fee_payer, &no_wallet(), bound)
        }

        /// A keys file (`wallet account show-keys` output) and the id its keys derive.
        fn keys_file(dir: &tempfile::TempDir) -> (String, AccountId) {
            let path = dir.path().join("bob.keys");
            std::fs::write(
                &path,
                format!("{}\n{}\n", "11".repeat(32), "00".repeat(1184)),
            )
            .unwrap();
            let path = path.to_string_lossy().into_owned();
            let (npk, vpk) = wallet::cli::read_keys_file(&path).unwrap();
            (path, AccountId::from((&npk, &vpk)))
        }

        #[test]
        fn a_keys_field_is_the_id_its_keys_derive_and_never_a_public_actor() {
            let dir = tempfile::tempdir().unwrap();
            let (keys, bob) = keys_file(&dir);
            let p = prepared(
                &format!(
                    "--root {}@{} --signer {} -- transfer --to keys:{keys} --amount 1",
                    hex(1),
                    hex(9),
                    hex(1)
                ),
                None,
            )
            .unwrap();
            assert_eq!(&p.bytes[1..33], bob.value());
            assert_eq!(p.keyed.get(&bob), Some(&format!("keys:{keys}")));
            // A public call declares account fields as actors, but not a foreign private one.
            assert!(!p.private);
            assert!(p.list.iter().all(|planned| planned.account != bob));
        }

        #[test]
        fn a_list_field_takes_keys_and_ids() {
            let dir = tempfile::tempdir().unwrap();
            let (keys, bob) = keys_file(&dir);
            let carol = id(3);
            let p = prepared(
                &format!(
                    "--root {}@{} -- pay-all --employees keys:{keys},{}",
                    hex(1),
                    hex(9),
                    hex(3)
                ),
                None,
            )
            .unwrap();
            // Tag, u32 length 2, then both ids.
            assert_eq!(&p.bytes[..5], &[1, 2, 0, 0, 0]);
            assert_eq!(&p.bytes[5..37], bob.value());
            assert_eq!(&p.bytes[37..69], carol.value());
        }

        #[test]
        fn a_public_recipient_is_refused_for_seal_and_recover() {
            for flag in ["--seal", "--recover"] {
                let error = prepared(
                    &format!(
                        "--root {}@{} {flag} Public/{} -- transfer --to {} --amount 1",
                        hex(1),
                        hex(9),
                        hex(2),
                        hex(2)
                    ),
                    None,
                )
                .err()
                .expect("refused");
                assert!(error.contains("is a public account"), "{flag}: {error}");
                assert!(error.contains(&format!("--actor Public/{}@<PROGRAM>", hex(2))));
            }
        }

        #[test]
        fn the_fee_payer_matches_the_calls_privacy() {
            let public_call = format!(
                "--root {}@{} -- transfer --to {} --amount 1",
                hex(1),
                hex(9),
                hex(2)
            );
            let error = prepared(&public_call, Some(&format!("Private/{}", hex(4))))
                .err()
                .expect("refused");
            assert!(error.contains("a public call's fee is paid by a public account"));
            assert!(prepared(&public_call, Some(&hex(4))).is_ok());

            let private_call = format!(
                "--root Private/{}@{} -- transfer --to {} --amount 1",
                hex(1),
                hex(9),
                hex(2)
            );
            let p = prepared(&private_call, Some(&format!("Private/{}", hex(4)))).unwrap();
            assert_eq!(p.fee_payer, Some(id(4)));
            assert!(!p.payer_declares);
        }

        #[test]
        fn a_co_signer_authorizes_its_actors_and_signs_in_an_exported_file() {
            let call = |extra: &str| {
                format!(
                    "--root {}@{} --co-signer {}{extra} -- transfer --to {} --amount 1",
                    hex(1),
                    hex(9),
                    hex(1),
                    hex(2)
                )
            };
            let error = prepared(&call(""), None).err().expect("refused");
            assert!(error.contains("pass --export"), "{error}");

            let p = prepared(&call(" --export tx.json"), Some(&hex(4))).unwrap();
            assert_eq!(p.signers, [id(1)]);
            assert_eq!(p.co_signers, [id(1)]);
            assert!(p.list[0].signs && p.list[0].authorized());

            let error = prepared(
                &call(&format!(" --export tx.json --signer {}", hex(1))),
                None,
            )
            .err()
            .expect("refused");
            assert!(error.contains("is a --signer too"), "{error}");
        }

        #[test]
        fn a_public_fee_payer_of_a_private_call_signs_for_one_of_its_actors() {
            let call = |signer: &str| {
                format!(
                    "--root Private/{}@{}{signer} -- transfer --to {} --amount 1",
                    hex(1),
                    hex(9),
                    hex(2)
                )
            };
            // Without an authorized actor, the wallet has no signature to declare the fee under.
            let error = prepared(&call(""), Some(&hex(4))).err().expect("refused");
            assert!(error.contains("authorizes one of its actors"), "{error}");
            assert!(error.contains(&format!("--signer {}@<PROGRAM>", hex(4))));

            let p = prepared(
                &call(&format!(" --signer {}@{}", hex(4), hex(9))),
                Some(&hex(4)),
            )
            .unwrap();
            assert!(p.private && p.payer_declares);
            assert_eq!(p.fee_payer, Some(id(4)));
            let payer = p.list.iter().find(|a| a.account == id(4)).unwrap();
            assert!(payer.signs && payer.authorized() && !payer.private);
        }

        #[test]
        fn signer_at_program_scopes_the_signature() {
            // alice signs for her `to` actor on the token only, not for the root on the amm.
            let call = format!(
                "--root {}@{} --signer {}@{} -- transfer --to {} --amount 1",
                hex(1),
                hex(8),
                hex(1),
                hex(9),
                hex(1)
            );
            let p = prepared(&call, None).unwrap();
            assert_eq!(p.signers, [id(1)]);
            let root = &p.list[0];
            assert!(root.signs && !root.authorized());
            let scoped = p.list.iter().find(|a| a.program == id(9)).unwrap();
            assert!(scoped.authorized());
        }

        #[test]
        fn a_fee_payer_with_an_unsigned_actor_signs_for_the_fee_alone() {
            // bob (2) is the `--to` field's actor; bob pays, and his signature covers the fee,
            // not that actor.
            let call = format!(
                "--root {}@{} --signer {} -- transfer --to {} --amount 1",
                hex(1),
                hex(9),
                hex(1),
                hex(2)
            );
            let p = prepared(&call, Some(&hex(2))).unwrap();
            let to = p.list.iter().find(|a| a.account == id(2)).unwrap();
            assert!(!to.authorized() && !to.signs);
            // As a signer, or with no actor in the call, it pays too.
            let signed = format!(
                "--root {}@{} --signer {} --signer {} -- transfer --to {} --amount 1",
                hex(1),
                hex(9),
                hex(1),
                hex(2),
                hex(2)
            );
            assert!(prepared(&signed, Some(&hex(2))).is_ok());
            assert!(prepared(&call, Some(&hex(4))).is_ok());
            assert!(prepared(&call, Some(&hex(1))).is_ok());
        }

        /// alice (public) pays bob, known by his keys, with a recovery binding.
        fn recover_call(keys: &str, extra: &str) -> String {
            format!(
                "--root {}@{} --signer {} --recover keys:{keys} {extra} -- transfer --to \
                 keys:{keys} --amount 30",
                hex(1),
                hex(9),
                hex(1)
            )
        }

        #[test]
        fn a_recovery_to_an_unbound_address_is_private() {
            let dir = tempfile::tempdir().unwrap();
            let (keys, _) = keys_file(&dir);
            let p = prepared(
                &recover_call(&keys, ""),
                Some(&format!("Private/{}", hex(4))),
            )
            .unwrap();
            assert!(p.private);
            assert!(p.bound_recovers.is_empty());
            assert_eq!(p.fee_payer, Some(id(4)));
        }

        #[test]
        fn a_recovery_to_a_bound_address_alone_is_public() {
            let dir = tempfile::tempdir().unwrap();
            let (keys, _) = keys_file(&dir);
            let call = recover_call(&keys, "");
            let bound = [format!("keys:{keys}")];
            let p = prepared_bound(&call, Some(&hex(4)), &bound).unwrap();
            assert!(!p.private);
            assert_eq!(p.bound_recovers, bound);
            assert_eq!(p.fee_payer, Some(id(4)));

            let flags = parse_send_args(&args(&call)).unwrap();
            let summary = guardrail(&p, &flags, &no_wallet());
            assert!(!summary.contains("privacy-preserving"), "{summary}");
            assert!(
                summary.contains(
                    "binding is already on chain, so it is published by a public \
                     transaction"
                ),
                "{summary}"
            );
            assert_eq!(dry_run_json(&p, &flags)["private"], false);
            assert_eq!(dry_run_json(&p, &flags)["recover_bound"][0], bound[0]);

            let error = prepared_bound(&call, Some(&format!("Private/{}", hex(4))), &bound)
                .err()
                .expect("refused");
            assert!(
                error.contains("recovery binding is already on chain"),
                "{error}"
            );
        }

        #[test]
        fn a_bound_recovery_beside_a_seal_stays_private() {
            let dir = tempfile::tempdir().unwrap();
            let (keys, _) = keys_file(&dir);
            let call = recover_call(&keys, &format!("--seal keys:{keys}"));
            let bound = [format!("keys:{keys}")];
            let p = prepared_bound(&call, None, &bound).unwrap();
            assert!(p.private);
            let flags = parse_send_args(&args(&call)).unwrap();
            let summary = guardrail(&p, &flags, &no_wallet());
            assert!(summary.contains("the wallet reuses it"), "{summary}");
        }

        #[test]
        fn a_private_signer_authorizes_with_its_key() {
            let p = prepared(
                &format!(
                    "--root Private/{}@{} --signer Private/{} -- transfer --to {} --amount 1",
                    hex(1),
                    hex(9),
                    hex(1),
                    hex(2)
                ),
                None,
            )
            .unwrap();
            let root = &p.list[0];
            assert!(p.private && root.private);
            assert!(!root.signs, "a private signer doesn't sign");
            assert!(root.authorizes && root.authorized());
            assert_eq!(p.signers, [id(1)]);
            // A private call doesn't add field actors: the simulation finds them.
            assert_eq!(p.list.len(), 1);
        }

        #[test]
        fn a_private_root_or_actor_alone_has_no_authority() {
            let p = prepared(
                &format!(
                    "--root Private/{}@{} --actor Private/{}@{} -- transfer --to {} --amount 1",
                    hex(1),
                    hex(9),
                    hex(5),
                    hex(7),
                    hex(2)
                ),
                None,
            )
            .unwrap();
            assert_eq!(p.list.len(), 2);
            assert!(p
                .list
                .iter()
                .all(|planned| planned.private && !planned.authorized()));
            assert!(p.signers.is_empty());
        }
    }
}
