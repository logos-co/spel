//! `spel tx HASH`: look up a transaction and say what it did.
//!
//! The sequencer returns an included transaction and its block (`getTransaction`); the block's
//! receipt for it says whether it reverted (charged its fee, nothing else applied) and what fee it
//! was charged. A public transaction shows its
//! whole message: the root call, decoded through the root program's IDL, the actors, signers and
//! fee. A privacy-preserving one shows what its proof makes public: the public root call, if it
//! starts with one, the public actors and signers, and how many private actions, sealed messages,
//! recovery bindings and boundary crossings it carries. Their contents are encrypted.

use std::process;

use common::block::TransactionReceipt;
use common::transaction::LeeTransaction;
use common::HashType;
use lee::AccountId;
use lee_core::execution_state::{Authority, BoundaryStep};
use lee_core::RootCall;
use serde_json::{json, Value};
use spel_framework_core::decode::decode_message;
use spel_framework_core::idl::SpelIdl;

use crate::deploy::StdoutToStderr;
use crate::hex::hex_encode;
use crate::send::{open_wallet, Names, EXIT_NO_CHANGE};

pub const USAGE: &str = "Usage: spel tx <HASH> [--wait] [--format text|json]";

pub const HELP: &str = "\
Look up a transaction by its hash (what `spel send` prints) and show what
it did: its block, whether it applied or reverted, the fee it was
charged, and its message. A
public transaction's root call is decoded through the IDL of the
spel.toml program it calls (or --idl); a private one shows what its proof
makes public.

--wait waits for the transaction to be included instead of failing when
it isn't yet. Exit codes: 0 applied, 2 reverted (fee charged, nothing
else applied), 1 not found or an error.";

/// The IDLs a root call can be decoded with: spel.toml programs' and an explicit `--idl`.
pub struct Idls {
    pub by_program: Vec<(AccountId, SpelIdl)>,
    pub explicit: Option<SpelIdl>,
}

impl Idls {
    /// The IDL for a call to `program`: its spel.toml entry's, else `--idl`, unless that one
    /// names another spel.toml program (layouts can line up, so it would decode nonsense).
    fn for_program<'a>(&'a self, program: AccountId, names: &Names<'_>) -> Option<&'a SpelIdl> {
        if let Some((_, idl)) = self.by_program.iter().find(|(p, _)| *p == program) {
            return Some(idl);
        }
        self.explicit.as_ref().filter(|idl| {
            names
                .programs
                .iter()
                .all(|(_, address)| *address != program)
                || idl.name == names.program_name(program)
        })
    }
}

/// An account as JSON: its id, and its wallet label when it has one.
fn account_json(id: AccountId, names: &Names<'_>) -> Value {
    account_with(id, names, json!({}))
}

/// [`account_json`] with `extra`'s fields added.
fn account_with(id: AccountId, names: &Names<'_>, extra: Value) -> Value {
    let shown = names.account_name(id);
    let label = shown.strip_suffix(&format!(" ({id})")).map(str::to_owned);
    with(json!({ "account": id.to_string(), "label": label }), extra)
}

/// `value` with `extra`'s fields added (both objects).
fn with(mut value: Value, extra: Value) -> Value {
    if let (Some(value), Value::Object(extra)) = (value.as_object_mut(), extra) {
        value.extend(extra);
    }
    value
}

/// A root call: its actor, and its message decoded when an IDL describes the program.
fn root_json(root: &RootCall, idls: &Idls, names: &Names<'_>) -> Value {
    let program = root.to.program_account_id;
    let message = match idls.for_program(program, names) {
        Some(idl) => match decode_message(&root.message, idl) {
            Ok((name, fields)) => json!({ "name": name, "fields": fields, "idl": idl.name }),
            Err(e) => json!({ "error": format!("not a {} message: {e}", idl.name) }),
        },
        None => Value::Null,
    };
    account_with(
        root.to.account_id,
        names,
        json!({
            "program": program.to_string(),
            "program_name": names.program_name(program),
            "message_hex": hex_encode(&root.message),
            "message": message,
        }),
    )
}

/// What a transaction is, from its contents: everything `spel tx` shows but where it landed.
#[must_use]
pub fn describe(tx: &LeeTransaction, idls: &Idls, names: &Names<'_>) -> Value {
    // A signature authorizes only the actors the context marks `Signer`.
    let actors_json = |actors: &std::collections::BTreeMap<lee_core::account::Actor, Authority>| {
        actors
            .iter()
            .map(|(actor, authority)| {
                account_with(
                    actor.account_id,
                    names,
                    json!({
                        "program": actor.program_account_id.to_string(),
                        "program_name": names.program_name(actor.program_account_id),
                        "authorized": *authority == Authority::Signer,
                    }),
                )
            })
            .collect::<Vec<_>>()
    };
    let signers_json =
        |nonces: &std::collections::BTreeMap<AccountId, lee_core::account::Nonce>| {
            nonces
                .iter()
                .map(|(account, nonce)| {
                    account_with(*account, names, json!({ "nonce": nonce.0.to_string() }))
                })
                .collect::<Vec<_>>()
        };
    match tx {
        LeeTransaction::Public(tx) => {
            let message = &tx.message;
            let fee = message.fee.as_ref().map(|fee| {
                account_with(
                    fee.payer,
                    names,
                    json!({
                        "max_fee": fee.max_fee.to_string(),
                        "gas_limit": fee.gas_limit.to_string(),
                        "tip": fee.tip.to_string(),
                    }),
                )
            });
            json!({
                "kind": "public",
                "root": root_json(&message.execution.root, idls, names),
                "actors": actors_json(&message.public_context.actors),
                "signers": signers_json(&message.nonces),
                "fee": fee,
                "private": Value::Null,
            })
        },
        LeeTransaction::PrivacyPreserving(tx) => {
            let message = &tx.message;
            let execution = &message.execution;
            let crossings = execution
                .boundary
                .iter()
                .filter(|step| {
                    matches!(
                        step,
                        BoundaryStep::PrivateToPublic(_) | BoundaryStep::PublicToPrivate(_)
                    )
                })
                .count();
            // Paid inside the proof, or by a public payer's declaration.
            let fee = match (&execution.proven_fee, &message.fee) {
                (Some(fee), _) => Some(json!({
                    "refund_to": fee.refund_to.map(|id| account_json(id, names)),
                    "tip": fee.tip.to_string(),
                })),
                (None, Some(fee)) => Some(account_with(
                    fee.payer,
                    names,
                    json!({
                        "max_fee": fee.max_fee.to_string(),
                        "gas_limit": fee.gas_limit.to_string(),
                        "tip": fee.tip.to_string(),
                    }),
                )),
                (None, None) => None,
            };
            json!({
                "kind": "private",
                "root": execution.public_root.as_ref().map(|root| root_json(root, idls, names)),
                "actors": actors_json(&message.public_context.actors),
                "signers": signers_json(&message.nonces),
                "fee": fee,
                "private": {
                    "actions": execution.private_actions.len(),
                    "sealed_messages": execution.async_messages.len(),
                    "recovery_bindings": execution.recovery_bindings.len(),
                    "boundary_crossings": crossings,
                },
            })
        },
    }
}

fn shown(value: &Value) -> String {
    let id = value["account"].as_str().unwrap_or("?");
    match value["label"].as_str() {
        Some(label) => format!("{label} ({id})"),
        None => id.to_owned(),
    }
}

/// The text form of [`describe`]'s value, with where the transaction landed.
#[must_use]
pub fn to_text(view: &Value) -> String {
    let mut lines = vec![
        format!("tx        {}", view["hash"].as_str().unwrap_or("?")),
        format!(
            "status    {} in block {} (Bedrock: {})",
            view["status"].as_str().unwrap_or("?"),
            view["block"],
            view["bedrock"].as_str().unwrap_or("?")
        ),
        format!(
            "kind      {}",
            if view["kind"] == "private" {
                "privacy-preserving"
            } else {
                "public"
            }
        ),
    ];
    match &view["root"] {
        Value::Null => lines.push("call      private (the proof doesn't reveal it)".to_owned()),
        root => {
            lines.push(format!(
                "call      ({}, {})",
                shown(root),
                root["program_name"].as_str().unwrap_or("?")
            ));
            let message = &root["message"];
            let hex = root["message_hex"].as_str().unwrap_or("");
            lines.push(
                match (message["name"].as_str(), message["error"].as_str()) {
                    (Some(name), _) => format!(
                        "message   {name} {} (the {} IDL)",
                        message["fields"],
                        message["idl"].as_str().unwrap_or("?")
                    ),
                    (None, Some(error)) => format!("message   {hex} ({error})"),
                    (None, None) => {
                        format!("message   {hex} (pass the program's IDL to decode it)")
                    },
                },
            );
        },
    }
    let actors = view["actors"].as_array().cloned().unwrap_or_default();
    if !actors.is_empty() {
        lines.push("actors".to_owned());
        for actor in &actors {
            lines.push(format!(
                "          ({}, {}){}",
                shown(actor),
                actor["program_name"].as_str().unwrap_or("?"),
                if actor["authorized"] == true {
                    ", authorized"
                } else {
                    ""
                }
            ));
        }
    }
    let signers = view["signers"].as_array().cloned().unwrap_or_default();
    if !signers.is_empty() {
        lines.push("signers".to_owned());
        for signer in &signers {
            lines.push(format!(
                "          {} (nonce {})",
                shown(signer),
                signer["nonce"].as_str().unwrap_or("?")
            ));
        }
    }
    let fee = &view["fee"];
    if fee.get("max_fee").is_some() {
        lines.push(format!(
            "fee       paid by {}, at most {} (gas limit {}, tip {})",
            shown(fee),
            fee["max_fee"].as_str().unwrap_or("?"),
            fee["gas_limit"].as_str().unwrap_or("?"),
            fee["tip"].as_str().unwrap_or("?")
        ));
    } else if fee.is_object() {
        match &fee["refund_to"] {
            Value::Null => lines.push("fee       paid privately".to_owned()),
            refund => lines.push(format!(
                "fee       paid privately, refund to {}",
                shown(refund)
            )),
        }
    } else {
        lines.push("fee       none (fee-exempt)".to_owned());
    }
    if let Some(charged) = view.pointer("/charged/text").and_then(Value::as_str) {
        lines.push(format!("charged   {charged}"));
    }
    let private = &view["private"];
    if private.is_object() {
        lines.push(format!(
            "private   {} action(s), {} sealed message(s), {} recovery binding(s), {} boundary crossing(s)",
            private["actions"], private["sealed_messages"], private["recovery_bindings"], private["boundary_crossings"]
        ));
    }
    lines.join("\n")
}

/// [`describe`]'s value with where the transaction landed, and its receipt there: whether it
/// applied and what it was charged (`charged`; the total is the base fee and the tip).
#[must_use]
pub fn landed(
    view: Value,
    hash: &str,
    block: u64,
    receipt: Option<&TransactionReceipt>,
    bedrock: &str,
) -> Value {
    let reverted = receipt.is_some_and(|receipt| !receipt.success);
    let charged = receipt.map(|receipt| {
        let fee = &receipt.fee;
        json!({
            "total": fee.fee_base.saturating_add(fee.tip).to_string(),
            "fee_base": fee.fee_base.to_string(),
            "tip": fee.tip.to_string(),
            "gas_exec": fee.gas_exec.to_string(),
            "gas_stor": fee.gas_stor.to_string(),
            "refund": fee.refund.to_string(),
            "text": crate::private::charged(fee),
        })
    });
    with(
        view,
        json!({
            "hash": hash,
            "block": block,
            "status": if reverted { "reverted" } else { "applied" },
            "bedrock": bedrock,
            "charged": charged,
        }),
    )
}

fn fail(message: impl std::fmt::Display) -> ! {
    eprintln!("❌ {message}");
    process::exit(1);
}

/// Parse a transaction hash: 64 hex characters, optionally `0x`.
///
/// # Errors
/// If it isn't 32 bytes of hex.
pub fn parse_hash(raw: &str) -> Result<HashType, String> {
    let hex = raw.strip_prefix("0x").unwrap_or(raw);
    hex.parse::<HashType>()
        .map_err(|e| format!("'{raw}' is not a transaction hash (64 hex characters): {e}"))
}

/// `spel tx HASH`.
pub async fn tx_command(
    hash: HashType,
    wait: bool,
    json: bool,
    idls: &Idls,
    programs: Vec<(String, AccountId)>,
) {
    let wallet = open_wallet(None).unwrap_or_else(|e| {
        fail(format!(
            "Failed to open the wallet: {e}\n   Set LEE_WALLET_HOME_DIR"
        ))
    });
    let found = if wait {
        let _quiet = StdoutToStderr::new();
        Some(
            wallet
                .poll_transaction(hash)
                .await
                .unwrap_or_else(|e| fail(format!("{hash} was not included: {e:#}"))),
        )
    } else {
        wallet
            .get_transaction(hash)
            .await
            .unwrap_or_else(|e| fail(format!("looking up {hash}: {e:#}")))
    };
    let Some((tx, block_id)) = found else {
        fail(format!(
            "{hash} isn't in any block: not included yet (--wait waits for it), or unknown to \
             this sequencer"
        ));
    };
    let block = wallet
        .get_block(block_id)
        .await
        .unwrap_or_else(|e| fail(format!("reading block {block_id}: {e:#}")))
        .unwrap_or_else(|| fail(format!("block {block_id} not found")));
    let receipt = crate::private::receipt_in(&block.body, hash);
    let reverted = receipt.is_some_and(|receipt| !receipt.success);

    let names = Names {
        wallet: Some(&wallet),
        programs,
    };
    let view = landed(
        describe(&tx, idls, &names),
        &hash.to_string(),
        block_id,
        receipt.as_ref(),
        &format!("{:?}", block.bedrock_status),
    );
    if json {
        println!("{view:#}");
    } else {
        println!("{}", to_text(&view));
    }
    if reverted {
        process::exit(EXIT_NO_CHANGE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lee::public_transaction::{Message, PublicExecution, WitnessSet};
    use lee::{FeeDeclaration, PublicTransaction};
    use lee_core::account::{Actor, Nonce};
    use lee_core::execution_state::PublicExecutionContext;

    const ALICE: AccountId = AccountId::new([1; 32]);
    const BOB: AccountId = AccountId::new([2; 32]);
    const COUNTER: AccountId = AccountId::new([9; 32]);

    fn counter_idl(name: &str) -> SpelIdl {
        SpelIdl::from_json(
            &json!({
                "version": "2",
                "name": name,
                "messages": [{"name": "Increment", "tag": 0, "fields": [{"name": "by", "type": "u64"}]}],
                "types": []
            })
            .to_string(),
        )
        .unwrap()
    }

    /// `alice` increments by 2 on the counter, signed by alice, bob paying.
    fn increment() -> LeeTransaction {
        let mut message_bytes = vec![0];
        message_bytes.extend(2u64.to_le_bytes());
        let message = Message {
            public_context: PublicExecutionContext::new(
                [(Actor::new(ALICE, COUNTER), Authority::Signer)],
                [ALICE],
            ),
            execution: PublicExecution {
                root: RootCall {
                    to: Actor::new(ALICE, COUNTER),
                    message: message_bytes,
                },
            },
            nonces: [(ALICE, Nonce(3))].into(),
            fee: Some(FeeDeclaration {
                payer: BOB,
                gas_limit: 100,
                tip: 1,
                max_fee: 500,
            }),
            admission_evidence: Vec::new(),
        };
        LeeTransaction::Public(PublicTransaction::new(
            message,
            WitnessSet::from_raw_parts(Vec::new()),
        ))
    }

    fn names() -> Names<'static> {
        Names {
            wallet: None,
            programs: vec![("counter".to_owned(), COUNTER)],
        }
    }

    #[test]
    fn a_public_call_is_decoded_through_its_programs_idl() {
        let idls = Idls {
            by_program: vec![(COUNTER, counter_idl("counter"))],
            explicit: None,
        };
        let view = describe(&increment(), &idls, &names());
        assert_eq!(view["kind"], "public");
        assert_eq!(view["root"]["account"], ALICE.to_string());
        assert_eq!(view["root"]["program_name"], "counter");
        assert_eq!(view["root"]["message"]["name"], "Increment");
        assert_eq!(view["root"]["message"]["fields"]["by"], "2");
        assert_eq!(view["actors"][0]["authorized"], true);
        assert_eq!(view["signers"][0]["nonce"], "3");
        assert_eq!(view["fee"]["account"], BOB.to_string());
        assert_eq!(view["fee"]["max_fee"], "500");
        assert!(view["private"].is_null());
    }

    #[test]
    fn without_an_idl_the_message_is_hex() {
        let idls = Idls {
            by_program: Vec::new(),
            explicit: None,
        };
        let view = describe(&increment(), &idls, &names());
        assert!(view["root"]["message"].is_null());
        assert_eq!(view["root"]["message_hex"], "000200000000000000");
    }

    #[test]
    fn an_explicit_idl_of_another_spel_toml_program_isnt_used() {
        // The counter is named in spel.toml; a token IDL would decode its bytes into nonsense.
        let idls = Idls {
            by_program: Vec::new(),
            explicit: Some(counter_idl("token")),
        };
        assert!(describe(&increment(), &idls, &names())["root"]["message"].is_null());
        // One of the right name is.
        let idls = Idls {
            by_program: Vec::new(),
            explicit: Some(counter_idl("counter")),
        };
        assert_eq!(
            describe(&increment(), &idls, &names())["root"]["message"]["name"],
            "Increment"
        );
    }

    #[test]
    fn the_text_says_where_it_landed_and_what_it_did() {
        let idls = Idls {
            by_program: vec![(COUNTER, counter_idl("counter"))],
            explicit: None,
        };
        let receipt = TransactionReceipt {
            success: false,
            fee: common::block::FeeReceipt {
                gas_exec: 90,
                gas_stor: 5,
                fee_base: 400,
                tip: 1,
                refund: 99,
            },
        };
        let view = landed(
            describe(&increment(), &idls, &names()),
            &"ab".repeat(32),
            42,
            Some(&receipt),
            "Pending",
        );
        assert_eq!(view["charged"]["total"], "401");
        assert_eq!(view["charged"]["refund"], "99");
        let text = to_text(&view);
        assert!(text.contains("reverted in block 42"), "{text}");
        assert!(text.contains("kind      public"), "{text}");
        assert!(
            text.contains("Increment {\"by\":\"2\"} (the counter IDL)"),
            "{text}"
        );
        assert!(text.contains(", authorized"), "{text}");
        assert!(
            text.contains("at most 500 (gas limit 100, tip 1)"),
            "{text}"
        );
        assert!(
            text.contains(
                "charged   401 (base 400 + tip 1; gas 90 execution + 5 storage), 99 refunded"
            ),
            "{text}"
        );

        // Without a receipt (a block's trailing transactions), it applied and nothing is shown.
        let view = landed(
            describe(&increment(), &idls, &names()),
            "",
            42,
            None,
            "Pending",
        );
        assert_eq!(view["status"], "applied");
        assert!(!to_text(&view).contains("charged"));
    }

    #[test]
    fn a_hash_is_64_hex_characters() {
        let hash = "ab".repeat(32);
        assert_eq!(parse_hash(&hash).unwrap().to_string(), hash);
        assert_eq!(parse_hash(&format!("0x{hash}")).unwrap().to_string(), hash);
        assert!(parse_hash("abc").is_err());
    }
}
