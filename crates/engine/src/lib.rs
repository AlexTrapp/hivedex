pub mod executor;
pub mod state;
pub mod store;

pub use executor::*;
pub use state::*;

#[cfg(test)]
mod tests {
    use super::*;
    use hivedex_protocol::*;
    use tempfile::tempdir;

    fn mk_block(block_num: u64, txs: Vec<HiveTransaction>) -> HiveBlock {
        let prev = block_num.saturating_sub(1);
        HiveBlock {
            block_num,
            block_id: format!("{block_num:040x}"),
            previous: format!("{prev:040x}"),
            timestamp: format!("2026-12-15T06:00:{:02}", (block_num % 60)),
            witness: "w1".into(),
            transactions: txs,
        }
    }

    fn cj(sender: &str, json: serde_json::Value) -> HiveOperation {
        HiveOperation::CustomJson(CustomJsonOp {
            id: PROTOCOL_ID.into(),
            required_auths: vec![sender.into()],
            required_posting_auths: vec![],
            json: json.to_string(),
        })
    }

    fn cj_posting(sender: &str, json: serde_json::Value) -> HiveOperation {
        HiveOperation::CustomJson(CustomJsonOp {
            id: PROTOCOL_ID.into(),
            required_auths: vec![],
            required_posting_auths: vec![sender.into()],
            json: json.to_string(),
        })
    }

    fn l1_hive(from: &str, to: &str, amount_raw: u128, memo: &str) -> HiveOperation {
        HiveOperation::Transfer(L1TransferOp {
            from: from.into(),
            to: to.into(),
            amount_raw,
            asset: L1Asset::Hive,
            memo: memo.into(),
        })
    }

    #[test]
    fn full_zero_custody_lifecycle_orders_intents_candles_staking_and_determinism() {
        let d1 = tempdir().unwrap();
        let d2 = tempdir().unwrap();
        let e1 = Engine::open_with_config(d1.path().join("a.redb"), 1_000, EngineConfig { history_days: 0 }).unwrap();
        let e2 = Engine::open_with_config(d2.path().join("b.redb"), 1_000, EngineConfig { history_days: 7 }).unwrap();

        // Block 1000: Reserve + Create HONEYPOT + Post HIVE Sell Order
        let b1000 = mk_block(
            1_000,
            vec![HiveTransaction {
                tx_id: "tx1".into(),
                operations: vec![
                    l1_hive("alice", TOKEN_CREATE_FEE_ACCOUNT, SYMBOL_RESERVE_HIVE_RAW, "hivedex:reserve:HONEYPOT"),
                    cj("alice", serde_json::json!({
                        "op": "token.create",
                        "symbol": "HONEYPOT",
                        "precision": 3,
                        "max_supply": "1000000000",
                        "initial_supply": "500000000",
                        "mintable": true,
                        "unstake_cooldown_blocks": 1200
                    })),
                    // Sell 100,000.000 HONEYPOT for 100.000 HIVE (0.001 HIVE each)
                    cj("alice", serde_json::json!({
                        "op": "order.create",
                        "token": "HONEYPOT",
                        "sell_amount": "100000000",
                        "want_hive": "100000",
                        "expiry_block": 5000
                    })),
                    cj("alice", serde_json::json!({
                        "op": "token.stake",
                        "symbol": "HONEYPOT",
                        "amount": "50000000"
                    })),
                ],
            }],
        );
        e1.apply_block(&b1000).unwrap();
        e2.apply_block(&b1000).unwrap();

        // Block 1001: Bob claims 10.000 HIVE of Alice's order (lock fee 0.010 HIVE -> @hive-swap-fees)
        let b1001 = mk_block(
            1_001,
            vec![HiveTransaction {
                tx_id: "tx2".into(),
                operations: vec![l1_hive(
                    "bob",
                    CLAIM_FEE_ACCOUNT,
                    10,
                    "hivedex:claim:1:10000:hive-swap-fees",
                )],
            }],
        );
        e1.apply_block(&b1001).unwrap();
        e2.apply_block(&b1001).unwrap();

        // Block 1002: Bob sends 10.000 native L1 HIVE directly to Alice -> unlocks 10,000 HONEYPOT (minus 0.25% referrer fee)
        let b1002 = mk_block(
            1_002,
            vec![HiveTransaction {
                tx_id: "tx3".into(),
                operations: vec![l1_hive("bob", "alice", 10_000, "hivedex:fill:1")],
            }],
        );
        e1.apply_block(&b1002).unwrap();
        e2.apply_block(&b1002).unwrap();

        // Bob received 99.75% of 10,000,000 raw = 9,975,000; hive-swap-fees received 25,000
        assert_eq!(e1.get_balance("bob", "HONEYPOT").unwrap(), 9_975_000);
        assert_eq!(e1.get_balance("hive-swap-fees", "HONEYPOT").unwrap(), 25_000);

        // Block 1003: Bob broadcasts a 1-click Sell Intent to solver @mmbot for 4,000 HONEYPOT -> >= 3.800 HIVE
        let b1003 = mk_block(
            1_003,
            vec![HiveTransaction {
                tx_id: "tx4".into(),
                operations: vec![
                    cj_posting("mmbot", serde_json::json!({
                        "op": "solver.announce",
                        "url": "https://mm.example.com",
                        "tokens": ["HONEYPOT"],
                        "label": "Community MM",
                        "spread_bps": 100
                    })),
                    cj("bob", serde_json::json!({
                        "op": "intent.sell",
                        "token": "HONEYPOT",
                        "sell_amount": "4000000",
                        "min_hive": "3800",
                        "solver": "mmbot",
                        "expiry_block": 1025,
                        "fee_to": "hive-swap-fees"
                    })),
                ],
            }],
        );
        e1.apply_block(&b1003).unwrap();
        e2.apply_block(&b1003).unwrap();
        assert_eq!(e1.get_balance("bob", "HONEYPOT").unwrap(), 5_975_000);
        assert_eq!(e1.list_solvers(Some("HONEYPOT")).unwrap().len(), 1);

        // Block 1004: Wrong solver (@mallory) tries to fill -> ignored/rejected; @mmbot pays 3.900 HIVE -> succeeds!
        let b1004 = mk_block(
            1_004,
            vec![
                HiveTransaction {
                    tx_id: "tx5_bad".into(),
                    operations: vec![l1_hive("mallory", "bob", 3_900, "hivedex:fill_intent:1")],
                },
                HiveTransaction {
                    tx_id: "tx5_ok".into(),
                    operations: vec![l1_hive("mmbot", "bob", 3_900, "hivedex:fill_intent:1")],
                },
            ],
        );
        e1.apply_block(&b1004).unwrap();
        e2.apply_block(&b1004).unwrap();

        // mmbot receives 99.75% of 4,000,000 = 3,990,000; hive-swap-fees receives +10,000 = 35,000
        assert_eq!(e1.get_balance("mmbot", "HONEYPOT").unwrap(), 3_990_000);
        assert_eq!(e1.get_balance("hive-swap-fees", "HONEYPOT").unwrap(), 35_000);

        // Native HIVE market candles & summary recorded automatically from both order fill + intent fill!
        let candles = e1.list_market_candles("HONEYPOT", CandleInterval::H1, 10).unwrap();
        assert_eq!(candles.len(), 1);
        assert_eq!(candles[0].trades, 2);
        assert_eq!(candles[0].volume_hive, 13_900);

        let markets = e1.list_markets().unwrap();
        assert_eq!(markets.len(), 1);
        assert_eq!(markets[0].symbol, "HONEYPOT");
        assert_eq!(markets[0].total_trades, 2);
        assert_eq!(markets[0].total_volume_hive, 13_900);

        // Archive vs Light node consensus parity!
        assert_eq!(e1.status().unwrap().state_root, e2.status().unwrap().state_root);
    }

    #[test]
    fn intent_auto_refunds_on_expiry_if_solver_flakes() {
        let d = tempdir().unwrap();
        let e = Engine::open(d.path().join("exp.redb"), 100).unwrap();

        e.apply_block(&mk_block(
            100,
            vec![HiveTransaction {
                tx_id: "t1".into(),
                operations: vec![
                    l1_hive("alice", TOKEN_CREATE_FEE_ACCOUNT, SYMBOL_RESERVE_HIVE_RAW, "hivedex:reserve:BEE"),
                    cj("alice", serde_json::json!({
                        "op": "token.create",
                        "symbol": "BEE",
                        "precision": 3,
                        "max_supply": "1000000",
                        "initial_supply": "1000000",
                        "mintable": false
                    })),
                    cj("alice", serde_json::json!({
                        "op": "intent.sell",
                        "token": "BEE",
                        "sell_amount": "500000",
                        "min_hive": "1000",
                        "solver": "flakybot",
                        "expiry_block": 105
                    })),
                ],
            }],
        ))
        .unwrap();
        assert_eq!(e.get_balance("alice", "BEE").unwrap(), 500_000);

        for b in 101..=105 {
            e.apply_block(&mk_block(b, vec![])).unwrap();
        }
        // Full 500,000 refunded automatically at expiry block 105!
        assert_eq!(e.get_balance("alice", "BEE").unwrap(), 1_000_000);
        assert_eq!(
            e.list_intents(Some("BEE"), Some("alice"), None, Some(IntentStatus::Expired), 10)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn per_market_order_cap_allows_multi_token_ladders() {
        let d = tempdir().unwrap();
        let e = Engine::open(d.path().join("caps.redb"), 100).unwrap();

        // Create TOKA and TOKB
        e.apply_block(&mk_block(
            100,
            vec![HiveTransaction {
                tx_id: "t1".into(),
                operations: vec![
                    l1_hive("alice", TOKEN_CREATE_FEE_ACCOUNT, SYMBOL_RESERVE_HIVE_RAW, "hivedex:reserve:TOKA"),
                    cj("alice", serde_json::json!({
                        "op": "token.create", "symbol": "TOKA", "precision": 3,
                        "max_supply": "100000000", "initial_supply": "100000000", "mintable": false
                    })),
                    l1_hive("alice", TOKEN_CREATE_FEE_ACCOUNT, SYMBOL_RESERVE_HIVE_RAW, "hivedex:reserve:TOKB"),
                    cj("alice", serde_json::json!({
                        "op": "token.create", "symbol": "TOKB", "precision": 3,
                        "max_supply": "100000000", "initial_supply": "100000000", "mintable": false
                    })),
                ],
            }],
        ))
        .unwrap();

        // Open 25 orders in TOKA (all succeed) + 26th in TOKA (rejected!) + 10 orders in TOKB (all succeed!)
        let mut ops = Vec::new();
        for _ in 0..26 {
            ops.push(cj("alice", serde_json::json!({
                "op": "order.create", "token": "TOKA",
                "sell_amount": "1000", "want_hive": "1000", "expiry_block": 500
            })));
        }
        for _ in 0..10 {
            ops.push(cj("alice", serde_json::json!({
                "op": "order.create", "token": "TOKB",
                "sell_amount": "1000", "want_hive": "1000", "expiry_block": 500
            })));
        }
        e.apply_block(&mk_block(
            101,
            vec![HiveTransaction { tx_id: "t2".into(), operations: ops }],
        ))
        .unwrap();

        let toka_orders = e.list_orders(Some("TOKA"), Some(OrderStatus::Open), 100).unwrap();
        let tokb_orders = e.list_orders(Some("TOKB"), Some(OrderStatus::Open), 100).unwrap();
        assert_eq!(toka_orders.len(), 25); // capped at 25 per (account, token)
        assert_eq!(tokb_orders.len(), 10); // independent per-market quota works!
    }
}
