pub mod executor;
pub mod router;
pub mod state;
pub mod store;

pub use executor::*;
pub use router::*;
pub use state::*;

#[cfg(test)]
mod tests {
    use super::*;
    use hivedex_protocol::*;
    use tempfile::tempdir;

    fn mk_block(block_num: u64, witness: &str, txs: Vec<HiveTransaction>) -> HiveBlock {
        HiveBlock {
            block_num,
            block_id: format!("{block_num:040x}"),
            timestamp: "2026-12-14T18:00:00".into(),
            witness: witness.into(),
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

    fn l1_tr(from: &str, to: &str, amount_raw: u128, asset: L1Asset, memo: &str) -> HiveOperation {
        HiveOperation::Transfer(L1TransferOp {
            from: from.into(),
            to: to.into(),
            amount_raw,
            asset,
            memo: memo.into(),
        })
    }

    #[test]
    fn full_lifecycle_tokens_pools_orders_vaults_and_replay_determinism() {
        let dir1 = tempdir().unwrap();
        let dir2 = tempdir().unwrap();
        let e1 = Engine::open(dir1.path().join("db.redb"), 1_000).unwrap();
        let e2 = Engine::open(dir2.path().join("db.redb"), 1_000).unwrap();

        let blocks = vec![
            // Block 1000: reserve + create PIZZA (standard) and WHIVE (l1_backed) in batched txs!
            mk_block(
                1_000,
                "witness1",
                vec![
                    HiveTransaction {
                        tx_id: "tx1".into(),
                        operations: vec![
                            l1_tr("alice", "null", 50_000, L1Asset::Hive, "hivedex:reserve:PIZZA"),
                            cj(
                                "alice",
                                serde_json::json!({
                                    "op": "token.create",
                                    "symbol": "PIZZA",
                                    "precision": 3,
                                    "max_supply": "1000000000",
                                    "mintable": true,
                                    "mode": "standard"
                                }),
                            ),
                            cj(
                                "alice",
                                serde_json::json!({
                                    "op": "token.issue",
                                    "symbol": "PIZZA",
                                    "to": "alice",
                                    "amount": "500000"
                                }),
                            ),
                        ],
                    },
                    HiveTransaction {
                        tx_id: "tx2".into(),
                        operations: vec![
                            l1_tr("vaultops", "null", 50_000, L1Asset::Hive, "hivedex:reserve:WHIVE"),
                            cj(
                                "vaultops",
                                serde_json::json!({
                                    "op": "token.create",
                                    "symbol": "WHIVE",
                                    "precision": 3,
                                    "max_supply": "100000000000",
                                    "mintable": false,
                                    "mode": "l1_backed",
                                    "backing_asset": "HIVE",
                                    "vault_account": "hivevault",
                                    "withdraw_fee_bps": 10
                                }),
                            ),
                        ],
                    },
                ],
            ),
            // Block 1001: Alice pegs in 200.000 HIVE to hivevault -> auto-mints 200_000 WHIVE;
            // manual issue on WHIVE must fail; Alice creates PIZZA:WHIVE pool (50 bps).
            mk_block(
                1_001,
                "witness2",
                vec![
                    HiveTransaction {
                        tx_id: "tx3".into(),
                        operations: vec![
                            l1_tr("alice", "hivevault", 200_000, L1Asset::Hive, "hivedex:peg"),
                            cj(
                                "vaultops",
                                serde_json::json!({
                                    "op": "token.issue",
                                    "symbol": "WHIVE",
                                    "to": "vaultops",
                                    "amount": "999999"
                                }),
                            ),
                            cj(
                                "alice",
                                serde_json::json!({
                                    "op": "pool.create",
                                    "token_a": "PIZZA",
                                    "token_b": "WHIVE",
                                    "amount_a": "100000",
                                    "amount_b": "100000",
                                    "total_fee_bps": 50
                                }),
                            ),
                        ],
                    },
                ],
            ),
            // Block 1002: Bob pegs in 50_000 WHIVE, swaps 10_000 WHIVE -> PIZZA with fee_to="hive-swap-fees",
            // plus a failing slippage swap (must charge 0 fee!).
            mk_block(
                1_002,
                "witness1",
                vec![HiveTransaction {
                    tx_id: "tx4".into(),
                    operations: vec![
                        l1_tr("bob", "hivevault", 50_000, L1Asset::Hive, ""),
                        cj(
                            "bob",
                            serde_json::json!({
                                "op": "pool.swap",
                                "route": ["PIZZA:WHIVE"],
                                "token_in": "WHIVE",
                                "amount_in": "10000",
                                "min_out": "1",
                                "max_block": 1010,
                                "fee_to": "hive-swap-fees"
                            }),
                        ),
                        cj(
                            "bob",
                            serde_json::json!({
                                "op": "pool.swap",
                                "route": ["PIZZA:WHIVE"],
                                "token_in": "WHIVE",
                                "amount_in": "10000",
                                "min_out": "99999999",
                                "max_block": 1010,
                                "fee_to": "hive-swap-fees"
                            }),
                        ),
                    ],
                }],
            ),
            // Block 1003: Alice creates an L1 HBD sell order for 10_000 PIZZA asking 50.000 HBD.
            // Bob burns 0.001 HBD to claim 25.000 HBD worth (5_000 PIZZA) with fee_to="hive-swap-fees".
            mk_block(
                1_003,
                "witness1",
                vec![HiveTransaction {
                    tx_id: "tx5".into(),
                    operations: vec![
                        cj(
                            "alice",
                            serde_json::json!({
                                "op": "order.create",
                                "token": "PIZZA",
                                "sell_amount": "10000",
                                "want_asset": "HBD",
                                "want_amount": "50000",
                                "min_fill_l1": "1000",
                                "expiry_block": 1200
                            }),
                        ),
                        l1_tr(
                            "bob",
                            "null",
                            1,
                            L1Asset::Hbd,
                            "hivedex:claim:1:25000:hive-swap-fees",
                        ),
                    ],
                }],
            ),
            // Block 1004: Bob fills claim #1 with 25.000 HBD to Alice; Bob also burns 10_000 WHIVE to peg out;
            // hivevault fulfills burn #1!
            mk_block(
                1_004,
                "witness1",
                vec![HiveTransaction {
                    tx_id: "tx6".into(),
                    operations: vec![
                        l1_tr("bob", "alice", 25_000, L1Asset::Hbd, "hivedex:fill:1"),
                        cj(
                            "bob",
                            serde_json::json!({
                                "op": "token.burn",
                                "symbol": "WHIVE",
                                "amount": "10000",
                                "memo": "bob"
                            }),
                        ),
                        l1_tr("hivevault", "bob", 9_990, L1Asset::Hive, "hivedex:withdraw:1"),
                    ],
                }],
            ),
        ];

        for b in &blocks {
            let s1 = e1.apply_block(b).unwrap();
            let s2 = e2.apply_block(b).unwrap();
            assert_eq!(s1.state_root, s2.state_root);
            assert_eq!(s1.checkpoint_root, s2.checkpoint_root);
        }

        // Verify manual issue on WHIVE was rejected
        let tx3 = e1.get_tx_results("tx3").unwrap().unwrap();
        assert!(tx3[0].ok);
        assert!(!tx3[1].ok);
        assert!(tx3[2].ok);

        // Verify failing swap charged ZERO fee (fee_to only got 25 WHIVE from the 1 successful swap!)
        assert_eq!(e1.get_balance("hive-swap-fees", "WHIVE").unwrap(), 25);

        // Verify L1 orderbook fill credited Bob (5000 - 12 = 4988 PIZZA) and hive-swap-fees (12 PIZZA)
        assert_eq!(e1.get_balance("hive-swap-fees", "PIZZA").unwrap(), 12);
        assert!(e1.get_balance("bob", "PIZZA").unwrap() > 4_988);

        // Verify vault solvency is true after peg-in + burn + fulfill
        let vaults = e1.list_vaults().unwrap();
        assert_eq!(vaults.len(), 1);
        assert!(vaults[0].2, "vault should be solvent");
        assert_eq!(vaults[0].0.fulfilled_count, 1);

        // Verify unauthorized vault drain immediately flips solvency to false!
        let drain_block = mk_block(
            1_005,
            "witness1",
            vec![HiveTransaction {
                tx_id: "tx_drain".into(),
                operations: vec![l1_tr("hivevault", "hacker", 100_000, L1Asset::Hive, "oops")],
            }],
        );
        e1.apply_block(&drain_block).unwrap();
        let vaults_after = e1.list_vaults().unwrap();
        assert!(!vaults_after[0].2, "unauthorized drain must flip solvent=false");

        // Verify valid posting-key heartbeat is accepted
        let root_1005 = e1.status().unwrap().state_root;
        let hb_block = mk_block(
            1_006,
            "witness1",
            vec![HiveTransaction {
                tx_id: "tx_hb".into(),
                operations: vec![cj_posting(
                    "witness1",
                    serde_json::json!({
                        "op": "node.heartbeat",
                        "block": 1005,
                        "state_root": root_1005,
                        "rpc_url": "https://rpc.witness1.example"
                    }),
                )],
            }],
        );
        e1.apply_block(&hb_block).unwrap();
        let indexers = e1.list_indexers().unwrap();
        assert_eq!(indexers.len(), 1);
        assert_eq!(indexers[0].0.account, "witness1");
        assert_eq!(indexers[0].0.heartbeat_epochs.len(), 1);
    }

    #[test]
    fn indexer_reward_rotation_selects_eligible_witness_and_routes_50_hive() {
        let dir = tempdir().unwrap();
        let start = EPOCH_BLOCKS; // epoch 1
        let engine = Engine::open(dir.path().join("db.redb"), start).unwrap();

        // Simulate 24 epochs of valid heartbeats from witness1 (who produces blocks)
        let mut bn = start;
        for epoch_idx in 0..HEARTBEAT_MIN_EPOCHS {
            let epoch_start = start + epoch_idx * EPOCH_BLOCKS;
            // Advance to epoch_start
            while bn <= epoch_start {
                engine.apply_block(&mk_block(bn, "witness1", vec![])).unwrap();
                bn += 1;
            }
            // Post a valid heartbeat referencing bn - 1
            let root = engine.status().unwrap().state_root;
            let hb_block = mk_block(
                bn,
                "witness1",
                vec![HiveTransaction {
                    tx_id: format!("hb_{epoch_idx}"),
                    operations: vec![cj_posting(
                        "witness1",
                        serde_json::json!({
                            "op": "node.heartbeat",
                            "block": bn - 1,
                            "state_root": root,
                            "rpc_url": "https://rpc.w1.org"
                        }),
                    )],
                }],
            );
            engine.apply_block(&hb_block).unwrap();
            bn += 1;
        }

        // Advance to next epoch boundary so recipient rotates to witness1
        let next_epoch_block = start + HEARTBEAT_MIN_EPOCHS * EPOCH_BLOCKS;
        while bn <= next_epoch_block {
            engine.apply_block(&mk_block(bn, "witness1", vec![])).unwrap();
            bn += 1;
        }

        let rs = engine.reward_state().unwrap();
        assert_eq!(rs.recipient, "witness1");

        // Paying 50 HIVE to @null now fails; paying 50 HIVE to @witness1 succeeds!
        let reserve_block = mk_block(
            bn,
            "witness1",
            vec![HiveTransaction {
                tx_id: "res_tx".into(),
                operations: vec![
                    l1_tr("alice", "null", 50_000, L1Asset::Hive, "hivedex:reserve:BAD"),
                    l1_tr("alice", "witness1", 50_000, L1Asset::Hive, "hivedex:reserve:GOOD"),
                ],
            }],
        );
        engine.apply_block(&reserve_block).unwrap();
        let results = engine.get_tx_results("res_tx").unwrap().unwrap();
        assert!(!results[0].ok);
        assert!(results[1].ok);
        assert_eq!(engine.reward_state().unwrap().total_hive_distributed, 50_000);
    }

    #[test]
    fn quote_router_matches_exact_multi_hop_execution() {
        let dir = tempdir().unwrap();
        let e = Engine::open(dir.path().join("db.redb"), 100).unwrap();

        let b100 = mk_block(
            100,
            "w1",
            vec![HiveTransaction {
                tx_id: "setup".into(),
                operations: vec![
                    l1_tr("alice", "null", 50_000, L1Asset::Hive, "hivedex:reserve:AAA"),
                    cj("alice", serde_json::json!({"op":"token.create","symbol":"AAA","precision":3,"max_supply":"100000000","mintable":true,"mode":"standard"})),
                    cj("alice", serde_json::json!({"op":"token.issue","symbol":"AAA","to":"alice","amount":"5000000"})),
                    l1_tr("alice", "null", 50_000, L1Asset::Hive, "hivedex:reserve:BBB"),
                    cj("alice", serde_json::json!({"op":"token.create","symbol":"BBB","precision":3,"max_supply":"100000000","mintable":true,"mode":"standard"})),
                    cj("alice", serde_json::json!({"op":"token.issue","symbol":"BBB","to":"alice","amount":"5000000"})),
                    l1_tr("alice", "null", 50_000, L1Asset::Hive, "hivedex:reserve:CCC"),
                    cj("alice", serde_json::json!({"op":"token.create","symbol":"CCC","precision":3,"max_supply":"100000000","mintable":true,"mode":"standard"})),
                    cj("alice", serde_json::json!({"op":"token.issue","symbol":"CCC","to":"alice","amount":"5000000"})),
                    cj("alice", serde_json::json!({"op":"pool.create","token_a":"AAA","token_b":"BBB","amount_a":"1000000","amount_b":"1000000","total_fee_bps":50})),
                    cj("alice", serde_json::json!({"op":"pool.create","token_a":"BBB","token_b":"CCC","amount_a":"1000000","amount_b":"2000000","total_fee_bps":50})),
                    cj("alice", serde_json::json!({"op":"token.transfer","symbol":"AAA","to":"bob","amount":"50000"})),
                ],
            }],
        );
        e.apply_block(&b100).unwrap();

        let pools = e.list_pools().unwrap();
        let quote = quote_best_route(&pools, "AAA", "CCC", 10_000, true).unwrap();
        assert_eq!(quote.route, vec!["AAA:BBB", "BBB:CCC"]);

        let b101 = mk_block(
            101,
            "w1",
            vec![HiveTransaction {
                tx_id: "swap2hop".into(),
                operations: vec![cj(
                    "bob",
                    serde_json::json!({
                        "op": "pool.swap",
                        "route": quote.route,
                        "token_in": "AAA",
                        "amount_in": "10000",
                        "min_out": quote.amount_out.to_string(),
                        "max_block": 110,
                        "fee_to": "hive-swap-fees"
                    }),
                )],
            }],
        );
        e.apply_block(&b101).unwrap();
        assert_eq!(e.get_balance("bob", "CCC").unwrap(), quote.amount_out);
        assert_eq!(e.get_balance("hive-swap-fees", "AAA").unwrap(), quote.referrer_fee);
    }
}
