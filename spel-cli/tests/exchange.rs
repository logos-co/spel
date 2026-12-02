//! The exported-transaction file of `send --export`, `spel sign` and `spel submit`: its two rounds
//! (every signer's next key, then every signature), what it accepts and what it refuses, without
//! a sequencer.

// Test helpers outside #[test] functions: clippy.toml's allow-*-in-tests covers only the tests.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic_in_result_fn
)]

use std::collections::BTreeMap;

use lee::public_transaction::Message;
use lee::signature::{key_state, public_account_id, PublicAccountSecret, Signer};
use lee::{AccountId, Authority, FeeDeclaration};
use lee_core::account::{Actor, Nonce};
use lee_core::signing_key::{KeyType, SigningKeyState};
use spel::exchange::{
    add_next_key, next_keys, sign, unsigned, verify, without_next_key, Rows, TxFile, Witness,
    VERSION,
};

/// The zone the signatures bind (a chain's `getZoneId`).
const ZONE: [u8; 32] = [9; 32];
const ALICE_NONCE: Nonce = Nonce(3);
const PAYER_NONCE: Nonce = Nonce(7);

fn secret(byte: u8) -> PublicAccountSecret {
    PublicAccountSecret::new([byte; 32])
}

/// An increment of alice's counter, signed by alice and paid by `payer`.
fn message(alice: &PublicAccountSecret, payer: &PublicAccountSecret, amount: u8) -> Message {
    let (alice, payer) = (public_account_id(alice), public_account_id(payer));
    let root = Actor::new(alice, AccountId::new([9; 32]));
    Message::new(
        root,
        vec![0, amount, 0, 0, 0, 0, 0, 0, 0],
        [(root, Authority::Signer)],
        BTreeMap::from([(alice, ALICE_NONCE), (payer, PAYER_NONCE)]),
        Some(FeeDeclaration::new(payer, 1000, 0, 5000)),
        Vec::new(),
    )
}

fn signer(secret: &PublicAccountSecret, nonce: Nonce) -> Signer {
    Signer::new(secret, nonce, KeyType::Schnorr, KeyType::Schnorr)
}

/// The key the chain holds for a signer at its nonce: the one it signs with.
fn stored(
    alice: &PublicAccountSecret,
    payer: &PublicAccountSecret,
) -> impl Fn(AccountId) -> Option<SigningKeyState> {
    let keys = BTreeMap::from([
        (
            public_account_id(alice),
            key_state(alice, KeyType::Schnorr, ALICE_NONCE),
        ),
        (
            public_account_id(payer),
            key_state(payer, KeyType::Schnorr, PAYER_NONCE),
        ),
    ]);
    move |account| keys.get(&account).copied()
}

/// The two-wallet flow: the payer's wallet exports with its next key, alice's adds hers and
/// signs, the payer's signs.
fn signed(alice: &PublicAccountSecret, payer: &PublicAccountSecret, message: &Message) -> TxFile {
    let (alice, payer) = (signer(alice, ALICE_NONCE), signer(payer, PAYER_NONCE));
    let mut rows = Rows::new();
    add_next_key(&mut rows, &payer);
    assert!(next_keys(message, &rows).is_none());
    add_next_key(&mut rows, &alice);
    sign(message, &ZONE, &mut rows, [&alice]).unwrap();
    sign(message, &ZONE, &mut rows, [&payer]).unwrap();
    let mut file = TxFile::new(message, &ZONE, "increment".into());
    file.set_rows(&rows);
    file
}

fn save_and_load(file: &TxFile) -> Result<TxFile, String> {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let path = dir.path().join("tx.json");
    let path = path.to_str().ok_or("the temporary path isn't UTF-8")?;
    file.save(path)?;
    TxFile::load(path)
}

#[test]
fn a_file_without_rows_is_no_transaction() {
    let (alice, payer) = (secret(1), secret(2));
    let message = message(&alice, &payer, 4);
    let file = TxFile::new(&message, &ZONE, "increment".into());
    assert_eq!(file.version, VERSION);
    assert_eq!(file.message().unwrap(), message);
    let rows = file.rows(&message).unwrap();
    assert_eq!(without_next_key(&message, &rows).len(), 2);
    assert_eq!(unsigned(&message, &rows).len(), 2);
    let error = file.transaction().unwrap_err();
    assert!(error.contains("not signed by"), "{error}");
}

#[test]
fn no_signer_signs_before_every_next_key_is_in() {
    let (alice, payer) = (secret(1), secret(2));
    let message = message(&alice, &payer, 4);
    let payer = signer(&payer, PAYER_NONCE);
    let mut rows = Rows::new();
    add_next_key(&mut rows, &payer);
    let error = sign(&message, &ZONE, &mut rows, [&payer]).unwrap_err();
    assert!(error.contains("every signer's next key"), "{error}");

    // A file that says otherwise is refused.
    rows.get_mut(&payer.account_id()).unwrap().auth_data = Some(vec![1; 64]);
    let mut file = TxFile::new(&message, &ZONE, String::new());
    file.set_rows(&rows);
    let error = file.rows(&message).unwrap_err();
    assert!(
        error.contains("signed before every signer's next key"),
        "{error}"
    );
}

#[test]
fn a_file_every_signer_signed_is_the_transaction_lez_authenticates() {
    let (alice, payer) = (secret(1), secret(2));
    let message = message(&alice, &payer, 4);
    let file = save_and_load(&signed(&alice, &payer, &message)).unwrap();
    let rows = file.rows(&message).unwrap();
    assert!(unsigned(&message, &rows).is_empty());
    verify(&message, &ZONE, &rows, stored(&alice, &payer)).unwrap();

    let tx = file.transaction().unwrap();
    assert_eq!(tx.message(), &message);
    // Its entries rotate to the keys the wallet's own signing gives, with both signers at once
    // (the signatures themselves are randomized).
    let both = lee::public_transaction::WitnessSet::sign(
        &message,
        &ZONE,
        &[signer(&alice, ALICE_NONCE), signer(&payer, PAYER_NONCE)],
    );
    let next = |entries: &[lee::public_transaction::WitnessEntry]| {
        entries.iter().map(|entry| entry.next).collect::<Vec<_>>()
    };
    assert_eq!(next(tx.witness_set().entries()), next(both.entries()));
}

#[test]
fn a_signature_for_another_zone_does_not_verify() {
    let (alice, payer) = (secret(1), secret(2));
    let message = message(&alice, &payer, 4);
    let file = signed(&alice, &payer, &message);
    let rows = file.rows(&message).unwrap();
    let error = verify(&message, &[8; 32], &rows, stored(&alice, &payer)).unwrap_err();
    assert!(error.contains("doesn't verify"), "{error}");
}

#[test]
fn the_file_keeps_its_zone() {
    let (alice, payer) = (secret(1), secret(2));
    let file = save_and_load(&signed(&alice, &payer, &message(&alice, &payer, 4))).unwrap();
    assert_eq!(file.zone().unwrap(), ZONE);
}

#[test]
fn a_signature_over_another_message_does_not_verify() {
    let (alice, payer) = (secret(1), secret(2));
    let mut file = signed(&alice, &payer, &message(&alice, &payer, 4));
    let other = message(&alice, &payer, 5);
    file.message = TxFile::new(&other, &ZONE, String::new()).message;
    let rows = file.rows(&other).unwrap();
    let error = verify(&other, &ZONE, &rows, stored(&alice, &payer)).unwrap_err();
    assert!(error.contains("doesn't verify"), "{error}");
}

#[test]
fn a_signature_under_a_rotated_key_does_not_verify() {
    let (alice, payer) = (secret(1), secret(2));
    let message = message(&alice, &payer, 4);
    let file = signed(&alice, &payer, &message);
    let rows = file.rows(&message).unwrap();
    // The chain holds alice's key at the next nonce: her nonce moved since.
    let alice_id = public_account_id(&alice);
    let moved = |account| {
        (account == alice_id)
            .then(|| key_state(&alice, KeyType::Schnorr, Nonce(4)))
            .or_else(|| stored(&alice, &payer)(account))
    };
    let error = verify(&message, &ZONE, &rows, moved).unwrap_err();
    assert!(error.contains(&alice_id.to_string()), "{error}");
}

#[test]
fn a_first_signature_carries_the_initial_key() {
    // A fresh account (nonce 0) has no key on chain: its row carries its initial key.
    let (alice, payer) = (secret(1), secret(2));
    let (alice_id, payer_id) = (public_account_id(&alice), public_account_id(&payer));
    let root = Actor::new(alice_id, AccountId::new([9; 32]));
    let message = Message::new(
        root,
        vec![0],
        [(root, Authority::Signer)],
        BTreeMap::from([(alice_id, Nonce(0)), (payer_id, PAYER_NONCE)]),
        Some(FeeDeclaration::new(payer_id, 1000, 0, 5000)),
        Vec::new(),
    );
    let (alice_signer, payer_signer) = (signer(&alice, Nonce(0)), signer(&payer, PAYER_NONCE));
    let mut rows = Rows::new();
    add_next_key(&mut rows, &alice_signer);
    add_next_key(&mut rows, &payer_signer);
    sign(&message, &ZONE, &mut rows, [&alice_signer, &payer_signer]).unwrap();
    let payer_key = key_state(&payer, KeyType::Schnorr, PAYER_NONCE);
    verify(&message, &ZONE, &rows, |account| {
        (account == payer_id).then_some(payer_key)
    })
    .unwrap();
}

#[test]
fn a_next_key_that_is_not_the_signers_is_refused_at_signing() {
    let (alice, payer) = (secret(1), secret(2));
    let message = message(&alice, &payer, 4);
    let (alice_signer, payer_signer) = (signer(&alice, ALICE_NONCE), signer(&payer, PAYER_NONCE));
    let mut rows = Rows::new();
    add_next_key(&mut rows, &payer_signer);
    // alice's row holds someone else's next key.
    add_next_key(&mut rows, &alice_signer);
    rows.get_mut(&alice_signer.account_id()).unwrap().next = payer_signer.next();
    let error = sign(&message, &ZONE, &mut rows, [&alice_signer]).unwrap_err();
    assert!(
        error.contains("isn't the one its key rotates to"),
        "{error}"
    );
}

#[test]
fn another_version_is_refused() {
    let (alice, payer) = (secret(1), secret(2));
    let mut file = TxFile::new(&message(&alice, &payer, 4), &ZONE, String::new());
    file.version = 2;
    let error = save_and_load(&file).unwrap_err();
    assert!(error.contains("format version 2"), "{error}");
}

#[test]
fn a_row_of_a_non_signer_is_refused() {
    let (alice, payer) = (secret(1), secret(2));
    let message = message(&alice, &payer, 4);
    let mut file = signed(&alice, &payer, &message);
    file.witnesses[0].account = public_account_id(&secret(3)).to_string();
    let error = file.rows(&message).unwrap_err();
    assert!(error.contains("isn't a signer"), "{error}");
}

#[test]
fn a_repeated_or_reordered_row_is_refused() {
    let (alice, payer) = (secret(1), secret(2));
    let message = message(&alice, &payer, 4);
    let mut file = signed(&alice, &payer, &message);
    file.witnesses.reverse();
    let error = file.rows(&message).unwrap_err();
    assert!(error.contains("out of order or repeated"), "{error}");

    let first: Witness = file.witnesses[1].clone();
    file.witnesses = vec![first.clone(), first];
    let error = file.rows(&message).unwrap_err();
    assert!(error.contains("out of order or repeated"), "{error}");
}

#[test]
fn a_malformed_next_key_is_refused() {
    let (alice, payer) = (secret(1), secret(2));
    let message = message(&alice, &payer, 4);
    let mut file = signed(&alice, &payer, &message);
    file.witnesses[0].next = "00".into();
    let error = file.rows(&message).unwrap_err();
    assert!(error.contains("next key"), "{error}");
}

#[test]
fn a_version_3_file_is_refused_by_its_version() {
    // LEZ v0.4.0-rc6's format: no zone.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tx.json");
    std::fs::write(
        &path,
        r#"{"version": 3, "summary": "", "message": "00", "witnesses": []}"#,
    )
    .unwrap();
    let error = TxFile::load(path.to_str().unwrap()).unwrap_err();
    assert!(error.contains("format version 3"), "{error}");
}

#[test]
fn a_message_that_is_not_canonically_encoded_is_refused() {
    let (alice, payer) = (secret(1), secret(2));
    let mut file = TxFile::new(&message(&alice, &payer, 4), &ZONE, String::new());
    file.message.push_str("00");
    assert!(file.message().is_err());
}

#[test]
fn a_malformed_signature_is_no_transaction() {
    let (alice, payer) = (secret(1), secret(2));
    let message = message(&alice, &payer, 4);
    let mut file = signed(&alice, &payer, &message);
    file.witnesses[0].auth_data = "00".into();
    let error = file.transaction().unwrap_err();
    assert!(error.contains("not a valid transaction"), "{error}");
}
