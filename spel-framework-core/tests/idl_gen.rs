//! IDL generation from core crates: golden IDLs for copies of lez-programs' `token_core` and
//! `nft_core`, small crates for each type shape and failure, and decoding through the result.
//!
//! Regenerate the goldens after an intended change with `UPDATE_GOLDEN=1 cargo test`.

// Test helpers outside #[test] functions: clippy.toml's allow-*-in-tests covers only the tests.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic_in_result_fn
)]

use std::path::{Path, PathBuf};

use serde_json::json;
use spel_framework_core::decode::{decode_message, decode_named, decode_state};
use spel_framework_core::idl::{event_selector, IdlType, SpelIdl};
use spel_framework_core::idl_gen::{generate_idl, GenOptions, IdlGenError};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn options(
    crate_dir: &Path,
    message: &str,
    state: Option<&str>,
    events: Option<&str>,
) -> GenOptions {
    GenOptions {
        crate_dir: crate_dir.to_owned(),
        message: Some(message.to_owned()),
        states: state.map(str::to_owned).into_iter().collect(),
        events: events.map(str::to_owned),
        namespace: None,
    }
}

fn generate(options: &GenOptions) -> Result<SpelIdl, IdlGenError> {
    generate_idl(options, |w| panic!("unexpected warning: {w}"))
}

fn check_golden(name: &str, state: &str) -> SpelIdl {
    let idl = generate(&options(
        &fixtures().join(format!("{name}_core")),
        "Message",
        Some(state),
        Some("event"),
    ))
    .expect("generates");
    let golden = fixtures().join("golden").join(format!("{name}.json"));
    let actual = idl.to_json_pretty().unwrap() + "\n";
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::write(&golden, &actual).unwrap();
    }
    let expected = std::fs::read_to_string(&golden).expect("golden exists");
    assert_eq!(
        actual.trim_end(),
        expected.trim_end(),
        "{name} IDL changed; rerun with UPDATE_GOLDEN=1 if intended"
    );
    idl
}

#[test]
fn token_core_matches_its_golden_idl() {
    let idl = check_golden("token", "TokenState");
    assert_eq!(idl.name, "token");
    let tags: Vec<(&str, u8)> = idl
        .messages
        .iter()
        .map(|m| (m.name.as_str(), m.tag))
        .collect();
    assert_eq!(
        tags,
        [
            ("NewDefinition", 0),
            ("InitializeHolding", 1),
            ("Transfer", 2),
            ("Burn", 3),
            ("Mint", 4),
            ("SetAuthority", 5),
            ("ReadState", 6)
        ]
    );
    assert!(
        idl.type_def("Internal").is_none(),
        "the internal enum stays out"
    );
    let transferred = idl.events.iter().find(|e| e.name == "Transferred").unwrap();
    assert_eq!(transferred.selector, event_selector("token", "Transferred"));
}

#[test]
fn nft_core_matches_its_golden_idl() {
    let idl = check_golden("nft", "NftState");
    assert_eq!(idl.name, "nft");
    let new_definition = idl.message("new-definition").unwrap();
    assert_eq!(
        new_definition.fields[2].type_,
        IdlType::Defined {
            defined: "NftMetadata".into()
        }
    );
    assert_eq!(idl.type_def("MetadataStandard").unwrap().kind, "enum");
}

#[test]
fn token_states_decode_through_the_idl() {
    let idl = check_golden("token", "TokenState");
    let mut holding = vec![1u8];
    holding.extend([7u8; 32]);
    holding.extend(690u128.to_le_bytes());
    assert_eq!(
        decode_state(&holding, &idl).unwrap(),
        json!({ "Holding": { "definition_id": bs58_of([7u8; 32]), "balance": "690" } })
    );

    let mut definition = vec![0u8];
    definition.extend(5u32.to_le_bytes());
    definition.extend(b"Probe");
    definition.extend(1000u128.to_le_bytes());
    definition.push(0);
    assert_eq!(
        decode_state(&definition, &idl).unwrap(),
        json!({ "Definition": { "name": "Probe", "total_supply": "1000", "authority": null } })
    );

    let err = decode_state(&[holding.as_slice(), &[0]].concat(), &idl).unwrap_err();
    assert!(err.contains("1 bytes remaining"), "{err}");
}

#[test]
fn nft_states_decode_through_the_idl() {
    let idl = check_golden("nft", "NftState");
    let mut copy = vec![2u8];
    copy.extend([9u8; 32]);
    copy.push(1);
    assert_eq!(
        decode_state(&copy, &idl).unwrap(),
        json!({ "Copy": { "definition_id": bs58_of([9u8; 32]), "owned": true } })
    );
}

fn bs58_of(bytes: [u8; 32]) -> String {
    lee_core::account::AccountId::new(bytes).to_string()
}

// ── shapes ────────────────────────────────────────────────────────────────────

/// A throwaway crate `shape_core` with the given `lib.rs` (and extra source files), its own
/// workspace so cargo never looks above it.
fn shape_crate(lib: &str, extra: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"shape_core\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/lib.rs"), lib).unwrap();
    for (path, content) in extra {
        let path = dir.path().join("src").join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    lock(dir.path());
    dir
}

/// Writes the `Cargo.lock` generation needs: it reads the crate graph `--locked`.
fn lock(dir: &Path) {
    let status = std::process::Command::new(env!("CARGO"))
        .args([
            "generate-lockfile",
            "--offline",
            "--quiet",
            "--manifest-path",
        ])
        .arg(dir.join("Cargo.toml"))
        .status()
        .unwrap();
    assert!(
        status.success(),
        "cargo generate-lockfile in {}",
        dir.display()
    );
}

const SHAPES: &str = r#"
use lee_core::account::AccountId;

pub type Amount = u128;

/// The messages.
pub enum Message {
    /// No fields.
    Ping,
    Pay { to: Option<AccountId>, amount: Amount, memo: Vec<u8> },
    Pair(u64, Inner),
    Nest { outer: Box<Outer>, tags: [u8; 4] },
}

pub struct Inner(pub u32);

pub enum Outer {
    A(Inner),
    B { flag: bool },
}

#[cfg(test)]
pub struct OnlyInTests;
"#;

#[test]
fn every_shape_is_described() {
    let dir = shape_crate(SHAPES, &[]);
    let idl = generate(&options(dir.path(), "Message", Some("Outer"), None)).unwrap();
    assert_eq!(idl.name, "shape");
    assert_eq!(
        idl.message("ping").unwrap().docs.as_deref(),
        Some("No fields.")
    );
    assert!(idl.message("ping").unwrap().fields.is_empty());

    let pay = serde_json::to_value(&idl.message("pay").unwrap().fields).unwrap();
    assert_eq!(
        pay,
        json!([
            { "name": "to", "type": { "option": "account_id" } },
            { "name": "amount", "type": "u128" },
            { "name": "memo", "type": { "vec": "u8" } }
        ]),
        "aliases resolve, AccountId is a primitive"
    );

    let pair = &idl.message("pair").unwrap().fields;
    assert_eq!((pair[0].name.as_str(), pair[1].name.as_str()), ("0", "1"));

    let nest = serde_json::to_value(&idl.message("nest").unwrap().fields).unwrap();
    assert_eq!(
        nest,
        json!([
            { "name": "outer", "type": { "defined": "Outer" } },
            { "name": "tags", "type": { "array": ["u8", 4] } }
        ]),
        "Box is transparent"
    );

    let names: Vec<&str> = idl.types.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(
        names,
        ["Inner", "Outer"],
        "referenced types only, sorted; no aliases"
    );
}

#[test]
fn shapes_decode_through_the_idl() {
    let dir = shape_crate(SHAPES, &[]);
    let idl = generate(&options(dir.path(), "Message", Some("Outer"), None)).unwrap();
    assert_eq!(
        decode_state(&[0, 42, 0, 0, 0], &idl).unwrap(),
        json!({ "A": 42 })
    );
    assert_eq!(
        decode_state(&[1, 1], &idl).unwrap(),
        json!({ "B": { "flag": true } })
    );
    assert_eq!(
        decode_named(&[1, 0, 0, 0], "Inner", &idl).unwrap(),
        json!(1)
    );
    assert!(decode_state(&[2], &idl)
        .unwrap_err()
        .contains("out of range"));
}

#[test]
fn several_state_types_become_state_types() {
    let dir = shape_crate(
        "pub enum Message { Observe }\n\
         pub struct PriceObservations { pub prices: Vec<u64> }\n\
         pub struct OraclePrice { pub price: u64, pub at: Tick }\n\
         pub struct Tick { pub tick: u32 }\n",
        &[],
    );
    let mut opts = options(dir.path(), "Message", None, None);
    opts.states = vec![
        "PriceObservations".into(),
        "OraclePrice".into(),
        "PriceObservations".into(),
    ];
    let idl = generate(&opts).unwrap();
    assert_eq!(idl.state_types, ["PriceObservations", "OraclePrice"]);
    // Each one, and what it references, is described.
    for name in ["PriceObservations", "OraclePrice", "Tick"] {
        assert!(idl.type_def(name).is_some(), "{name} missing");
    }
    // The bytes don't say which one an actor holds: decoding needs a type.
    let err = decode_state(&[0; 12], &idl).unwrap_err();
    assert!(
        err.contains("PriceObservations, OraclePrice") && err.contains("--type"),
        "{err}"
    );
    assert_eq!(
        decode_named(&[7, 0, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0], "OraclePrice", &idl).unwrap(),
        json!({ "price": "7", "at": { "tick": 3 } })
    );
    // It passes the reader's checks.
    assert_eq!(
        SpelIdl::from_json(&idl.to_json_pretty().unwrap()).unwrap(),
        idl
    );
}

#[test]
fn state_markers_name_the_state_types_in_source_order() {
    let dir = shape_crate(
        "use spel_attrs::state;\n\
         pub mod oracle;\n\
         pub enum Message { Observe }\n\
         #[state]\n\
         #[derive(Debug)]\n\
         pub struct PriceObservations { pub prices: Vec<u64> }\n\
         pub struct Tick { pub tick: u32 }\n\
         #[serde(rename = \"x\")]\n\
         pub struct NotMarked { pub y: u8 }\n",
        &[(
            "oracle.rs",
            "#[spel_attrs::state]\npub enum OraclePrice { Set { price: u64, at: crate::Tick }, Unset }\n",
        )],
    );
    let idl = generate(&options(dir.path(), "Message", None, None)).unwrap();
    // Declaration order, a module's items at its `mod` line: `oracle` comes first.
    assert_eq!(idl.state_types, ["OraclePrice", "PriceObservations"]);
    assert!(
        idl.type_def("Tick").is_some(),
        "referenced by a marked type"
    );
    assert!(idl.type_def("NotMarked").is_none());
}

#[test]
fn the_message_marker_names_the_message_enum() {
    let dir = shape_crate(
        "use spel_attrs::{message, state};\n\
         #[message]\n\
         pub enum Message { Transfer { amount: u128 }, Close }\n\
         pub enum Internal { Settle }\n\
         #[state]\n\
         pub struct Counter { pub n: u64 }\n",
        &[],
    );
    let mut opts = options(dir.path(), "unused", None, None);
    opts.message = None;
    let idl = generate(&opts).unwrap();
    let names: Vec<&str> = idl.messages.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["Transfer", "Close"]);
    assert_eq!(idl.state_types, ["Counter"]);
}

#[test]
fn markers_behind_a_feature_count() {
    // A crate keeps spel-attrs optional, so its guest never builds it.
    let dir = shape_crate(
        "#[cfg_attr(feature = \"idl\", spel_attrs::message)]\n\
         #[derive(Debug)]\n\
         pub enum Message { Ping }\n\
         #[cfg_attr(all(feature = \"idl\", not(test)), derive(Debug), spel_attrs::state)]\n\
         pub struct Counter { pub n: u64 }\n\
         #[cfg_attr(feature = \"idl\", derive(Clone))]\n\
         pub struct NotMarked { pub y: u8 }\n",
        &[],
    );
    let mut opts = options(dir.path(), "unused", None, None);
    opts.message = None;
    let idl = generate(&opts).unwrap();
    assert_eq!(idl.messages[0].name, "Ping");
    assert_eq!(idl.state_types, ["Counter"]);
}

#[test]
fn the_message_marker_follows_the_qualified_path_into_modules() {
    let dir = shape_crate(
        "pub mod api;\n",
        &[(
            "api.rs",
            "#[spel_attrs::message]\npub enum Request { Ping }\n",
        )],
    );
    let mut opts = options(dir.path(), "unused", None, None);
    opts.message = None;
    let idl = generate(&opts).unwrap();
    assert_eq!(idl.messages[0].name, "Ping");
}

#[test]
fn without_a_named_or_marked_message_enum_generation_fails() {
    let dir = shape_crate("pub enum Message { Ping }\n", &[]);
    let mut opts = options(dir.path(), "unused", None, None);
    opts.message = None;
    let err = generate(&opts).unwrap_err().to_string();
    assert!(
        err.contains("--message") && err.contains("#[message]"),
        "{err}"
    );
}

#[test]
fn several_marked_message_enums_fail() {
    let dir = shape_crate(
        "#[message]\npub enum A { X }\n#[message]\npub enum B { Y }\n",
        &[],
    );
    let mut opts = options(dir.path(), "unused", None, None);
    opts.message = None;
    let err = generate(&opts).unwrap_err().to_string();
    assert!(err.contains("A, B"), "{err}");
}

#[test]
fn a_named_message_enum_wins_over_the_marker_with_a_warning() {
    let dir = shape_crate(
        "#[message]\npub enum Message { Ping }\npub enum Other { Pong }\n",
        &[],
    );
    let mut warnings = Vec::new();
    let idl = generate_idl(&options(dir.path(), "Other", None, None), |w| {
        warnings.push(w);
    })
    .unwrap();
    assert_eq!(idl.messages[0].name, "Pong");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].contains("`Other`") && warnings[0].contains("(Message)"),
        "{warnings:?}"
    );

    // Naming the marked enum is quiet.
    let idl = generate(&options(dir.path(), "Message", None, None)).unwrap();
    assert_eq!(idl.messages[0].name, "Ping");
}

#[test]
fn named_state_types_win_over_markers_with_a_warning() {
    let dir = shape_crate(
        "pub enum Message { Ping }\n#[state]\npub struct A { pub x: u8 }\npub struct B { pub y: u8 }\n",
        &[],
    );
    let mut warnings = Vec::new();
    let idl = generate_idl(&options(dir.path(), "Message", Some("B"), None), |w| {
        warnings.push(w);
    })
    .unwrap();
    assert_eq!(idl.state_types, ["B"]);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].contains("(B)") && warnings[0].contains("(A)"),
        "{warnings:?}"
    );

    // Naming what the markers say is quiet.
    let idl = generate(&options(dir.path(), "Message", Some("A"), None)).unwrap();
    assert_eq!(idl.state_types, ["A"]);
}

#[test]
fn a_missing_one_of_several_state_types_fails() {
    let dir = shape_crate(
        "pub enum Message { Ping }\npub struct A { pub x: u8 }\n",
        &[],
    );
    let mut opts = options(dir.path(), "Message", None, None);
    opts.states = vec!["A".into(), "Nope".into()];
    let err = generate(&opts).unwrap_err().to_string();
    assert!(err.contains("`Nope`"), "{err}");
}

#[test]
fn a_pda_seed_is_its_32_bytes() {
    let dir = shape_crate(
        "use lee_core::program::PdaSeed;\n\
         pub enum Message { Ping }\n\
         pub struct VaultState { pub seed: PdaSeed, pub next_id: u64 }\n",
        &[],
    );
    let idl = generate(&options(dir.path(), "Message", Some("VaultState"), None)).unwrap();
    let mut state = vec![7_u8; 32];
    state.extend(9_u64.to_le_bytes());
    let decoded = decode_state(&state, &idl).unwrap();
    assert_eq!(decoded["next_id"], json!("9"));
    assert_eq!(
        serde_json::to_value(&idl.type_def("VaultState").unwrap().fields[0].type_).unwrap(),
        json!({ "array": ["u8", 32] })
    );
}

#[test]
fn events_come_from_trait_impls_in_the_named_module() {
    let dir = shape_crate(
        "pub mod outer;\npub enum Message { Ping }\n",
        &[(
            "outer.rs",
            "pub mod ev {\n\
                 pub trait E { const NAME: &'static str; }\n\
                 pub struct Paid { pub amount: u128 }\n\
                 impl E for Paid { const NAME: &'static str = \"Paid\"; }\n\
             }\n",
        )],
    );
    let mut opts = options(dir.path(), "Message", None, Some("outer::ev"));
    opts.namespace = Some("custom".into());
    let idl = generate(&opts).unwrap();
    assert_eq!(idl.name, "custom");
    assert_eq!(idl.events.len(), 1);
    assert_eq!(idl.events[0].selector, event_selector("custom", "Paid"));
    assert!(idl.type_def("Paid").is_some());
}

#[test]
fn the_event_marker_makes_every_impl_of_the_trait_an_event() {
    let dir = shape_crate(
        "pub mod event;\n\
         pub enum Message { Ping }\n\
         pub struct Paid { pub amount: u128 }\n\
         impl event::Ev for Paid { const NAME: &'static str = \"Paid\"; }\n\
         pub trait Named { const NAME: &'static str; }\n\
         pub struct NotAnEvent;\n\
         impl Named for NotAnEvent { const NAME: &'static str = \"NotAnEvent\"; }\n",
        &[(
            "event.rs",
            "#[spel_attrs::event]\n\
             pub trait Ev { const NAME: &'static str; }\n\
             pub struct Refunded { pub amount: u128 }\n\
             impl Ev for Refunded { const NAME: &'static str = \"Refunded\"; }\n",
        )],
    );
    let idl = generate(&options(dir.path(), "Message", None, None)).unwrap();
    let names: Vec<&str> = idl.events.iter().map(|e| e.name.as_str()).collect();
    // Declaration order, a module's items at its `mod` line: `event` comes first.
    assert_eq!(names, ["Refunded", "Paid"]);
    assert_eq!(idl.events[1].selector, event_selector("shape", "Paid"));
    assert!(idl.type_def("Paid").is_some() && idl.type_def("Refunded").is_some());
    assert!(idl.type_def("NotAnEvent").is_none());
}

#[test]
fn without_a_named_module_or_marked_trait_there_are_no_events() {
    let dir = shape_crate(
        "pub enum Message { Ping }\n\
         pub trait Ev { const NAME: &'static str; }\n\
         pub struct Paid;\n\
         impl Ev for Paid { const NAME: &'static str = \"Paid\"; }\n",
        &[],
    );
    let idl = generate(&options(dir.path(), "Message", None, None)).unwrap();
    assert!(idl.events.is_empty(), "no guessing from `const NAME`");
}

#[test]
fn several_marked_event_traits_merge() {
    let dir = shape_crate(
        "use spel_attrs::event;\n\
         pub enum Message { Ping }\n\
         #[event]\npub trait A { const NAME: &'static str; }\n\
         #[event]\npub trait B { const NAME: &'static str; }\n\
         pub struct X;\npub struct Y;\n\
         impl B for Y { const NAME: &'static str = \"Y\"; }\n\
         impl A for X { const NAME: &'static str = \"X\"; }\n",
        &[],
    );
    let idl = generate(&options(dir.path(), "Message", None, None)).unwrap();
    let names: Vec<&str> = idl.events.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["Y", "X"], "impls in declaration order");
}

#[test]
fn a_named_events_module_wins_over_the_marker_with_a_warning() {
    let dir = shape_crate(
        "pub mod ev;\npub mod other;\npub enum Message { Ping }\n",
        &[
            (
                "ev.rs",
                "#[event]\npub trait Ev { const NAME: &'static str; }\n\
                 pub struct Paid;\n\
                 impl Ev for Paid { const NAME: &'static str = \"Paid\"; }\n",
            ),
            (
                "other.rs",
                "pub trait Old { const NAME: &'static str; }\n\
                 pub struct Legacy;\n\
                 impl Old for Legacy { const NAME: &'static str = \"Legacy\"; }\n",
            ),
        ],
    );
    let mut warnings = Vec::new();
    let idl = generate_idl(&options(dir.path(), "Message", None, Some("other")), |w| {
        warnings.push(w);
    })
    .unwrap();
    let names: Vec<&str> = idl.events.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["Legacy"]);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].contains("`other`") && warnings[0].contains("(Ev)"),
        "{warnings:?}"
    );

    // Naming the module that holds the marked trait's impls is quiet.
    let mut warnings = Vec::new();
    let idl = generate_idl(&options(dir.path(), "Message", None, Some("ev")), |w| {
        warnings.push(w);
    })
    .unwrap();
    assert_eq!(idl.events[0].name, "Paid");
    assert!(warnings.is_empty(), "{warnings:?}");
}

#[test]
fn a_marked_event_trait_without_impls_fails() {
    let dir = shape_crate(
        "pub enum Message { Ping }\n#[event]\npub trait Ev { const NAME: &'static str; }\n",
        &[],
    );
    let err = generate(&options(dir.path(), "Message", None, None)).unwrap_err();
    assert!(
        matches!(err, IdlGenError::UnimplementedEventTrait { ref trait_name } if trait_name == "Ev"),
        "{err}"
    );
}

#[test]
fn an_event_impl_without_a_literal_name_fails() {
    let dir = shape_crate(
        "pub enum Message { Ping }\n\
         const PAID: &str = \"Paid\";\n\
         #[event]\npub trait Ev { const NAME: &'static str; }\n\
         pub struct Paid;\n\
         impl Ev for Paid { const NAME: &'static str = PAID; }\n",
        &[],
    );
    let err = generate(&options(dir.path(), "Message", None, None)).unwrap_err();
    assert!(
        matches!(err, IdlGenError::EventWithoutName { ref struct_name, .. } if struct_name == "Paid"),
        "{err}"
    );
}

#[test]
fn two_events_with_one_name_fail() {
    let dir = shape_crate(
        "pub mod ev;\npub enum Message { Ping }\n",
        &[(
            "ev.rs",
            "#[event]\npub trait Ev { const NAME: &'static str; }\n\
             pub struct A;\npub struct B;\n\
             impl Ev for A { const NAME: &'static str = \"Paid\"; }\n\
             impl Ev for B { const NAME: &'static str = \"Paid\"; }\n",
        )],
    );
    for events in [None, Some("ev")] {
        let err = generate(&options(dir.path(), "Message", None, events)).unwrap_err();
        assert!(
            matches!(err, IdlGenError::DuplicateEvent { ref name } if name == "Paid"),
            "{events:?}: {err}"
        );
    }
}

// ── failures ──────────────────────────────────────────────────────────────────

#[test]
fn a_missing_message_enum_fails() {
    let dir = shape_crate(SHAPES, &[]);
    let err = generate(&options(dir.path(), "Msg", None, None)).unwrap_err();
    assert!(
        matches!(err, IdlGenError::NotFound { ref name, .. } if name == "Msg"),
        "{err}"
    );
}

#[test]
fn a_message_that_is_not_an_enum_fails() {
    let dir = shape_crate(SHAPES, &[]);
    let err = generate(&options(dir.path(), "Inner", None, None)).unwrap_err();
    assert!(matches!(err, IdlGenError::MessageNotEnum { .. }), "{err}");
}

#[test]
fn a_missing_state_type_fails() {
    let dir = shape_crate(SHAPES, &[]);
    let err = generate(&options(dir.path(), "Message", Some("State"), None)).unwrap_err();
    assert!(
        matches!(err, IdlGenError::NotFound { ref name, .. } if name == "State"),
        "{err}"
    );
}

#[test]
fn a_test_only_type_is_not_found() {
    let dir = shape_crate(SHAPES, &[]);
    let err = generate(&options(dir.path(), "Message", Some("OnlyInTests"), None)).unwrap_err();
    assert!(matches!(err, IdlGenError::NotFound { .. }), "{err}");
}

#[test]
fn an_undefined_type_fails_naming_its_user() {
    let dir = shape_crate("pub enum Message { Go { x: Missing } }\n", &[]);
    let err = generate(&options(dir.path(), "Message", None, None)).unwrap_err();
    assert!(
        matches!(err, IdlGenError::UnknownType { ref name, ref used_by }
            if name == "Missing" && used_by == "Message::Go"),
        "{err}"
    );
}

#[test]
fn an_events_module_without_events_fails() {
    let dir = shape_crate(SHAPES, &[]);
    let err = generate(&options(dir.path(), "Message", None, Some("event"))).unwrap_err();
    assert!(matches!(err, IdlGenError::NoEvents { .. }), "{err}");
}

#[test]
fn an_unsupported_type_fails() {
    let dir = shape_crate("pub enum Message { Go { x: (u8, u8) } }\n", &[]);
    let err = generate(&options(dir.path(), "Message", None, None)).unwrap_err();
    assert!(matches!(err, IdlGenError::Unsupported { .. }), "{err}");
}

#[test]
fn token_messages_decode_through_the_idl() {
    let idl = check_golden("token", "TokenState");
    let mut transfer = vec![2u8];
    transfer.extend([7u8; 32]);
    transfer.extend(300u128.to_le_bytes());
    assert_eq!(
        decode_message(&transfer, &idl).unwrap(),
        (
            "Transfer".to_owned(),
            json!({ "to": bs58_of([7u8; 32]), "amount": "300" })
        )
    );

    let err = decode_message(&[transfer.as_slice(), &[0]].concat(), &idl).unwrap_err();
    assert!(err.contains("1 bytes remaining"), "{err}");
    let err = decode_message(&[99], &idl).unwrap_err();
    assert!(err.contains("no message with tag 99"), "{err}");
}

// ── types from dependencies the path walk can't see ───────────────────────────

/// A throwaway workspace: `(path, content)` for each file, locked when it has a root manifest.
fn workspace(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (path, content) in files {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    if dir.path().join("Cargo.toml").exists() {
        lock(dir.path());
    }
    dir
}

fn package(name: &str, dependencies: &str) -> String {
    format!(
        "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
         [dependencies]\n{dependencies}"
    )
}

/// The manifest of a `program_core` that uses `dep` as `{ workspace = true }`.
fn uses_dep() -> String {
    package("program_core", "dep.workspace = true\n")
}

/// A workspace of `program_core` in `core/` and `dep` in `dep/`, with `dep`'s files given
/// relative to `dep/`.
fn with_dep(
    dep_manifest: &str,
    dep_files: &[(&str, &str)],
    core_manifest: &str,
    core: &str,
) -> tempfile::TempDir {
    let dep_files: Vec<(String, &str)> = dep_files
        .iter()
        .map(|(path, content)| (format!("dep/{path}"), *content))
        .collect();
    let mut files: Vec<(&str, &str)> = vec![
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"core\", \"dep\"]\nresolver = \"2\"\n\n\
             [workspace.dependencies]\ndep = { path = \"dep\" }\n",
        ),
        ("dep/Cargo.toml", dep_manifest),
        ("core/Cargo.toml", core_manifest),
        ("core/src/lib.rs", core),
    ];
    files.extend(
        dep_files
            .iter()
            .map(|(path, content)| (path.as_str(), *content)),
    );
    workspace(&files)
}

/// The IDL of `core/`, with `Config` as its state.
fn config_idl(dir: &Path) -> SpelIdl {
    generate(&options(&dir.join("core"), "Message", Some("Config"), None)).unwrap()
}

fn fields_of(idl: &SpelIdl, name: &str) -> Vec<String> {
    idl.type_def(name)
        .unwrap_or_else(|| panic!("no type {name}"))
        .fields
        .iter()
        .map(|f| f.name.clone())
        .collect()
}

/// `slot` defines the types in a private module, `facade` re-exports them, and `program_core`
/// imports them from `facade`. Every dependency is `{ workspace = true }`, which has no `path`.
fn layered(facade: &str, core: &str) -> tempfile::TempDir {
    workspace(&[
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"core\", \"facade\", \"slot\"]\nresolver = \"2\"\n\n\
             [workspace.dependencies]\nfacade = { path = \"facade\" }\nslot = { path = \"slot\" }\n",
        ),
        ("slot/Cargo.toml", &package("slot", "")),
        ("slot/src/lib.rs", "mod inner;\npub use inner::{Held, Holder, State};\n"),
        (
            "slot/src/inner.rs",
            "pub type Amount = u128;\n\
             pub struct Holder { pub account: u64, pub weight: Amount }\n\
             pub enum Held { Nobody, One { holder: Holder } }\n\
             pub struct State { pub from_slot: bool }\n",
        ),
        ("facade/Cargo.toml", &package("facade", "slot.workspace = true\n")),
        ("facade/src/lib.rs", facade),
        (
            "core/Cargo.toml",
            &package("program_core", "facade.workspace = true\nslot.workspace = true\n"),
        ),
        ("core/src/lib.rs", core),
    ])
}

#[test]
fn a_type_imported_through_re_exports_is_described() {
    let dir = layered(
        "pub use slot::Held;\n",
        "use facade::Held;\n\
         pub enum Message { Set(u64) }\n\
         pub struct Config { pub admin: Held, pub again: facade::Held }\n",
    );
    let idl = generate(&options(
        &dir.path().join("core"),
        "Message",
        Some("Config"),
        None,
    ))
    .unwrap();
    let types = serde_json::to_value(&idl.types).unwrap();
    assert_eq!(
        types,
        json!([
            { "name": "Config", "kind": "struct", "fields": [
                { "name": "admin", "type": { "defined": "Held" } },
                { "name": "again", "type": { "defined": "Held" } }
            ] },
            { "name": "Held", "kind": "enum", "variants": [
                { "name": "Nobody" },
                { "name": "One", "fields": [ { "name": "holder", "type": { "defined": "Holder" } } ] }
            ] },
            { "name": "Holder", "kind": "struct", "fields": [
                { "name": "account", "type": "u64" },
                { "name": "weight", "type": "u128" }
            ] }
        ]),
        "a qualified path resolves too, and the slot's own names resolve in the slot"
    );
}

#[test]
fn an_explicit_import_picks_its_crates_type() {
    let dir = layered(
        "pub use slot::*;\npub struct State { pub from_facade: bool }\n",
        "use slot::State;\n\
         pub enum Message { Set(u64) }\n\
         pub struct Config { pub state: State, pub held: facade::Held }\n",
    );
    let idl = generate(&options(
        &dir.path().join("core"),
        "Message",
        Some("Config"),
        None,
    ))
    .unwrap();
    let state = idl.types.iter().find(|t| t.name == "State").unwrap();
    assert_eq!(
        state.fields[0].name, "from_slot",
        "the imported State, not facade's"
    );
    assert!(
        idl.types.iter().any(|t| t.name == "Held"),
        "found through the glob"
    );
}

#[test]
fn two_types_of_one_name_fail() {
    let dir = layered(
        "pub use slot::Held;\n",
        "use facade::Held;\n\
         pub enum Message { Set(u64) }\n\
         pub struct Holder { pub mine: bool }\n\
         pub struct Config { pub own: Holder, pub admin: Held }\n",
    );
    let err = generate(&options(
        &dir.path().join("core"),
        "Message",
        Some("Config"),
        None,
    ))
    .unwrap_err();
    assert!(
        matches!(err, IdlGenError::SameName { ref name, .. } if name == "Holder"),
        "{err}"
    );
}

#[test]
fn a_glob_import_cycle_ends_in_an_unknown_type() {
    let dir = shape_crate(
        "mod a { pub use super::*; }\npub use a::*;\npub enum Message { Go { x: Missing } }\n",
        &[],
    );
    let err = generate(&options(dir.path(), "Message", None, None)).unwrap_err();
    assert!(
        matches!(err, IdlGenError::UnknownType { ref name, .. } if name == "Missing"),
        "{err}"
    );
}

#[test]
fn a_modules_own_type_shadows_its_glob_import() {
    let dir = layered(
        "pub use slot::*;\npub struct State { pub from_facade: bool }\n",
        "use facade::State;\n\
         pub enum Message { Set(u64) }\n\
         pub struct Config { pub state: State }\n",
    );
    assert_eq!(fields_of(&config_idl(dir.path()), "State"), ["from_facade"]);
}

#[test]
fn a_renamed_import_is_described_under_its_own_name() {
    let dir = layered(
        "pub use slot::Holder as Renamed;\n",
        "use slot::Holder as Alias;\n\
         pub type Slot = Alias;\n\
         pub enum Message { Set(u64) }\n\
         pub struct Config { pub a: facade::Renamed, pub b: Alias, pub c: Slot }\n",
    );
    let idl = config_idl(dir.path());
    for field in &idl.type_def("Config").unwrap().fields {
        assert_eq!(
            field.type_,
            IdlType::Defined {
                defined: "Holder".into()
            },
            "{}",
            field.name
        );
    }
    assert_eq!(fields_of(&idl, "Holder"), ["account", "weight"]);
}

#[test]
fn an_enum_glob_does_not_hide_the_enum_from_a_later_glob() {
    // rustfmt sorts `use x::Kind::*;` before `use x::*;`.
    let dir = layered(
        "pub mod m {\n    use slot::Held::*;\n    use slot::*;\n    pub struct S { pub h: Held }\n}\n",
        "use slot::Held::*;\n\
         use slot::*;\n\
         pub enum Message { Set(u64) }\n\
         pub struct Config { pub h: Held, pub s: facade::m::S }\n",
    );
    let idl = config_idl(dir.path());
    assert!(idl.type_def("Held").is_some());
    assert_eq!(fields_of(&idl, "S"), ["h"]);
}

#[test]
fn a_glob_brings_in_only_the_names_its_module_can_see() {
    for facade in [
        "use crate::a::Holder; pub fn f(_: Holder) {}",
        "struct Holder { pub from_facade: u8 }",
        "use crate::a::*; pub fn f(_: Holder) {}",
    ] {
        let lib = format!(
            "mod a {{ pub struct Holder {{ pub from_a: u8 }} }}\n\
             mod b {{ pub struct Holder {{ pub from_b: u8 }} }}\n\
             mod facade {{ {facade} }}\n\
             pub mod m {{\n    use crate::facade::*;\n    use crate::b::*;\n    \
             pub struct Wrap {{ pub h: Holder }}\n}}\n"
        );
        let dir = with_dep(
            &package("dep", ""),
            &[("src/lib.rs", &lib)],
            &uses_dep(),
            "pub enum Message { Set(u64) }\npub struct Config { pub w: dep::m::Wrap }\n",
        );
        assert_eq!(
            fields_of(&config_idl(dir.path()), "Holder"),
            ["from_b"],
            "{facade}"
        );
    }
}

#[test]
fn a_dependencys_types_follow_its_enabled_features() {
    let dir = with_dep(
        &format!(
            "{}\n[features]\ndefault = [\"wide\"]\nwide = []\nnarrow = []\n",
            package("dep", "")
        ),
        &[(
            "src/lib.rs",
            "#[cfg(feature = \"wide\")]\npub struct Holder { pub wide: u128 }\n\
             #[cfg(not(feature = \"wide\"))]\npub struct Holder { pub narrow: u8 }\n\
             #[cfg(all(feature = \"wide\", not(feature = \"narrow\")))]\n\
             pub struct OnlyWide { pub w: u128 }\n\
             #[cfg(any(feature = \"narrow\", feature = \"other\"))]\n\
             pub struct Picked { pub narrow: u8 }\n\
             #[cfg(any(feature = \"wide\", feature = \"narrow\"))]\n\
             pub struct Picked { pub wide: u8 }\n",
        )],
        &uses_dep(),
        "pub enum Message { Set(u64) }\n\
         pub struct Config { pub h: dep::Holder, pub w: dep::OnlyWide, pub p: dep::Picked }\n",
    );
    let idl = config_idl(dir.path());
    assert_eq!(fields_of(&idl, "Holder"), ["wide"]);
    assert_eq!(fields_of(&idl, "OnlyWide"), ["w"]);
    assert_eq!(fields_of(&idl, "Picked"), ["wide"]);
}

#[test]
fn path_attributes_resolve_the_way_rustc_does() {
    let dir = shape_crate(
        "mod a;\n#[path = \"impls/types.rs\"]\nmod types;\n\
         pub enum Message { Set { h: a::Holder, t: types::Thing, d: a::inner::c::Deep } }\n",
        &[
            (
                "a.rs",
                "#[path = \"b_impl.rs\"]\nmod b;\npub use b::Holder;\n\
                 pub mod inner {\n    #[path = \"x.rs\"]\n    pub mod c;\n}\n",
            ),
            ("b_impl.rs", "pub struct Holder { pub h: u8 }\n"),
            ("impls/types.rs", "mod inner;\npub use inner::Thing;\n"),
            ("impls/inner.rs", "pub struct Thing { pub t: u8 }\n"),
            ("a/inner/x.rs", "pub struct Deep { pub d: u8 }\n"),
        ],
    );
    let idl = generate(&options(dir.path(), "Message", None, None)).unwrap();
    for name in ["Holder", "Thing", "Deep"] {
        assert!(idl.type_def(name).is_some(), "{name}");
    }
}

#[test]
fn a_generic_alias_takes_its_arguments_from_the_use_site() {
    let dir = with_dep(
        &package("dep", ""),
        &[(
            "src/lib.rs",
            "pub type List<T> = Vec<T>;\npub type Defaulted<T = u16> = Option<T>;\n",
        )],
        &uses_dep(),
        "pub struct Mine { pub m: u8 }\n\
         pub enum Message { Set(u64) }\n\
         pub struct Config { pub l: dep::List<Mine>, pub d: dep::Defaulted }\n",
    );
    let idl = config_idl(dir.path());
    assert_eq!(
        serde_json::to_value(&idl.type_def("Config").unwrap().fields).unwrap(),
        json!([
            { "name": "l", "type": { "vec": { "defined": "Mine" } } },
            { "name": "d", "type": { "option": "u16" } }
        ])
    );

    let dir = shape_crate(
        "pub type List<T> = Vec<T>;\npub enum Message { Go { l: List } }\n",
        &[],
    );
    let err = generate(&options(dir.path(), "Message", None, None)).unwrap_err();
    assert!(matches!(err, IdlGenError::Unsupported { .. }), "{err}");
}

#[test]
fn an_import_shadows_a_dependency_of_the_same_name() {
    let dir = workspace(&[
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"core\", \"dep\", \"dep2\"]\nresolver = \"2\"\n\n\
             [workspace.dependencies]\ndep = { path = \"dep\" }\ndep2 = { path = \"dep2\" }\n",
        ),
        ("dep/Cargo.toml", &package("dep", "")),
        ("dep/src/lib.rs", "pub struct Holder { pub from_dep: u8 }\n"),
        ("dep2/Cargo.toml", &package("dep2", "")),
        ("dep2/src/lib.rs", "pub struct Other;\n"),
        (
            "core/Cargo.toml",
            &package(
                "program_core",
                "dep.workspace = true\ndep2.workspace = true\n",
            ),
        ),
        (
            "core/src/lib.rs",
            "mod local { pub use dep::Holder; }\n\
             mod shim { pub mod dep2 { pub use dep::Holder; } }\n\
             pub mod m {\n    use crate::local as dep2;\n    pub struct Config { pub h: dep2::Holder }\n}\n\
             pub mod n {\n    use crate::shim::*;\n    pub struct Again { pub h: dep2::Holder }\n}\n\
             pub enum Message { Set { a: m::Config, b: n::Again } }\n",
        ),
    ]);
    let idl = generate(&options(&dir.path().join("core"), "Message", None, None)).unwrap();
    assert_eq!(fields_of(&idl, "Holder"), ["from_dep"]);
}

#[test]
fn extern_crate_names_resolve() {
    let dir = layered(
        "extern crate self as facade_alias;\n\
         extern crate slot as renamed;\n\
         pub use renamed::Holder;\n\
         pub struct Inner { pub x: u8 }\n\
         pub struct Selfish { pub inner: facade_alias::Inner }\n\
         pub mod deep { pub struct D { pub held: renamed::Held } }\n\
         pub mod near { extern crate slot as nearby; pub struct N { pub state: nearby::State } }\n\
         pub mod colon { pub struct C { pub h: ::renamed::Holder } }\n\
         pub mod deep2 { pub struct E { pub i: facade_alias::Inner } }\n",
        "pub enum Message { Set(u64) }\n\
         pub struct Config {\n\
             pub h: facade::Holder,\n\
             pub s: facade::Selfish,\n\
             pub d: facade::deep::D,\n\
             pub n: facade::near::N,\n\
             pub c: facade::colon::C,\n\
             pub e: facade::deep2::E,\n\
         }\n",
    );
    let idl = config_idl(dir.path());
    for name in ["Holder", "Inner", "Held", "State"] {
        assert!(idl.type_def(name).is_some(), "{name}");
    }
}

#[test]
fn a_2015_crates_paths_start_at_its_root() {
    let dir = with_dep(
        &package("dep", "").replace("2021", "2015"),
        &[(
            "src/lib.rs",
            "mod a {\n    use b::Thing;\n    use ::b::Third;\n    \
             pub struct Holder { pub t: Thing, pub o: ::b::Other, pub r: Third }\n}\n\
             mod b {\n    pub struct Thing { pub x: u8 }\n    pub struct Other { pub y: u8 }\n    \
             pub struct Third { pub z: u8 }\n}\n\
             pub use a::Holder;\n",
        )],
        &uses_dep(),
        "pub enum Message { Set(u64) }\npub struct Config { pub h: dep::Holder }\n",
    );
    let idl = config_idl(dir.path());
    assert_eq!(fields_of(&idl, "Thing"), ["x"]);
    assert_eq!(fields_of(&idl, "Other"), ["y"]);
    assert_eq!(fields_of(&idl, "Third"), ["z"]);
}

#[test]
fn a_cdylib_core_crate_still_follows_its_imports() {
    let dir = with_dep(
        &package("dep", ""),
        &[("src/lib.rs", "pub struct Holder { pub x: u8 }\n")],
        &format!("{}\n[lib]\ncrate-type = [\"cdylib\"]\n", uses_dep()),
        "pub enum Message { Set(u64) }\npub struct Config { pub h: dep::Holder }\n",
    );
    assert_eq!(fields_of(&config_idl(dir.path()), "Holder"), ["x"]);
}

#[test]
fn a_dependencys_lib_path_is_read() {
    let lib_path = |name: &str| format!("{}\n[lib]\npath = \"src/root.rs\"\n", package(name, ""));
    let files = [
        ("src/root.rs", "mod inner;\npub use inner::Holder;\n"),
        ("src/inner.rs", "pub struct Holder { pub x: u8 }\n"),
    ];
    let dir = with_dep(
        &lib_path("dep"),
        &files,
        &uses_dep(),
        "pub enum Message { Set(u64) }\npub struct Config { pub h: dep::Holder }\n",
    );
    assert_eq!(
        fields_of(&config_idl(dir.path()), "Holder"),
        ["x"],
        "through imports"
    );

    let dir = workspace(&[
        ("dep/Cargo.toml", &lib_path("dep")),
        ("dep/src/root.rs", files[0].1),
        ("dep/src/inner.rs", files[1].1),
        (
            "core/Cargo.toml",
            &format!(
                "{}\n[workspace]\n",
                package("program_core", "dep = { path = \"../dep\" }\n")
            ),
        ),
        (
            "core/src/lib.rs",
            "pub enum Message { Set(u64) }\npub struct Config { pub h: dep::Holder }\n",
        ),
    ]);
    assert_eq!(
        fields_of(&config_idl(dir.path()), "Holder"),
        ["x"],
        "as a path dependency"
    );
}

#[test]
fn an_event_payload_from_a_dependency_is_described() {
    let dir = layered(
        "pub use slot::Holder;\n",
        "pub enum Message { Set(u64) }\n\
         #[event]\npub trait Ev { const NAME: &'static str; }\n\
         impl Ev for facade::Holder { const NAME: &'static str = \"held\"; }\n",
    );
    let idl = generate(&options(&dir.path().join("core"), "Message", None, None)).unwrap();
    assert_eq!(idl.events.len(), 1);
    assert_eq!(
        idl.events[0].type_,
        IdlType::Defined {
            defined: "Holder".into()
        }
    );
    assert!(idl.type_def("Holder").is_some());

    let dir = layered(
        "pub use slot::Holder;\n",
        "pub enum Message { Set(u64) }\n\
         pub mod event {\n\
             use facade::Holder;\n\
             pub trait Ev { const NAME: &'static str; }\n\
             impl Ev for Holder { const NAME: &'static str = \"held\"; }\n\
         }\n",
    );
    let idl = generate(&options(
        &dir.path().join("core"),
        "Message",
        None,
        Some("event"),
    ))
    .unwrap();
    assert_eq!(idl.events.len(), 1);
    assert!(
        idl.type_def("Holder").is_some(),
        "resolved in the impl's module"
    );
}

#[test]
fn every_path_form_resolves_in_a_dependency() {
    let dir = layered(
        "pub mod outer {\n\
             pub struct A { pub x: u8 }\n\
             pub type Slot = inner::Local;\n\
             pub mod inner {\n\
                 pub struct Local { pub y: u8 }\n\
                 pub struct Paths { pub a: super::A, pub b: crate::outer::A, pub c: ::slot::Holder, pub d: self::Local }\n\
             }\n\
         }\n\
         mod hidden { pub mod nested { pub struct Deep { pub z: u8 } } }\n\
         pub use hidden::nested::{self};\n",
        "pub enum Message { Set(u64) }\n\
         pub struct Config {\n\
             pub p: facade::outer::inner::Paths,\n\
             pub s: facade::outer::Slot,\n\
             pub n: facade::nested::Deep,\n\
         }\n",
    );
    let idl = config_idl(dir.path());
    let names: Vec<&str> = idl.types.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["A", "Config", "Deep", "Holder", "Local", "Paths"]);
}

#[test]
fn a_dev_dependency_is_not_followed() {
    let dir = with_dep(
        &package("dep", ""),
        &[("src/lib.rs", "pub struct Holder { pub x: u8 }\n")],
        &format!(
            "{}\n[dev-dependencies]\ndep.workspace = true\n",
            package("program_core", "")
        ),
        "pub enum Message { Set(u64) }\npub struct Config { pub h: dep::Holder }\n",
    );
    let err = generate(&options(
        &dir.path().join("core"),
        "Message",
        Some("Config"),
        None,
    ))
    .unwrap_err();
    assert!(
        matches!(err, IdlGenError::UnknownType { ref name, .. } if name == "Holder"),
        "{err}"
    );
}

#[test]
fn an_unreadable_crate_graph_warns_and_never_writes_the_lock() {
    let dir = shape_crate("pub enum Message { Go { x: Missing } }\n", &[]);
    std::fs::remove_file(dir.path().join("Cargo.lock")).unwrap();
    let mut warnings = Vec::new();
    let err = generate_idl(&options(dir.path(), "Message", None, None), |w| {
        warnings.push(w);
    })
    .unwrap_err();
    assert!(
        matches!(err, IdlGenError::UnknownType { ref name, .. } if name == "Missing"),
        "{err}"
    );
    assert!(
        matches!(warnings.as_slice(), [w] if w.contains("cargo metadata")),
        "{warnings:?}"
    );
    assert!(!dir.path().join("Cargo.lock").exists());
}

#[test]
fn an_import_never_resolves_through_itself() {
    let cases = [
        (
            "#[macro_export]\nmacro_rules! dep { () => {} }\npub struct Holder { pub x: u8 }\n",
            "pub mod m { use dep::{dep, Holder}; pub struct W { pub h: Holder } }\n",
            "x",
        ),
        (
            "pub fn dep() {}\npub struct Holder { pub x: u8 }\n",
            "pub mod m { use dep::dep; pub struct W { pub h: dep::Holder } }\n",
            "x",
        ),
        (
            "pub mod dep { pub struct Holder { pub y: u8 } }\npub struct Holder { pub x: u8 }\n",
            "pub mod m { use dep::dep; pub struct W { pub h: dep::Holder } }\n",
            "y",
        ),
    ];
    for (dep, core, field) in cases {
        let dir = with_dep(
            &package("dep", ""),
            &[("src/lib.rs", dep)],
            &uses_dep(),
            &format!("{core}pub enum Message {{ Set {{ w: m::W }} }}\n"),
        );
        let idl = generate(&options(&dir.path().join("core"), "Message", None, None)).unwrap();
        assert_eq!(fields_of(&idl, "Holder"), [field], "{core}");
    }
}

#[test]
fn many_globs_in_one_module_resolve_quickly() {
    let modules: String = (1..=10)
        .map(|n| format!("pub mod m{n} {{}}\n"))
        .collect::<String>()
        .replace(
            "pub mod m10 {}",
            "pub mod m10 { pub struct Holder { pub x: u8 } }",
        );
    let globs: String = (1..=10).map(|n| format!("use dep::m{n}::*;\n")).collect();
    let dir = with_dep(
        &package("dep", ""),
        &[(
            "src/lib.rs",
            &format!("{modules}pub mod inner {{ pub struct Chained {{ pub a: u64 }} }}\n"),
        )],
        &uses_dep(),
        &format!(
            "pub mod m {{\n{globs}pub struct W {{ pub h: Holder }}\n}}\n\
             pub mod c {{ use dep::*; use inner::*; pub struct C {{ pub c: Chained }} }}\n\
             pub enum Message {{ Set {{ w: m::W, c: c::C }} }}\n"
        ),
    );
    let idl = generate(&options(&dir.path().join("core"), "Message", None, None)).unwrap();
    assert_eq!(fields_of(&idl, "Holder"), ["x"]);
    assert_eq!(
        fields_of(&idl, "Chained"),
        ["a"],
        "a glob path through another glob"
    );
}

#[test]
fn a_glob_passes_on_only_what_every_module_on_the_way_can_see() {
    let restricted = |vis: &str| {
        format!(
            "mod x {{ pub mod y {{ {vis} struct Holder {{ pub from_y: u8 }} }} }}\n\
             mod b {{ pub struct Holder {{ pub from_b: u8 }} }}\n\
             pub mod m {{ use crate::x::y::*; use crate::b::*; pub struct W {{ pub h: Holder }} }}\n"
        )
    };
    let mut cases = vec![
        (
            "pub mod p {\n\
                 pub mod b { pub(super) struct Holder { pub from_b: u8 } }\n\
                 pub mod m { use crate::a::*; use crate::other::*; pub struct W { pub h: Holder } }\n\
             }\n\
             pub mod a { pub use crate::p::b::*; }\n\
             pub mod other { pub struct Holder { pub from_other: u8 } }\n"
                .to_owned(),
            "dep::p::m::W",
            "from_other",
        ),
        (
            "pub mod x { pub struct Holder { pub from_x: u8 } }\n\
             pub mod y { pub struct Holder { pub from_y: u8 } }\n\
             pub mod z { pub struct Holder { pub from_z: u8 } }\n\
             pub mod a { use crate::x::Holder; pub use crate::y::*; }\n\
             pub mod m { use crate::a::*; use crate::z::*; pub struct W { pub h: Holder } }\n"
                .to_owned(),
            "dep::m::W",
            "from_z",
        ),
        (
            "mod x { pub mod y { pub(crate) struct Holder { pub from_y: u8 } } }\n\
             pub mod m { use crate::x::y::*; pub struct W { pub h: Holder } }\n"
                .to_owned(),
            "dep::m::W",
            "from_y",
        ),
    ];
    for vis in ["pub(super)", "pub(in crate::x)", "pub(self)"] {
        cases.push((restricted(vis), "dep::m::W", "from_b"));
    }
    for (lib, path, field) in &cases {
        let dir = with_dep(
            &package("dep", ""),
            &[("src/lib.rs", lib)],
            &uses_dep(),
            &format!("pub enum Message {{ Set(u64) }}\npub struct Config {{ pub w: {path} }}\n"),
        );
        assert_eq!(
            fields_of(&config_idl(dir.path()), "Holder"),
            [*field],
            "{lib}"
        );
    }
}

#[test]
fn an_alias_named_like_its_target_finds_the_target() {
    let dir = with_dep(
        &package("dep", ""),
        &[("src/lib.rs", "pub struct Holder { pub x: u8 }\n")],
        &uses_dep(),
        "pub type Holder = dep::Holder;\npub enum Message { Set { h: Holder } }\n",
    );
    let idl = generate(&options(&dir.path().join("core"), "Message", None, None)).unwrap();
    assert_eq!(
        fields_of(&idl, "Holder"),
        ["x"],
        "over a workspace dependency"
    );

    let dir = workspace(&[
        (
            "core/Cargo.toml",
            &format!(
                "{}\n[workspace]\n",
                package("program_core", "dep = { path = \"../dep\" }\n")
            ),
        ),
        (
            "core/src/lib.rs",
            "pub type Holder = dep::Holder;\npub enum Message { Set { h: Holder } }\n",
        ),
        (
            "dep/Cargo.toml",
            &package("dep", "dep2 = { path = \"../dep2\" }\n"),
        ),
        ("dep/src/lib.rs", "pub type Holder = dep2::Holder;\n"),
        ("dep2/Cargo.toml", &package("dep2", "")),
        ("dep2/src/lib.rs", "pub struct Holder { pub z: u8 }\n"),
    ]);
    lock(&dir.path().join("core"));
    let idl = generate(&options(&dir.path().join("core"), "Message", None, None)).unwrap();
    assert_eq!(
        fields_of(&idl, "Holder"),
        ["z"],
        "through two path dependencies"
    );
}

#[test]
fn a_path_attribute_on_an_inline_module_names_its_directory() {
    let dir = shape_crate(
        "#[path = \"thread_files\"]\npub mod thread {\n    pub mod deep;\n    \
         #[path = \"tls.rs\"]\n    pub mod local_data;\n}\npub mod foo;\n\
         pub enum Message { Set { h: thread::deep::Holder, t: thread::local_data::Tls, \
         l: foo::nm::leaf::Leaf } }\n",
        &[
            ("thread_files/deep.rs", "pub struct Holder { pub h: u8 }\n"),
            ("thread_files/tls.rs", "pub struct Tls { pub t: u8 }\n"),
            (
                "foo.rs",
                "#[path = \"nm_files\"]\npub mod nm { pub mod leaf; }\n",
            ),
            ("nm_files/leaf.rs", "pub struct Leaf { pub l: u8 }\n"),
        ],
    );
    let idl = generate(&options(dir.path(), "Message", None, None)).unwrap();
    for name in ["Holder", "Tls", "Leaf"] {
        assert!(idl.type_def(name).is_some(), "{name}");
    }
}

#[test]
fn a_cfg_on_an_extern_crate_counts() {
    let dir = layered(
        "#[cfg(test)]\nextern crate self as chosen;\n\
         #[cfg(not(test))]\nextern crate slot as chosen;\n\
         pub struct Holder { pub from_facade: u8 }\n\
         pub mod pick { pub struct P { pub h: chosen::Holder } }\n",
        "pub enum Message { Set(u64) }\npub struct Config { pub p: facade::pick::P }\n",
    );
    assert_eq!(
        fields_of(&config_idl(dir.path()), "Holder"),
        ["account", "weight"]
    );
}

#[test]
fn an_unreadable_path_dependency_warns_once() {
    let dir = workspace(&[
        (
            "core/Cargo.toml",
            &format!(
                "{}\n[workspace]\n",
                package("program_core", "bad = { path = \"../bad\" }\n")
            ),
        ),
        (
            "core/src/lib.rs",
            "use bad::X;\npub enum Message { Set { x: X } }\n",
        ),
        ("bad/Cargo.toml", &package("bad", "")),
        (
            "bad/src/lib.rs",
            "pub struct X { pub a: u8 }\nfn broken( {\n",
        ),
    ]);
    lock(&dir.path().join("core"));
    let mut warnings = Vec::new();
    let err = generate_idl(
        &options(&dir.path().join("core"), "Message", None, None),
        |w| warnings.push(w),
    )
    .unwrap_err();
    assert!(
        matches!(err, IdlGenError::UnknownType { ref name, .. } if name == "X"),
        "{err}"
    );
    assert_eq!(warnings.len(), 1, "{warnings:?}");
}

/// A `dep` whose root re-exports `k` modules that each import `Holder` from the root, then the
/// module that defines it. `each` goes into every one of the `k` modules.
fn modules_importing_holder(k: usize, import: &str, each: &str) -> String {
    let mut lib: String = (1..=k)
        .map(|i| {
            format!("mod m{i} {{ {import} crate::Holder; {each} pub struct A{i} {{ pub h: Holder }} }}\n")
        })
        .collect();
    lib.push_str("mod types { pub struct Holder { pub x: u8 } }\n");
    lib.extend((1..=k).map(|i| format!("pub use m{i}::*;\n")));
    lib.push_str("pub use types::*;\n");
    lib
}

fn holder_through_modules(lib: &str) -> tempfile::TempDir {
    with_dep(
        &package("dep", ""),
        &[("src/lib.rs", lib)],
        &uses_dep(),
        "pub enum Message { Set(u64) }\npub struct Config { pub h: dep::Holder, pub a: dep::A3 }\n",
    )
}

#[test]
fn a_name_many_modules_import_resolves_quickly() {
    let cases = [
        (12, "use", ""),
        (12, "use", "pub use self::inner::*; mod inner {}"),
        (12, "pub use", ""),
        (5, "use", "pub use crate::types::*;"),
    ];
    for (k, import, each) in cases {
        let dir = holder_through_modules(&modules_importing_holder(k, import, each));
        let idl = config_idl(dir.path());
        assert_eq!(fields_of(&idl, "Holder"), ["x"], "{import} {each}");
        assert_eq!(fields_of(&idl, "A3"), ["h"], "{import} {each}");
    }
}

#[test]
fn an_import_being_followed_shadows_its_modules_globs() {
    for import in ["use", "pub use"] {
        let dir = with_dep(
            &package("dep", ""),
            &[(
                "src/lib.rs",
                &format!(
                    "pub mod hub {{ pub use crate::s::*; pub use crate::real::*; }}\n\
                     pub mod real {{ pub struct X {{ pub from_real: u8 }} }}\n\
                     pub mod other {{ pub struct X {{ pub from_other: u8 }} }}\n\
                     pub mod s {{ {import} crate::hub::X; pub use crate::other::*; \
                     pub struct W {{ pub x: X }} }}\n"
                ),
            )],
            &uses_dep(),
            "pub enum Message { Set(u64) }\npub struct Config { pub w: dep::s::W }\n",
        );
        assert_eq!(
            fields_of(&config_idl(dir.path()), "X"),
            ["from_real"],
            "{import}"
        );
    }
}

#[test]
fn a_tangle_of_imports_stops_with_a_warning() {
    let lib = modules_importing_holder(10, "use", "pub use crate::types::*;");
    let dir = holder_through_modules(&lib);
    let mut warnings = Vec::new();
    let err = generate_idl(
        &options(&dir.path().join("core"), "Message", Some("Config"), None),
        |w| warnings.push(w),
    )
    .unwrap_err();
    assert!(
        matches!(err, IdlGenError::UnknownType { ref name, .. } if name == "Holder"),
        "{err}"
    );
    assert!(
        matches!(warnings.as_slice(), [w] if w.contains("gave up following the imports of `dep::Holder`")),
        "{warnings:?}"
    );
}

#[test]
fn an_import_waiting_on_another_shadows_its_modules_globs() {
    let layout = |s_import: &str, t_glob: &str| {
        format!(
            "pub mod real {{ pub struct X {{ pub from_real: u8 }} }}\n\
             pub mod other {{ pub struct X {{ pub from_other: u8 }} }}\n\
             pub mod hub {{ pub use crate::s::*; pub use crate::t::*; pub use crate::real::*; }}\n\
             pub mod hub2 {{ pub use crate::t::*; }}\n\
             pub mod s {{ {s_import} crate::hub2::X; pub use crate::other::*; }}\n\
             pub mod t {{ pub use crate::hub::X; {t_glob} pub struct W {{ pub x: X }} }}\n"
        )
    };
    let cycle = "pub mod other { pub struct X { pub from_other: u8 } }\n\
                 pub mod hub { pub use crate::s::X; }\n\
                 pub mod s { pub use crate::hub::X; pub use crate::other::*; pub struct W { pub x: X } }\n"
        .to_owned();
    let cases = [
        (layout("use", ""), "t", "from_real"),
        (layout("use", "pub use crate::real::*;"), "t", "from_real"),
        (
            layout("pub use", "pub use crate::real::*;"),
            "t",
            "from_real",
        ),
        (cycle, "s", "from_other"),
    ];
    for (lib, module, field) in cases {
        let dir = with_dep(
            &package("dep", ""),
            &[("src/lib.rs", &lib)],
            &uses_dep(),
            &format!(
                "pub enum Message {{ Set(u64) }}\npub struct Config {{ pub w: dep::{module}::W }}\n"
            ),
        );
        assert_eq!(fields_of(&config_idl(dir.path()), "X"), [field], "{lib}");
    }
}

#[test]
fn globs_that_meet_again_resolve_quickly() {
    let mesh: String = (1..=8)
        .map(|i| {
            let others: String = (1..=8)
                .filter(|&j| j != i)
                .map(|j| format!("pub use crate::m{j}::*; "))
                .collect();
            format!("mod m{i} {{ use crate::types::Holder; {others}pub struct A{i} {{ pub h: Holder }} }}\npub use m{i}::*;\n")
        })
        .collect();
    let layers: String = (1..=16)
        .flat_map(|i| ["a", "b"].map(|s| (i, s)))
        .map(|(i, s)| {
            let next = if i == 16 {
                String::new()
            } else {
                format!("pub use crate::l{0}a::*; pub use crate::l{0}b::*; ", i + 1)
            };
            format!("mod l{i}{s} {{ use crate::types::Holder; {next}pub struct F{s}{i} {{ pub h: Holder }} }}\n")
        })
        .collect::<String>()
        + "pub use l1a::*;\npub use l1b::*;\n";
    for modules in [mesh, layers] {
        let dir = with_dep(
            &package("dep", ""),
            &[(
                "src/lib.rs",
                &format!("pub mod types {{ pub struct Holder {{ pub x: u8 }} }}\n{modules}pub use types::*;\n"),
            )],
            &uses_dep(),
            "pub enum Message { Set(u64) }\npub struct Config { pub h: dep::Holder }\n",
        );
        assert_eq!(
            fields_of(&config_idl(dir.path()), "Holder"),
            ["x"],
            "{modules}"
        );
    }
}
