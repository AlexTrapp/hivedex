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

    #[test]
    fn fair_launch_curve_creation_immutability_claim_expiry_and_fills() {
        let d = tempdir().unwrap();
        let e = Engine::open(d.path().join("fl.redb"), 500).unwrap();

        // Block 500: Invalid fair launches rejected (>20% creator alloc, mintable=true), valid 0% fair launch JIMMY succeeds
        e.apply_block(&mk_block(
            500,
            vec![HiveTransaction {
                tx_id: "tx_fl_init".into(),
                operations: vec![
                    l1_hive("alice", TOKEN_CREATE_FEE_ACCOUNT, SYMBOL_RESERVE_HIVE_RAW, "hivedex:reserve:BADMINT"),
                    cj("alice", serde_json::json!({
                        "op": "token.create", "symbol": "BADMINT", "precision": 3,
                        "max_supply": "100000000", "initial_supply": "0", "mintable": true,
                        "fair_launch": { "rungs": 10, "first_rung_hive": "10000", "last_rung_hive": "100000", "curve_shape": "convex" }
                    })),
                    l1_hive("alice", TOKEN_CREATE_FEE_ACCOUNT, SYMBOL_RESERVE_HIVE_RAW, "hivedex:reserve:BADALLOC"),
                    cj("alice", serde_json::json!({
                        "op": "token.create", "symbol": "BADALLOC", "precision": 3,
                        "max_supply": "100000000", "initial_supply": "25000000", "mintable": false,
                        "fair_launch": { "rungs": 10, "first_rung_hive": "10000", "last_rung_hive": "100000", "curve_shape": "convex" }
                    })),
                    // Valid 100% fair launch JIMMY (21M supply, 8 decimals, 0% creator, 20 convex rungs)
                    l1_hive("alice", TOKEN_CREATE_FEE_ACCOUNT, SYMBOL_RESERVE_HIVE_RAW, "hivedex:reserve:JIMMY"),
                    cj("alice", serde_json::json!({
                        "op": "token.create", "symbol": "JIMMY", "precision": 8,
                        "max_supply": "2100000000000000", "initial_supply": "0", "mintable": false,
                        "unstake_cooldown_blocks": 201600,
                        "fair_launch": { "rungs": 20, "first_rung_hive": "25000", "last_rung_hive": "250000", "curve_shape": "convex" }
                    })),
                    // Valid 10% creator split fair launch (10 linear rungs)
                    l1_hive("alice", TOKEN_CREATE_FEE_ACCOUNT, SYMBOL_RESERVE_HIVE_RAW, "hivedex:reserve:SPLIT"),
                    cj("alice", serde_json::json!({
                        "op": "token.create", "symbol": "SPLIT", "precision": 3,
                        "max_supply": "1000000000", "initial_supply": "100000000", "mintable": false,
                        "fair_launch": { "rungs": 10, "first_rung_hive": "10000", "last_rung_hive": "100000", "curve_shape": "linear" }
                    })),
                ],
            }],
        ))
        .unwrap();

        assert!(e.get_token("BADMINT").unwrap().is_none());
        assert!(e.get_token("BADALLOC").unwrap().is_none());

        let jimmy = e.get_token("JIMMY").unwrap().unwrap();
        assert_eq!(jimmy.supply, 2_100_000_000_000_000);
        assert!(!jimmy.mintable);
        assert_eq!(e.get_balance("alice", "JIMMY").unwrap(), 0);
        let jfl = jimmy.fair_launch.as_ref().unwrap();
        assert_eq!(jfl.proceeds_to, FAIR_LAUNCH_PROCEEDS_ACCOUNT);
        assert_eq!(jfl.rungs, 20);
        assert_eq!(jfl.creator_alloc, 0);
        assert_eq!(jfl.curve_supply, 2_100_000_000_000_000);
        assert_eq!(jfl.first_order_id, 1);
        assert_eq!(jfl.last_order_id, 20);

        let split = e.get_token("SPLIT").unwrap().unwrap();
        assert_eq!(e.get_balance("alice", "SPLIT").unwrap(), 100_000_000);
        assert_eq!(split.fair_launch.as_ref().unwrap().curve_supply, 900_000_000);

        let jimmy_orders = e.list_orders(Some("JIMMY"), Some(OrderStatus::Open), 50).unwrap();
        assert_eq!(jimmy_orders.len(), 20);
        assert!(jimmy_orders.iter().all(|o| o.is_launch_curve && o.expiry_block == 0 && o.seller == FAIR_LAUNCH_PROCEEDS_ACCOUNT));

        // Block 501: Even @hive-swap.com CANNOT cancel an immutable curve rung; Bob claims 10 HIVE on rung 1 (order 1)
        e.apply_block(&mk_block(
            501,
            vec![HiveTransaction {
                tx_id: "tx_fl_cancel_and_claim".into(),
                operations: vec![
                    cj(FAIR_LAUNCH_PROCEEDS_ACCOUNT, serde_json::json!({ "op": "order.cancel", "order_id": 1 })),
                    l1_hive("bob", CLAIM_FEE_ACCOUNT, 10, "hivedex:claim:1:10000"),
                ],
            }],
        ))
        .unwrap();
        let ord1 = e.list_orders(Some("JIMMY"), Some(OrderStatus::Open), 50).unwrap().into_iter().find(|o| o.order_id == 1).unwrap();
        assert_eq!(ord1.status, OrderStatus::Open);
        assert_eq!(ord1.sell_claimed, 42_000_000_000_000); // 10/25 of 1,050,000 JIMMY = 420,000 JIMMY

        // Expire Bob's unpaid claim after 60 blocks -> tokens return to sell_available, NEVER to @hive-swap.com!
        for b in 502..=561 {
            e.apply_block(&mk_block(b, vec![])).unwrap();
        }
        assert_eq!(e.get_balance(FAIR_LAUNCH_PROCEEDS_ACCOUNT, "JIMMY").unwrap(), 0);
        let ord1_after = e.list_orders(Some("JIMMY"), Some(OrderStatus::Open), 50).unwrap().into_iter().find(|o| o.order_id == 1).unwrap();
        assert_eq!(ord1_after.sell_available, ord1_after.sell_total);
        assert_eq!(ord1_after.sell_claimed, 0);

        // Block 562 & 563: Carol claims & fills the entire first rung (25.000 HIVE -> @hive-swap.com)
        e.apply_block(&mk_block(
            562,
            vec![HiveTransaction {
                tx_id: "tx_carol_claim".into(),
                operations: vec![l1_hive("carol", CLAIM_FEE_ACCOUNT, 25, "hivedex:claim:1:25000")],
            }],
        ))
        .unwrap();
        e.apply_block(&mk_block(
            563,
            vec![HiveTransaction {
                tx_id: "tx_carol_fill".into(),
                operations: vec![l1_hive("carol", FAIR_LAUNCH_PROCEEDS_ACCOUNT, 25_000, "hivedex:fill:2")],
            }],
        ))
        .unwrap();

        assert_eq!(e.get_balance("carol", "JIMMY").unwrap(), 105_000_000_000_000); // 1,050,000 JIMMY
        let jimmy_after = e.get_token("JIMMY").unwrap().unwrap();
        let jfl_after = jimmy_after.fair_launch.unwrap();
        assert_eq!(jfl_after.curve_sold, 105_000_000_000_000);
        assert_eq!(jfl_after.hive_raised, 25_000);
        assert_eq!(e.list_orders(Some("JIMMY"), Some(OrderStatus::Open), 50).unwrap().len(), 19);
    }
}
