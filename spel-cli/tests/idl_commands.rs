//! `spel encode` and offline `spel inspect --data` against the real binary, with the golden
//! token IDL from spel-framework-core's fixtures.

// Test helpers outside #[test] functions: clippy.toml's allow-*-in-tests covers only the tests.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic_in_result_fn
)]

use std::process::Command;

fn token_idl() -> String {
    format!(
        "{}/../spel-framework-core/tests/fixtures/golden/token.json",
        env!("CARGO_MANIFEST_DIR")
    )
}

fn spel(args: &[&str]) -> std::process::Output {
    let dir = tempfile::tempdir().unwrap();
    Command::new(env!("CARGO_BIN_EXE_spel"))
        .current_dir(dir.path())
        .env("LEE_WALLET_HOME_DIR", dir.path())
        .args(args)
        .output()
        .expect("failed to run spel binary")
}

fn stdout(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn stderr(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn encode_prints_tag_then_fields() {
    let to = "ab".repeat(32);
    let out = spel(&[
        "--idl",
        &token_idl(),
        "encode",
        "transfer",
        "--to",
        &to,
        "--amount",
        "300",
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    let expected = format!("02{to}{}", hex::encode(300u128.to_le_bytes()));
    assert_eq!(stdout(&out), expected);
}

#[test]
fn encode_rejects_an_unknown_field() {
    let out = spel(&["--idl", &token_idl(), "encode", "burn", "--amont", "1"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("--amont"), "{}", stderr(&out));
}

#[test]
fn inspect_decodes_data_as_the_state_type() {
    let data = format!(
        "01{}{}",
        "07".repeat(32),
        hex::encode(690u128.to_le_bytes())
    );
    let out = spel(&["--idl", &token_idl(), "inspect", "x", "--data", &data]);
    assert!(out.status.success(), "{}", stderr(&out));
    let value: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(value["Holding"]["balance"], "690");
}

#[test]
fn inspect_refuses_leftover_bytes() {
    let data = format!(
        "01{}{}00",
        "07".repeat(32),
        hex::encode(690u128.to_le_bytes())
    );
    let out = spel(&["--idl", &token_idl(), "inspect", "x", "--data", &data]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("remaining"), "{}", stderr(&out));
}

#[test]
fn a_version_one_idl_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let idl = dir.path().join("old.json");
    std::fs::write(&idl, r#"{"version":"0.1.0","name":"x","instructions":[]}"#).unwrap();
    let out = spel(&["--idl", idl.to_str().unwrap(), "idl"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("not supported"), "{}", stderr(&out));
}

/// An IDL whose message has fields named like global options (`--data`, `--program`).
fn colliding_idl(dir: &std::path::Path) -> String {
    let path = dir.join("registry.json");
    std::fs::write(
        &path,
        serde_json::json!({
            "version": "2",
            "name": "registry",
            "messages": [{"name": "SetData", "tag": 0, "fields": [
                {"name": "data", "type": {"vec": "u8"}},
                {"name": "program", "type": "account_id"}
            ]}],
            "types": []
        })
        .to_string(),
    )
    .unwrap();
    path.to_string_lossy().into_owned()
}

#[test]
fn a_field_named_like_a_global_option_needs_the_separator() {
    let dir = tempfile::tempdir().unwrap();
    let idl = colliding_idl(dir.path());
    let program = "cd".repeat(32);
    // Without `--`, `--data` would be the global (inspect's) option and the field missing.
    let out = spel(&[
        "--idl",
        &idl,
        "encode",
        "set-data",
        "--data",
        "255",
        "--program",
        &program,
    ]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("--data after the message is spel's global option"),
        "{}",
        stderr(&out)
    );
    // With it, both are the message's.
    let out = spel(&[
        "--idl",
        &idl,
        "encode",
        "--",
        "set-data",
        "--data",
        "255",
        "--program",
        &program,
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), format!("0001000000ff{program}"));
}

#[test]
fn send_refuses_a_global_option_that_shadows_a_field() {
    let dir = tempfile::tempdir().unwrap();
    let idl = colliding_idl(dir.path());
    let root = format!("{}@{}", "ab".repeat(32), "cd".repeat(32));
    let other = "ef".repeat(32);
    // `--program` after the message would silently change the root's program.
    let out = spel(&[
        "--idl",
        &idl,
        "send",
        "--root",
        &root,
        "--dry-run",
        "set-data",
        "--data",
        "255",
        "--program",
        &other,
    ]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("Put `--` before the message name"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn a_global_option_after_the_message_still_works_when_no_field_has_its_name() {
    let to = "ab".repeat(32);
    let out = spel(&[
        "--idl",
        &token_idl(),
        "encode",
        "transfer",
        "--to",
        &to,
        "--amount",
        "300",
        "--fee-payer",
        &to,
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
}

#[test]
fn encode_takes_u16_and_signed_vec_fields() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ints.json");
    std::fs::write(
        &path,
        serde_json::json!({
            "version": "2",
            "name": "ints",
            "messages": [{"name": "Set", "tag": 0, "fields": [
                {"name": "port", "type": "u16"},
                {"name": "deltas", "type": {"vec": "i64"}}
            ]}],
            "types": []
        })
        .to_string(),
    )
    .unwrap();
    let idl = path.to_string_lossy();
    let out = spel(&[
        "--idl", &idl, "encode", "set", "--port", "513", "--deltas", "-1,2",
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    let expected = format!(
        "000102{}{}{}",
        hex::encode(2u32.to_le_bytes()),
        hex::encode((-1i64).to_le_bytes()),
        hex::encode(2i64.to_le_bytes())
    );
    assert_eq!(stdout(&out), expected);
    // A bad element is named, not dropped.
    let out = spel(&[
        "--idl", &idl, "encode", "set", "--port", "1", "--deltas", "1,x",
    ]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("Element [1]"), "{}", stderr(&out));
}

#[test]
fn program_id_fails_on_a_file_that_isnt_a_program() {
    let out = spel(&["program-id", &token_idl()]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("failed to load as program"),
        "{}",
        stderr(&out)
    );
    let out = spel(&["program-id", "/nonexistent/program.bin"]);
    assert_eq!(out.status.code(), Some(1));
}

#[test]
fn a_repeated_flag_for_a_one_value_field_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("group.json");
    std::fs::write(
        &path,
        serde_json::json!({
            "version": "2",
            "name": "group",
            "messages": [{"name": "Set", "tag": 0, "fields": [
                {"name": "members", "type": {"vec": "account_id"}}
            ]}],
            "types": []
        })
        .to_string(),
    )
    .unwrap();
    let idl = path.to_string_lossy();
    let (a, b) = ("ab".repeat(32), "cd".repeat(32));
    // Keeping only the last would send a one-member list.
    let out = spel(&[
        "--idl",
        &idl,
        "encode",
        "set",
        "--members",
        &a,
        "--members",
        &b,
    ]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("given 2 times"), "{}", stderr(&out));
    assert!(stderr(&out).contains("comma-separate"), "{}", stderr(&out));
    let both = format!("{a},{b}");
    let out = spel(&["--idl", &idl, "encode", "set", "--members", &both]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), format!("0002000000{a}{b}"));
}
