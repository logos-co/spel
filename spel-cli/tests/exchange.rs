//! The exported-transaction file of `send --export`, `spel sign` and `spel submit`: what it
//! accepts and what it refuses, without a sequencer.

// Test helpers outside #[test] functions: clippy.toml's allow-*-in-tests covers only the tests.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic_in_result_fn
)]

use std::collections::BTreeMap;

use lee::public_transaction::{Message, WitnessSet};
use lee::signature::{authenticate, key_state, public_account_id, PublicAccountSecret, Signer};
use lee::{AccountId, Authority, FeeDeclaration};
use lee_core::account::{Actor, Nonce};
use lee_core::signing_key::KeyType;
use spel::exchange::{missing, TxFile, Witness, VERSION};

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

/// `message` with witnesses for both signers.
fn signed(alice: &PublicAccountSecret, payer: &PublicAccountSecret, message: &Message) -> TxFile {
    let mut file = TxFile::new(message, "increment".into());
    let set = WitnessSet::sign(
        message,
        &[signer(payer, PAYER_NONCE), signer(alice, ALICE_NONCE)],
    );
    file.set_witnesses(message, &set);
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
fn a_file_without_witnesses_is_no_transaction() {
    let (alice, payer) = (secret(1), secret(2));
    let message = message(&alice, &payer, 4);
    let file = TxFile::new(&message, "increment".into());
    assert_eq!(file.version, VERSION);
    assert_eq!(file.message().unwrap(), message);
    let entries = file.entries(&message).unwrap();
    assert_eq!(missing(&message, &entries).len(), 2);
    let error = file.transaction().unwrap_err();
    assert!(error.contains("no witness for"), "{error}");
}

#[test]
fn a_file_signed_by_every_signer_is_the_transaction_lez_authenticates() {
    let (alice, payer) = (secret(1), secret(2));
    let message = message(&alice, &payer, 4);
    let file = save_and_load(&signed(&alice, &payer, &message)).unwrap();
    let entries = file.entries(&message).unwrap();
    assert!(missing(&message, &entries).is_empty());

    let tx = file.transaction().unwrap();
    assert_eq!(tx.message(), &message);
    // Each entry signs the message with every signer's next key, under its current key.
    let next_keys: Vec<_> = entries.values().map(|entry| entry.next).collect();
    let signed_bytes = message.message_with_keys(&next_keys);
    for (account, entry) in &entries {
        let (secret, nonce) = if *account == public_account_id(&alice) {
            (&alice, ALICE_NONCE)
        } else {
            (&payer, PAYER_NONCE)
        };
        let current = key_state(secret, KeyType::Schnorr, nonce);
        assert_eq!(
            authenticate(&current, &signed_bytes, &entry.auth_data, &entry.next),
            Ok(entry.next),
            "{account}"
        );
    }
}

#[test]
fn another_version_is_refused() {
    let (alice, payer) = (secret(1), secret(2));
    let mut file = TxFile::new(&message(&alice, &payer, 4), String::new());
    file.version = 2;
    let error = save_and_load(&file).unwrap_err();
    assert!(error.contains("format version 2"), "{error}");
}

#[test]
fn a_witness_of_a_non_signer_is_refused() {
    let (alice, payer) = (secret(1), secret(2));
    let message = message(&alice, &payer, 4);
    let mut file = signed(&alice, &payer, &message);
    file.witnesses[0].account = public_account_id(&secret(3)).to_string();
    let error = file.entries(&message).unwrap_err();
    assert!(error.contains("isn't a signer"), "{error}");
}

#[test]
fn a_repeated_or_reordered_witness_is_refused() {
    let (alice, payer) = (secret(1), secret(2));
    let message = message(&alice, &payer, 4);
    let mut file = signed(&alice, &payer, &message);
    file.witnesses.reverse();
    let error = file.entries(&message).unwrap_err();
    assert!(error.contains("out of order or repeated"), "{error}");

    let first: Witness = file.witnesses[1].clone();
    file.witnesses = vec![first.clone(), first];
    let error = file.entries(&message).unwrap_err();
    assert!(error.contains("out of order or repeated"), "{error}");
}

#[test]
fn a_malformed_next_key_is_refused() {
    let (alice, payer) = (secret(1), secret(2));
    let message = message(&alice, &payer, 4);
    let mut file = signed(&alice, &payer, &message);
    file.witnesses[0].next = "00".into();
    let error = file.entries(&message).unwrap_err();
    assert!(error.contains("next key"), "{error}");
}

#[test]
fn a_message_that_is_not_canonically_encoded_is_refused() {
    let (alice, payer) = (secret(1), secret(2));
    let mut file = TxFile::new(&message(&alice, &payer, 4), String::new());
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
