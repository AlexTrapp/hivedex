//! Wire-format golden vectors for `HiveOperation` -> Hive binary transaction bytes.
//!
//! The vectors were produced by the hand-rolled encoder this crate used before it moved to
//! `hive-xylem` (itself checked against `condenser_api.get_transaction_hex` on Hive mainnet), so
//! they pin the exact bytes that were being signed and broadcast. Any change here changes what the
//! market maker signs: treat a failure as a stop sign, not a snapshot to refresh.

use crate::hive_tx::{serialize_transaction, HiveOperation};

const EXP: u32 = 1_800_000_000;

#[test]
fn golden_transfer_custom_json() {
    let ops = vec![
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
    ];
    let bytes = serialize_transaction(0xffff, 0x0102_0304, EXP, &ops).unwrap();
    assert_eq!(hex::encode(bytes), "ffff0403020100d2496b020205616c69636503626f62d20400000000000003535445454d00000a68c3a96c6c6f20e29c93120105616c696365000768697665646578077b2261223a317d00");
}

#[test]
fn golden_limit_sell_hive_fok() {
    let ops = vec![HiveOperation::LimitOrderCreate {
        owner: "alice".into(),
        orderid: 4_000_000_001,
        amount_to_sell_raw: 12_345,
        sell_is_hbd: false,
        min_to_receive_raw: 3_210,
        receive_is_hbd: true,
        fill_or_kill: true,
        expiration_unix: EXP,
    }];
    let bytes = serialize_transaction(0xffff, 0x0102_0304, EXP, &ops).unwrap();
    assert_eq!(hex::encode(bytes), "ffff0403020100d2496b010505616c69636501286bee393000000000000003535445454d00008a0c00000000000003534244000000000100d2496b00");
}

#[test]
fn golden_limit_sell_hbd() {
    let ops = vec![HiveOperation::LimitOrderCreate {
        owner: "alice".into(),
        orderid: 7,
        amount_to_sell_raw: 12_345,
        sell_is_hbd: true,
        min_to_receive_raw: 3_210,
        receive_is_hbd: false,
        fill_or_kill: false,
        expiration_unix: EXP,
    }];
    let bytes = serialize_transaction(0xffff, 0x0102_0304, EXP, &ops).unwrap();
    assert_eq!(hex::encode(bytes), "ffff0403020100d2496b010505616c69636507000000393000000000000003534244000000008a0c00000000000003535445454d00000000d2496b00");
}

#[test]
fn golden_empty_memo_big_amount() {
    let ops = vec![HiveOperation::Transfer {
        from: "a".into(),
        to: "b".into(),
        amount_hive_raw: 9_007_199_254_740_993,
        memo: String::new(),
    }];
    let bytes = serialize_transaction(0xffff, 0x0102_0304, EXP, &ops).unwrap();
    assert_eq!(hex::encode(bytes), "ffff0403020100d2496b010201610162010000000000200003535445454d00000000");
}

#[test]
fn golden_custom_json_long() {
    let ops = vec![HiveOperation::CustomJson {
        required_auths: vec!["alice".into(), "bob".into()],
        required_posting_auths: vec!["carol".into()],
        id: "x".repeat(130),
        json: "j".repeat(300),
    }];
    let bytes = serialize_transaction(0xffff, 0x0102_0304, EXP, &ops).unwrap();
    assert_eq!(hex::encode(bytes), "ffff0403020100d2496b01120205616c69636503626f6201056361726f6c820178787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878ac026a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a6a00");
}

#[test]
fn amounts_that_overflow_i64_are_rejected_before_signing() {
    let op = HiveOperation::Transfer {
        from: "a".into(),
        to: "b".into(),
        amount_hive_raw: u128::from(i64::MAX as u64) + 1,
        memo: String::new(),
    };
    assert!(serialize_transaction(1, 2, EXP, &[op]).is_err());
}
