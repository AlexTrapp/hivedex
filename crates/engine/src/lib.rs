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
        let prev_num = block_num.saturating_sub(1);
        HiveBlock {
            block_num,
            block_id: format!("{block_num:040x}"),
            previous: format!("{prev_num:040x}"),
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

    fn reserve_pair(payer: &str, recipient: &str, symbol: &str) -> Vec<HiveOperation> {
        vec![
            l1_tr(
                payer,
                "null",
                SYMBOL_RESERVE_BURN_HIVE_RAW,
                L1Asset::Hive,
                &format!("hivedex:reserve-burn:{symbol}"),
            ),
            l1_tr(
                payer,
                recipient,
                SYMBOL_RESERVE_REWARD_HIVE_RAW,
                L1Asset::Hive,
                &format!("hivedex:reserve:{symbol}"),
            ),
        ]
    }

    #[test]
    fn full_lifecycle_tokens_pools_orders_vaults_and_replay_determinism() {
        let dir1 = tempdir().unwrap();
        let dir2 = tempdir().unwrap();
        let e1 = Engine::open(dir1.path().join("db.redb"), 1_000).unwrap();
        let e2 = Engine::open(dir2.path().join("db.redb"), 1_000).unwrap();

        let mut tx1_ops = reserve_pair("alice", "null", "PIZZA");
        tx1_ops.push(cj(
            "alice",
            serde_json::json!({
                "op": "token.create",
                "symbol": "PIZZA",
                "precision": 3,
                "max_supply": "1000000000",
                "mintable": true,
                "mode": "standard"
            }),
        ));
        tx1_ops.push(cj(
            "alice",
            serde_json::json!({
                "op": "token.issue",
                "symbol": "PIZZA",
                "to": "alice",
                "amount": "500000"
            }),
        ));

        let mut tx2_ops = reserve_pair("hivevault", "null", "WHIVE");
        tx2_ops.push(cj(
            "hivevault",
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
        ));

        let blocks = vec![
            // Block 1000: reserve (25 burn + 25 reward) + create PIZZA & WHIVE in batched txs!
            mk_block(
                1_000,
                "witness1",
                vec![
                    HiveTransaction {
                        tx_id: "tx1".into(),
                        operations: tx1_ops,
                    },
                    HiveTransaction {
                        tx_id: "tx2".into(),
                        operations: tx2_ops,
                    },
                ],
            ),
            // Block 1001: Alice pegs in 200.000 HIVE to hivevault -> auto-mints 200_000 WHIVE;
            // manual issue on WHIVE must fail; Alice creates PIZZA:WHIVE:50 pool (50 bps).
            mk_block(
                1_001,
                "witness2",
                vec![HiveTransaction {
                    tx_id: "tx3".into(),
                    operations: vec![
                        l1_tr("alice", "hivevault", 200_000, L1Asset::Hive, "hivedex:peg"),
                        cj(
                            "hivevault",
                            serde_json::json!({
                                "op": "token.issue",
                                "symbol": "WHIVE",
                                "to": "hivevault",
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
                }],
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
                                "route": ["PIZZA:WHIVE:50"],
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
                                "route": ["PIZZA:WHIVE:50"],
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
            // Bob burns scaled 0.025 HBD (25 raw = 0.10% of 25_000) to claim 25.000 HBD worth (5_000 PIZZA).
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
                            compute_required_claim_burn(25_000).unwrap(),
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

        // Verify state_root historical lookup works (for multi-node consensus verification)
        assert_eq!(
            e1.get_state_root_at(1_004).unwrap().unwrap(),
            e2.status().unwrap().state_root
        );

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

        // Verify valid posting-key heartbeat from active witness is accepted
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
    fn indexer_reward_rotation_selects_eligible_witness_and_routes_25_plus_25_hive_with_grace() {
        let dir = tempdir().unwrap();
        let start = EPOCH_BLOCKS; // epoch 1
        let engine = Engine::open(dir.path().join("db.redb"), start).unwrap();

        // Simulate 24 epochs of valid heartbeats from witness1 (who produces blocks)
        let mut bn = start;
        for epoch_idx in 0..HEARTBEAT_MIN_EPOCHS {
            let epoch_start = start + epoch_idx * EPOCH_BLOCKS;
            while bn <= epoch_start {
                engine.apply_block(&mk_block(bn, "witness1", vec![])).unwrap();
                bn += 1;
            }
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

        // Advance to next epoch boundary so recipient rotates from "null" -> "witness1"
        let next_epoch_block = start + HEARTBEAT_MIN_EPOCHS * EPOCH_BLOCKS;
        while bn <= next_epoch_block {
            engine.apply_block(&mk_block(bn, "witness1", vec![])).unwrap();
            bn += 1;
        }

        let rs = engine.reward_state().unwrap();
        assert_eq!(rs.recipient, "witness1");
        assert_eq!(rs.prev_recipient.as_deref(), Some("null"));
        assert_eq!(rs.prev_recipient_grace_until, next_epoch_block + EPOCH_GRACE_BLOCKS);

        // During the 20-block grace window, paying prev_recipient ("null") is still accepted!
        let mut grace_ops = reserve_pair("alice", "null", "GRACE");
        grace_ops.extend(reserve_pair("alice", "witness1", "GOOD"));
        engine
            .apply_block(&mk_block(
                bn,
                "witness1",
                vec![HiveTransaction {
                    tx_id: "res_grace".into(),
                    operations: grace_ops,
                }],
            ))
            .unwrap();
        let grace_res = engine.get_tx_results("res_grace").unwrap().unwrap();
        assert!(grace_res.iter().all(|r| r.ok));
        bn += 1;

        // Advance past the 20-block grace window; now paying @null for the reward half must FAIL!
        while bn <= rs.prev_recipient_grace_until + 1 {
            engine.apply_block(&mk_block(bn, "witness1", vec![])).unwrap();
            bn += 1;
        }

        let mut post_grace_ops = reserve_pair("alice", "null", "BAD");
        post_grace_ops.extend(reserve_pair("alice", "witness1", "GOOD2"));
        engine
            .apply_block(&mk_block(
                bn,
                "witness1",
                vec![HiveTransaction {
                    tx_id: "res_tx".into(),
                    operations: post_grace_ops,
                }],
            ))
            .unwrap();
        let results = engine.get_tx_results("res_tx").unwrap().unwrap();
        // op 0 = reserve-burn BAD (ok), op 1 = reserve BAD to @null (fail), op 2 = reserve-burn GOOD2 (ok), op 3 = reserve GOOD2 to witness1 (ok)
        assert!(results[0].ok);
        assert!(!results[1].ok);
        assert!(results[2].ok);
        assert!(results[3].ok);
        assert_eq!(
            engine.reward_state().unwrap().total_hive_distributed,
            SYMBOL_RESERVE_REWARD_HIVE_RAW * 2
        );
    }

    #[test]
    fn quote_router_matches_exact_multi_hop_execution_across_fee_tiers() {
        let dir = tempdir().unwrap();
        let e = Engine::open(dir.path().join("db.redb"), 100).unwrap();

        let mut ops = Vec::new();
        for sym in ["AAA", "BBB", "CCC"] {
            ops.extend(reserve_pair("alice", "null", sym));
            ops.push(cj(
                "alice",
                serde_json::json!({"op":"token.create","symbol":sym,"precision":3,"max_supply":"100000000","mintable":true,"mode":"standard"}),
            ));
            ops.push(cj(
                "alice",
                serde_json::json!({"op":"token.issue","symbol":sym,"to":"alice","amount":"5000000"}),
            ));
        }
        // Create both a 100 bps squatted pool AND a 10 bps competitive pool on AAA:BBB!
        ops.push(cj(
            "alice",
            serde_json::json!({"op":"pool.create","token_a":"AAA","token_b":"BBB","amount_a":"1000000","amount_b":"1000000","total_fee_bps":100}),
        ));
        ops.push(cj(
            "alice",
            serde_json::json!({"op":"pool.create","token_a":"AAA","token_b":"BBB","amount_a":"1000000","amount_b":"1000000","total_fee_bps":10}),
        ));
        ops.push(cj(
            "alice",
            serde_json::json!({"op":"pool.create","token_a":"BBB","token_b":"CCC","amount_a":"1000000","amount_b":"2000000","total_fee_bps":50}),
        ));
        ops.push(cj(
            "alice",
            serde_json::json!({"op":"token.transfer","symbol":"AAA","to":"bob","amount":"50000"}),
        ));

        let b100 = mk_block(
            100,
            "w1",
            vec![HiveTransaction {
                tx_id: "setup".into(),
                operations: ops,
            }],
        );
        e.apply_block(&b100).unwrap();

        let pools = e.list_pools().unwrap();
        assert_eq!(pools.len(), 3);
        let quote = quote_best_route(&pools, "AAA", "CCC", 10_000, true).unwrap();
        // Router must pick the 10 bps pool over the 100 bps pool!
        assert_eq!(quote.route, vec!["AAA:BBB:10", "BBB:CCC:50"]);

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

    #[test]
    fn security_c1_vault_self_burn_cannot_inflate_supply() {
        let dir = tempdir().unwrap();
        let e = Engine::open(dir.path().join("db.redb"), 500).unwrap();

        let mut ops = reserve_pair("vops", "null", "VHIVE");
        ops.push(cj(
            "vops",
            serde_json::json!({
                "op": "token.create",
                "symbol": "VHIVE",
                "precision": 3,
                "max_supply": "100000000",
                "mintable": false,
                "mode": "l1_backed",
                "backing_asset": "HIVE",
                "vault_account": "vops",
                "withdraw_fee_bps": 100
            }),
        ));
        e.apply_block(&mk_block(
            500,
            "w1",
            vec![HiveTransaction {
                tx_id: "t0".into(),
                operations: ops,
            }],
        ))
        .unwrap();

        // Alice pegs in 100_000 HIVE -> 100_000 VHIVE, then transfers 100_000 VHIVE to vops.
        // vops then burns 100_000 VHIVE. Pre-fix C-1 would mint 5_000 VHIVE out of thin air to vops!
        e.apply_block(&mk_block(
            501,
            "w1",
            vec![HiveTransaction {
                tx_id: "t1".into(),
                operations: vec![
                    l1_tr("alice", "vops", 100_000, L1Asset::Hive, ""),
                    cj(
                        "alice",
                        serde_json::json!({"op":"token.transfer","symbol":"VHIVE","to":"vops","amount":"100000"}),
                    ),
                    cj(
                        "vops",
                        serde_json::json!({"op":"token.burn","symbol":"VHIVE","amount":"100000","memo":"vops"}),
                    ),
                ],
            }],
        ))
        .unwrap();

        let tok = e.get_token("VHIVE").unwrap().unwrap();
        assert_eq!(tok.supply, 0, "supply must drop to 0");
        assert_eq!(
            e.get_balance("vops", "VHIVE").unwrap(),
            0,
            "C-1 regression: vault self-burn must NOT credit fee or inflate balance"
        );
        assert_eq!(e.get_balance("alice", "VHIVE").unwrap(), 0);
    }

    #[test]
    fn security_c2_vault_hijack_and_null_vault_blocked() {
        let dir = tempdir().unwrap();
        let e = Engine::open(dir.path().join("db.redb"), 600).unwrap();

        let mut ops = reserve_pair("attacker", "null", "EVIL1");
        ops.extend(reserve_pair("attacker", "null", "EVIL2"));
        // Attempt 1: claim @null as vault_account
        ops.push(cj(
            "attacker",
            serde_json::json!({
                "op": "token.create",
                "symbol": "EVIL1",
                "precision": 3,
                "max_supply": "1000000",
                "mintable": false,
                "mode": "l1_backed",
                "backing_asset": "HIVE",
                "vault_account": "null",
                "withdraw_fee_bps": 10
            }),
        ));
        // Attempt 2: claim third-party account ("binance") as vault_account
        ops.push(cj(
            "attacker",
            serde_json::json!({
                "op": "token.create",
                "symbol": "EVIL2",
                "precision": 3,
                "max_supply": "1000000",
                "mintable": false,
                "mode": "l1_backed",
                "backing_asset": "HIVE",
                "vault_account": "binance",
                "withdraw_fee_bps": 10
            }),
        ));

        e.apply_block(&mk_block(
            600,
            "w1",
            vec![HiveTransaction {
                tx_id: "hijack".into(),
                operations: ops,
            }],
        ))
        .unwrap();

        assert!(e.get_token("EVIL1").unwrap().is_none());
        assert!(e.get_token("EVIL2").unwrap().is_none());
        assert!(e.list_vaults().unwrap().is_empty());
    }

    #[test]
    fn security_c3_order_caps_ttl_and_indexed_expiry() {
        let dir = tempdir().unwrap();
        let e = Engine::open(dir.path().join("db.redb"), 1_000).unwrap();

        let mut setup = reserve_pair("alice", "null", "TOK");
        setup.push(cj(
            "alice",
            serde_json::json!({"op":"token.create","symbol":"TOK","precision":3,"max_supply":"10000000","mintable":true,"mode":"standard"}),
        ));
        setup.push(cj(
            "alice",
            serde_json::json!({"op":"token.issue","symbol":"TOK","to":"alice","amount":"1000000"}),
        ));
        e.apply_block(&mk_block(
            1_000,
            "w1",
            vec![HiveTransaction {
                tx_id: "s".into(),
                operations: setup,
            }],
        ))
        .unwrap();

        // Exceed MAX_ORDER_TTL_BLOCKS -> rejected
        e.apply_block(&mk_block(
            1_001,
            "w1",
            vec![HiveTransaction {
                tx_id: "too_long".into(),
                operations: vec![cj(
                    "alice",
                    serde_json::json!({
                        "op": "order.create",
                        "token": "TOK",
                        "sell_amount": "100",
                        "want_asset": "HIVE",
                        "want_amount": "100",
                        "min_fill_l1": "10",
                        "expiry_block": 1_001 + MAX_ORDER_TTL_BLOCKS + 1
                    }),
                )],
            }],
        ))
        .unwrap();
        assert!(!e.get_tx_results("too_long").unwrap().unwrap()[0].ok);

        // Create MAX_OPEN_ORDERS_PER_ACCOUNT (50) orders expiring at block 1_062, then 51st must fail
        let mut order_ops = Vec::new();
        for _ in 0..=MAX_OPEN_ORDERS_PER_ACCOUNT {
            order_ops.push(cj(
                "alice",
                serde_json::json!({
                    "op": "order.create",
                    "token": "TOK",
                    "sell_amount": "100",
                    "want_asset": "HIVE",
                    "want_amount": "5000",
                    "min_fill_l1": "1000",
                    "expiry_block": 1_062
                }),
            ));
        }
        e.apply_block(&mk_block(
            1_002,
            "w1",
            vec![HiveTransaction {
                tx_id: "cap".into(),
                operations: order_ops,
            }],
        ))
        .unwrap();
        let cap_res = e.get_tx_results("cap").unwrap().unwrap();
        assert_eq!(
            cap_res.iter().filter(|r| r.ok).count(),
            MAX_OPEN_ORDERS_PER_ACCOUNT as usize
        );
        assert!(!cap_res[MAX_OPEN_ORDERS_PER_ACCOUNT as usize].ok);
        assert_eq!(
            e.get_balance("alice", "TOK").unwrap(),
            1_000_000 - (MAX_OPEN_ORDERS_PER_ACCOUNT as u128) * 100
        );

        // Advance to block 1_063 (past expiry_block=1_062) -> all 50 orders expire via indexed scan and refund Alice!
        for bn in 1_003..=1_063 {
            e.apply_block(&mk_block(bn, "w1", vec![])).unwrap();
        }
        assert_eq!(e.get_balance("alice", "TOK").unwrap(), 1_000_000);
        assert!(e
            .list_orders(Some("TOK"), None, Some(OrderStatus::Open), 50)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn security_h1_hash_chain_and_genesis_mismatch() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("db.redb");
        {
            let e = Engine::open(&path, 1_000).unwrap();
            e.apply_block(&mk_block(1_000, "w1", vec![])).unwrap();
            let mut bad = mk_block(1_001, "w1", vec![]);
            bad.previous = "deadbeef".repeat(5);
            let err = e.apply_block(&bad).unwrap_err();
            assert!(matches!(err, EngineError::BrokenHashChain { .. }));
        }
        assert_eq!(Engine::probe_genesis(&path).unwrap(), Some(1_000));
        let reopen_err = Engine::open(&path, 2_000).err().unwrap();
        assert!(matches!(reopen_err, EngineError::GenesisMismatch { .. }));
    }

    #[test]
    fn security_h2_spam_pruning_cooldowns_and_prefix_scans() {
        let dir = tempdir().unwrap();
        let e = Engine::open(dir.path().join("db.redb"), 100).unwrap();

        let mut ops = reserve_pair("alice", "null", "MEME");
        ops.push(cj(
            "alice",
            serde_json::json!({"op":"token.create","symbol":"MEME","precision":3,"max_supply":"100000","initial_supply":"1000","mintable":false,"mode":"standard"}),
        ));
        e.apply_block(&mk_block(
            100,
            "w1",
            vec![HiveTransaction {
                tx_id: "init".into(),
                operations: ops,
            }],
        ))
        .unwrap();

        // Malformed custom_json spam must NOT persist anything into TX_RESULTS
        e.apply_block(&mk_block(
            101,
            "w1",
            vec![HiveTransaction {
                tx_id: "spam_parse".into(),
                operations: vec![HiveOperation::CustomJson(CustomJsonOp {
                    id: PROTOCOL_ID.into(),
                    required_auths: vec!["spammer".into()],
                    required_posting_auths: vec![],
                    json: "not valid json {{{".into(),
                })],
            }],
        ))
        .unwrap();
        assert!(e.get_tx_results("spam_parse").unwrap().is_none());

        // No-op renounce_mint on already non-mintable token fails; second set_meta within cooldown fails
        e.apply_block(&mk_block(
            102,
            "w1",
            vec![HiveTransaction {
                tx_id: "noop_and_meta".into(),
                operations: vec![
                    cj("alice", serde_json::json!({"op":"token.renounce_mint","symbol":"MEME"})),
                    cj("alice", serde_json::json!({"op":"token.set_meta","symbol":"MEME","metadata":{"name":"A"}})),
                    cj("alice", serde_json::json!({"op":"token.set_meta","symbol":"MEME","metadata":{"name":"B"}})),
                ],
            }],
        ))
        .unwrap();
        let res = e.get_tx_results("noop_and_meta").unwrap().unwrap();
        assert!(!res[0].ok, "no-op renounce_mint must fail");
        assert!(res[1].ok, "first set_meta must succeed");
        assert!(!res[2].ok, "second set_meta within cooldown must fail");

        // Prefix scan isolation: "alice" vs "alice2"
        let mut ops2 = reserve_pair("alice", "null", "COIN");
        ops2.push(cj(
            "alice",
            serde_json::json!({"op":"token.create","symbol":"COIN","precision":3,"max_supply":"100000","mintable":true,"mode":"standard"}),
        ));
        ops2.push(cj(
            "alice",
            serde_json::json!({"op":"token.issue","symbol":"COIN","to":"alice","amount":"500"}),
        ));
        ops2.push(cj(
            "alice",
            serde_json::json!({"op":"token.issue","symbol":"COIN","to":"alice2","amount":"900"}),
        ));
        e.apply_block(&mk_block(
            103,
            "w1",
            vec![HiveTransaction {
                tx_id: "prefix".into(),
                operations: ops2,
            }],
        ))
        .unwrap();
        assert_eq!(
            e.list_account_balances("alice").unwrap(),
            std::collections::BTreeMap::from([
                ("COIN".to_string(), 500u128),
                ("MEME".to_string(), 1_000u128),
            ])
        );
        assert_eq!(
            e.list_account_balances("alice2").unwrap(),
            std::collections::BTreeMap::from([("COIN".to_string(), 900u128)])
        );
    }

    #[test]
    fn security_h4_vault_withdraw_recipient_and_vault_to_vault() {
        let dir = tempdir().unwrap();
        let e = Engine::open(dir.path().join("db.redb"), 200).unwrap();

        let mut ops = reserve_pair("vault1", "null", "VH1");
        ops.push(cj(
            "vault1",
            serde_json::json!({
                "op":"token.create","symbol":"VH1","precision":3,"max_supply":"10000000",
                "mintable":false,"mode":"l1_backed","backing_asset":"HIVE","vault_account":"vault1","withdraw_fee_bps":0
            }),
        ));
        ops.extend(reserve_pair("vault2", "null", "VH2"));
        ops.push(cj(
            "vault2",
            serde_json::json!({
                "op":"token.create","symbol":"VH2","precision":3,"max_supply":"10000000",
                "mintable":false,"mode":"l1_backed","backing_asset":"HIVE","vault_account":"vault2","withdraw_fee_bps":0
            }),
        ));
        e.apply_block(&mk_block(
            200,
            "w1",
            vec![HiveTransaction {
                tx_id: "vsetup".into(),
                operations: ops,
            }],
        ))
        .unwrap();

        // Alice pegs into vault1 and burns 5000 VH1 to withdraw.
        // Malicious vault1 tries to satisfy withdraw #1 by sending HIVE to "accomplice" instead of "alice"!
        e.apply_block(&mk_block(
            201,
            "w1",
            vec![HiveTransaction {
                tx_id: "bad_fulfill".into(),
                operations: vec![
                    l1_tr("alice", "vault1", 20_000, L1Asset::Hive, ""),
                    cj("alice", serde_json::json!({"op":"token.burn","symbol":"VH1","amount":"5000","memo":"alice"})),
                    l1_tr("vault1", "accomplice", 5_000, L1Asset::Hive, "hivedex:withdraw:1"),
                ],
            }],
        ))
        .unwrap();
        // Withdrawal #1 must STILL be pending because tr.to != "alice"
        let pending = e.list_withdrawals("VH1", 50).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].status, WithdrawalStatus::Pending);

        // Vault1 sends 5000 HIVE directly to vault2: BOTH vaults' tracked_l1_balance must update!
        e.apply_block(&mk_block(
            202,
            "w1",
            vec![HiveTransaction {
                tx_id: "v2v".into(),
                operations: vec![l1_tr("vault1", "vault2", 5_000, L1Asset::Hive, "")],
            }],
        ))
        .unwrap();
        let v1 = e.get_vault("VH1").unwrap().unwrap();
        let v2 = e.get_vault("VH2").unwrap().unwrap();
        assert_eq!(v1.0.tracked_l1_balance, 10_000); // 20_000 - 5_000 (accomplice) - 5_000 (vault2)
        assert_eq!(v2.0.tracked_l1_balance, 5_000);
        assert_eq!(e.get_balance("vault1", "VH2").unwrap(), 5_000);
    }

    #[test]
    fn security_h5_m6_claim_burn_clamp_and_dust_guard() {
        let dir = tempdir().unwrap();
        let e = Engine::open(dir.path().join("db.redb"), 300).unwrap();

        let mut ops = reserve_pair("alice", "null", "AAA");
        ops.push(cj("alice", serde_json::json!({"op":"token.create","symbol":"AAA","precision":3,"max_supply":"1000000","mintable":true,"mode":"standard"})));
        ops.push(cj("alice", serde_json::json!({"op":"token.issue","symbol":"AAA","to":"alice","amount":"100000"})));
        ops.push(cj("alice", serde_json::json!({
            "op":"order.create","token":"AAA","sell_amount":"10000",
            "want_asset":"HIVE","want_amount":"50000","min_fill_l1":"5000","expiry_block":360
        })));
        e.apply_block(&mk_block(
            300,
            "w1",
            vec![HiveTransaction {
                tx_id: "o".into(),
                operations: ops,
            }],
        ))
        .unwrap();

        for bn in 301..=319 {
            e.apply_block(&mk_block(bn, "w1", vec![])).unwrap();
        }

        // 1. Underpaid claim burn (1 raw instead of 25 raw for 25_000 L1) -> rejected
        // 2. Dust-stranding partial claim (48_000 leaves 2_000 < min_fill_l1=5_000) -> rejected
        // 3. Valid claim (25_000 with burn=25) -> accepted, AND expires_block clamped to order.expiry_block (360, not 320+60=380)!
        e.apply_block(&mk_block(
            320,
            "w1",
            vec![HiveTransaction {
                tx_id: "claims".into(),
                operations: vec![
                    l1_tr("bob", "null", 1, L1Asset::Hive, "hivedex:claim:1:25000"),
                    l1_tr("bob", "null", 50, L1Asset::Hive, "hivedex:claim:1:48000"),
                    l1_tr("bob", "null", 25, L1Asset::Hive, "hivedex:claim:1:25000"),
                ],
            }],
        ))
        .unwrap();
        let r = e.get_tx_results("claims").unwrap().unwrap();
        assert!(!r[0].ok, "underpaid claim burn must fail");
        assert!(!r[1].ok, "dust-stranding claim must fail");
        assert!(r[2].ok, "valid claim must succeed");

        let claims = e.list_active_claims(None, None, 50).unwrap();
        assert_eq!(claims.len(), 1);
        assert_eq!(claims[0].expires_block, 360, "claim expiry must be clamped to order expiry");
    }

    #[test]
    fn security_m1_m5_reserve_split_and_non_witness_heartbeat() {
        let dir = tempdir().unwrap();
        let e = Engine::open(dir.path().join("db.redb"), 400).unwrap();

        // Reserve without reserve-burn must fail; non-witness heartbeat must fail and not pollute INDEXERS
        e.apply_block(&mk_block(400, "realwitness", vec![])).unwrap();
        let root_400 = e.status().unwrap().state_root;
        e.apply_block(&mk_block(
            401,
            "realwitness",
            vec![HiveTransaction {
                tx_id: "m1_m5".into(),
                operations: vec![
                    l1_tr("alice", "null", 25_000, L1Asset::Hive, "hivedex:reserve:NOBURN"),
                    cj_posting(
                        "sybilacct",
                        serde_json::json!({
                            "op": "node.heartbeat",
                            "block": 400,
                            "state_root": root_400,
                            "rpc_url": "https://sybil.example"
                        }),
                    ),
                ],
            }],
        ))
        .unwrap();

        let res = e.get_tx_results("m1_m5").unwrap().unwrap();
        assert!(!res[0].ok, "reserve without matching reserve-burn must fail");
        assert!(!res[1].ok, "non-witness heartbeat must fail");
        assert!(e.list_indexers().unwrap().is_empty());
    }

    #[test]
    fn staking_delegation_cooldown_cancel_and_supply_conservation() {
        let dir = tempdir().unwrap();
        let e = Engine::open(dir.path().join("db.redb"), 1_000).unwrap();

        let mut ops = reserve_pair("alice", "null", "STAKE");
        ops.push(cj(
            "alice",
            serde_json::json!({
                "op": "token.create",
                "symbol": "STAKE",
                "precision": 3,
                "max_supply": "1000000",
                "initial_supply": "100000",
                "mintable": false,
                "mode": "standard",
                "unstake_cooldown_blocks": MIN_UNSTAKE_COOLDOWN_BLOCKS
            }),
        ));
        // Alice stakes 60_000 to herself and 10_000 directly to bob; delegates 20_000 to bob
        ops.push(cj("alice", serde_json::json!({"op":"token.stake","symbol":"STAKE","amount":"60000"})));
        ops.push(cj("alice", serde_json::json!({"op":"token.stake","symbol":"STAKE","amount":"10000","to":"bob"})));
        ops.push(cj("alice", serde_json::json!({"op":"token.delegate","symbol":"STAKE","to":"bob","amount":"20000"})));
        e.apply_block(&mk_block(
            1_000,
            "w1",
            vec![HiveTransaction {
                tx_id: "st_init".into(),
                operations: ops,
            }],
        ))
        .unwrap();

        assert_eq!(e.get_balance("alice", "STAKE").unwrap(), 30_000);
        assert_eq!(e.get_staked_balance("alice", "STAKE").unwrap(), 40_000);
        assert_eq!(e.get_staked_balance("bob", "STAKE").unwrap(), 10_000);
        assert_eq!(e.list_account_delegated_out("alice").unwrap()["STAKE"], 20_000);
        assert_eq!(e.list_account_delegated_in("bob").unwrap()["STAKE"], 20_000);

        // Stakers snapshot shows bob effective_stake = 10_000 own + 20_000 delegated_in = 30_000!
        let stakers = e.list_symbol_stakers("STAKE", 50, 0).unwrap();
        let bob_s = stakers.iter().find(|s| s.account == "bob").unwrap();
        assert_eq!(bob_s.effective_stake, 30_000);

        // Bob tries to unstake 15_000 (more than his 10_000 own stake) -> MUST FAIL (cannot steal delegated_in!)
        // Alice starts unstake #1 (10_000), unstake #2 (5_000), cancels #2 immediately, and undelegates 20_000 from bob (#3)
        // Alice tries to cancel undelegate #3 -> MUST FAIL (cannot bypass undelegate cooldown!)
        e.apply_block(&mk_block(
            1_001,
            "w1",
            vec![HiveTransaction {
                tx_id: "st_ops".into(),
                operations: vec![
                    cj("bob", serde_json::json!({"op":"token.unstake","symbol":"STAKE","amount":"15000"})),
                    cj("alice", serde_json::json!({"op":"token.unstake","symbol":"STAKE","amount":"10000"})),
                    cj("alice", serde_json::json!({"op":"token.unstake","symbol":"STAKE","amount":"5000"})),
                    cj("alice", serde_json::json!({"op":"token.cancel_unstake","unstake_id":2})),
                    cj("alice", serde_json::json!({"op":"token.undelegate","symbol":"STAKE","from":"bob","amount":"20000"})),
                    cj("alice", serde_json::json!({"op":"token.cancel_unstake","unstake_id":3})),
                ],
            }],
        ))
        .unwrap();
        let r = e.get_tx_results("st_ops").unwrap().unwrap();
        assert!(!r[0].ok, "bob cannot unstake delegated_in tokens");
        assert!(r[1].ok);
        assert!(r[2].ok);
        assert!(r[3].ok, "alice can cancel pending unstake");
        assert!(r[4].ok, "alice can undelegate from bob");
        assert!(!r[5].ok, "alice cannot cancel undelegate cooldown");

        // Bob immediately loses delegated_in weight on undelegate
        assert!(e.list_account_delegated_in("bob").unwrap().is_empty());
        assert_eq!(e.get_staked_balance("alice", "STAKE").unwrap(), 30_000);
        assert_eq!(e.list_account_pending_unstake_totals("alice").unwrap()["STAKE"], 30_000); // 10k unstake + 20k undelegate

        // Advance to unlock block (1_001 + 1_200 = 2_201)
        for bn in 1_002..=2_201 {
            e.apply_block(&mk_block(bn, "w1", vec![])).unwrap();
        }
        // Unstake #1 (10_000) returned to alice liquid -> 30_000 + 10_000 = 40_000
        // Undelegate #3 (20_000) returned to alice staked -> 30_000 + 20_000 = 50_000
        // Bob still has 10_000 staked -> total = 40_000 + 50_000 + 10_000 = 100_000 == supply!
        assert_eq!(e.get_balance("alice", "STAKE").unwrap(), 40_000);
        assert_eq!(e.get_staked_balance("alice", "STAKE").unwrap(), 50_000);
        assert_eq!(e.get_staked_balance("bob", "STAKE").unwrap(), 10_000);
        assert!(e.list_account_pending_unstake_totals("alice").unwrap().is_empty());
    }

    #[test]
    fn edge_cases_bricked_token_transfer_issuer_null_transfer_and_order_bounds() {
        let dir = tempdir().unwrap();
        let e = Engine::open(dir.path().join("db.redb"), 500).unwrap();

        let mut ops = reserve_pair("alice", "null", "BRICK");
        ops.push(cj(
            "alice",
            serde_json::json!({
                "op":"token.create","symbol":"BRICK","precision":3,"max_supply":"100000","mintable":false,"mode":"standard"
            }),
        ));
        ops.extend(reserve_pair("alice", "null", "GOOD"));
        ops.push(cj(
            "alice",
            serde_json::json!({
                "op":"token.create","symbol":"GOOD","precision":3,"max_supply":"100000","initial_supply":"10000","mintable":true,"mode":"standard"
            }),
        ));
        // Transfer to @null must fail; tiny-TTL order (< 60 blocks) must fail; zero-token-output order must fail
        ops.push(cj("alice", serde_json::json!({"op":"token.transfer","symbol":"GOOD","to":"null","amount":"100"})));
        ops.push(cj("alice", serde_json::json!({"op":"order.create","token":"GOOD","sell_amount":"100","want_asset":"HIVE","want_amount":"5000","min_fill_l1":"1000","expiry_block":520})));
        ops.push(cj("alice", serde_json::json!({"op":"order.create","token":"GOOD","sell_amount":"1","want_asset":"HIVE","want_amount":"100000","min_fill_l1":"1000","expiry_block":700})));
        // Transfer issuer to bob -> bob can issue -> bob transfers issuer to @null -> mintable auto-locked and metadata locked!
        ops.push(cj("alice", serde_json::json!({"op":"token.transfer_issuer","symbol":"GOOD","new_issuer":"bob"})));
        ops.push(cj("bob", serde_json::json!({"op":"token.issue","symbol":"GOOD","to":"bob","amount":"500"})));
        ops.push(cj("bob", serde_json::json!({"op":"token.transfer_issuer","symbol":"GOOD","new_issuer":"null"})));
        ops.push(cj("bob", serde_json::json!({"op":"token.issue","symbol":"GOOD","to":"bob","amount":"500"})));
        e.apply_block(&mk_block(
            500,
            "w1",
            vec![HiveTransaction {
                tx_id: "edges".into(),
                operations: ops,
            }],
        ))
        .unwrap();

        assert!(e.get_token("BRICK").unwrap().is_none(), "non-mintable 0-initial-supply token must be rejected");
        let good = e.get_token("GOOD").unwrap().unwrap();
        assert_eq!(good.issuer, "null");
        assert!(!good.mintable);
        assert_eq!(good.supply, 10_500);
        let res = e.get_tx_results("edges").unwrap().unwrap();
        // ops: 0,1 reserve BRICK; 2 create BRICK (fail); 3,4 reserve GOOD; 5 create GOOD;
        // 6 transfer->null (fail); 7 tiny TTL order (fail); 8 zero-output order (fail);
        // 9 transfer_issuer->bob (ok); 10 bob issue (ok); 11 transfer_issuer->null (ok); 12 bob issue after null (fail)
        assert!(!res[2].ok);
        assert!(res[5].ok);
        assert!(!res[6].ok);
        assert!(!res[7].ok);
        assert!(!res[8].ok);
        assert!(res[9].ok);
        assert!(res[10].ok);
        assert!(res[11].ok);
        assert!(!res[12].ok);
    }

    #[test]
    fn candles_multi_timeframe_archive_vs_light_consensus_parity() {
        let dir_light = tempdir().unwrap();
        let dir_arch = tempdir().unwrap();
        let light = Engine::open_with_config(
            dir_light.path().join("light.redb"),
            1_000,
            EngineConfig { history_days: 1 },
        )
        .unwrap();
        let archive = Engine::open_with_config(
            dir_arch.path().join("archive.redb"),
            1_000,
            EngineConfig { history_days: 0 },
        )
        .unwrap();

        let mut ops = reserve_pair("alice", "null", "AAA");
        ops.push(cj(
            "alice",
            serde_json::json!({"op":"token.create","symbol":"AAA","precision":3,"max_supply":"10000000","initial_supply":"500000","mintable":false,"mode":"standard"}),
        ));
        ops.extend(reserve_pair("alice", "null", "BBB"));
        ops.push(cj(
            "alice",
            serde_json::json!({"op":"token.create","symbol":"BBB","precision":3,"max_supply":"10000000","initial_supply":"500000","mintable":false,"mode":"standard"}),
        ));
        ops.push(cj(
            "alice",
            serde_json::json!({"op":"pool.create","token_a":"AAA","token_b":"BBB","amount_a":"100000","amount_b":"100000","total_fee_bps":50}),
        ));
        let b1000 = mk_block(
            1_000,
            "w1",
            vec![HiveTransaction {
                tx_id: "setup".into(),
                operations: ops,
            }],
        );
        light.apply_block(&b1000).unwrap();
        archive.apply_block(&b1000).unwrap();

        // Two swaps in the same 5m bucket (blocks 1001 and 1002): first drives price down, second drives it back up
        let b1001 = mk_block(
            1_001,
            "w1",
            vec![HiveTransaction {
                tx_id: "sw1".into(),
                operations: vec![cj(
                    "alice",
                    serde_json::json!({"op":"pool.swap","route":["AAA:BBB:50"],"token_in":"AAA","amount_in":"10000","min_out":"1","max_block":1050}),
                )],
            }],
        );
        let b1002 = mk_block(
            1_002,
            "w1",
            vec![HiveTransaction {
                tx_id: "sw2".into(),
                operations: vec![cj(
                    "alice",
                    serde_json::json!({"op":"pool.swap","route":["AAA:BBB:50"],"token_in":"BBB","amount_in":"25000","min_out":"1","max_block":1050}),
                )],
            }],
        );
        for b in [&b1001, &b1002] {
            let sl = light.apply_block(b).unwrap();
            let sa = archive.apply_block(b).unwrap();
            assert_eq!(sl.state_root, sa.state_root);
        }

        // Verify all 5 candle intervals populated with exact OHLC + trade count = 2
        for iv in CandleInterval::ALL {
            let cs = archive.list_pool_candles("AAA:BBB:50", iv, 50).unwrap();
            assert_eq!(cs.len(), 1, "expected 1 candle for {:?}", iv);
            assert_eq!(cs[0].trades, 2);
            assert!(cs[0].high > cs[0].low);
            assert_eq!(cs[0].volume_a, 10_000);
            assert_eq!(cs[0].volume_b, 25_000);
        }

        // Verify physical compaction works cleanly and consensus roots stay identical
        light.compact().unwrap();
        assert_eq!(
            light.status().unwrap().state_root,
            archive.status().unwrap().state_root
        );
        assert_eq!(
            light.status().unwrap().checkpoint_root,
            archive.status().unwrap().checkpoint_root
        );
    }
}
