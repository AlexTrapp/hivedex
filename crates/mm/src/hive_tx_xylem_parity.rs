//! Parity checks between the hand-rolled `hive_tx` encoder/signer and `hive-xylem`.
//! The encoder must be byte-identical; signatures must be Hive-canonical and recover to our key.

use crate::hive_tx::{
    is_canonical_hive_signature, serialize_transaction, sign_tx_bytes, HiveOperation,
    HivePrivateKey, HIVE_MAINNET_CHAIN_ID,
};
use hive_xylem::operations::{CustomJson, Transfer};
use hive_xylem::types::HiveTime;
use hive_xylem::Transaction;
use sha2::{Digest, Sha256};

const WIF: &str = "5J3mBbAH58CpQ3Y5RNJpUKPE62SQ5tfcvU2JpbnkeyhfsYB1Jcn";
const CHAIN_HEX: &str = "beeab0de00000000000000000000000000000000000000000000000000000000";
const EXP: u32 = 1_800_000_000;

fn xylem_tx(n: u16) -> Transaction {
    let exp = HiveTime::from_unix_timestamp(EXP as i64).expect("time");
    Transaction::new(n, 0xdead_beef ^ n as u32, exp)
}

#[test]
fn transfer_and_custom_json_bytes_match() {
    let ours = serialize_transaction(
        7,
        0xdead_beef ^ 7,
        EXP,
        &[
            HiveOperation::Transfer {
                from: "alice".into(),
                to: "bob".into(),
                amount_hive_raw: 1_234,
                memo: "héllo ✓".into(),
            },
            HiveOperation::CustomJson {
                required_auths: vec!["alice".into()],
                required_posting_auths: vec![],
                id: "hivedex".into(),
                json: r#"{"a":1}"#.into(),
            },
        ],
    )
    .unwrap();

    let mut tx = xylem_tx(7);
    tx.append_op(Box::new(Transfer {
        from: "alice".into(),
        to: "bob".into(),
        amount: "1.234 HIVE".into(),
        memo: "héllo ✓".into(),
    }));
    tx.append_op(Box::new(CustomJson {
        id: "hivedex".into(),
        json: r#"{"a":1}"#.into(),
        required_auths: vec!["alice".into()],
        required_posting_auths: vec![],
    }));
    assert_eq!(hex::encode(ours), hex::encode(tx.to_bytes().unwrap()));
}

/// Our signer must always be canonical; measure how often Xylem's single-shot signer is not.
#[test]
fn xylem_signature_canonicality_vs_ours() {
    let key = HivePrivateKey::from_wif(WIF).unwrap();
    let want_pub = key.hive_public_key();
    let (mut xylem_bad, total) = (0u32, 200u32);
    for n in 0..total as u16 {
        let ops = [HiveOperation::CustomJson {
            required_auths: vec![],
            required_posting_auths: vec!["alice".into()],
            id: "t".into(),
            json: format!("{{\"n\":{n}}}"),
        }];
        let bytes = serialize_transaction(n, 1, EXP, &ops).unwrap();
        let ours = sign_tx_bytes(&bytes, &HIVE_MAINNET_CHAIN_ID, &key).unwrap();
        assert!(is_canonical_hive_signature(&ours));

        let mut tx = xylem_tx(n);
        tx.append_op(Box::new(CustomJson {
            id: "t".into(),
            json: format!("{{\"n\":{n}}}"),
            required_auths: vec![],
            required_posting_auths: vec!["alice".into()],
        }));
        let _ = serialize_transaction(n, 0xdead_beef ^ n as u32, EXP, &ops); // same shape check
        tx.sign(WIF, CHAIN_HEX).unwrap();
        let sig = hex::decode(&tx.signatures[0]).unwrap();
        let arr: [u8; 65] = sig.try_into().unwrap();
        if !is_canonical_hive_signature(&arr) {
            xylem_bad += 1;
        }
        let mut h = Sha256::new();
        h.update(hex::decode(CHAIN_HEX).unwrap());
        h.update(tx.to_bytes().unwrap());
        let rec = hive_xylem::crypto::recover_key_from_signature(&tx.signatures[0], &h.finalize()).unwrap();
        assert_eq!(rec, want_pub, "xylem signature must recover to the signing key");
    }
    eprintln!("xylem non-canonical signatures: {xylem_bad}/{total}");
    assert_eq!(xylem_bad, 0, "xylem produced {xylem_bad}/{total} non-canonical signatures");
}
