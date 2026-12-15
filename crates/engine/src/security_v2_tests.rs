//! SECURITY_V2 activation tests.
//!
//! One fixture of L1 blocks is replayed through the executor twice: once entirely before
//! `SECURITY_V2_ACTIVATION_BLOCK` (state roots must match the values recorded from the code as it
//! was before SECURITY_V2 existed) and once starting exactly at the activation block (new rules).

use super::*;
use tempfile::{tempdir, TempDir};

/// Pre-activation fixture start: the whole fixture (~28.8k blocks) ends before activation.
const PRE_B0: u64 = 112_600_000;
/// Post-activation fixture start: exactly the activation block.
const POST_B0: u64 = SECURITY_V2_ACTIVATION_BLOCK;
/// Last fixture offset (HP launch of 28_800 blocks finishes at offset 28_801).
const LAST_K: u64 = 28_810;

/// Recorded by running this fixture on the code BEFORE any SECURITY_V2 change (commit 2e1abd8).
const GOLDEN_PRE_ROOTS_DIGEST: &str = "7e98b20ec435208cf91c1af164a5b9587788b943d42f6095df369cf7aca6ef4a";
const GOLDEN_PRE_CHECKPOINTS_DIGEST: &str = "a6b7cfa58cf829c217b0d9ad29dea35f6c949cf93dd0b93e1cab76a11a686535";
const GOLDEN_PRE_FINAL_ROOT: &str = "074085d3df9dd35e5ee184ce07e1a3933a36a4f5a7180d77b1c40bfca283e3b9";

const ALPHA_SUPPLY: u128 = 1_000_000_000;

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

fn l1(from: &str, to: &str, amount_raw: u128, asset: L1Asset, memo: &str) -> HiveOperation {
    HiveOperation::Transfer(L1TransferOp {
        from: from.into(),
        to: to.into(),
        amount_raw,
        asset,
        memo: memo.into(),
    })
}

fn hive(from: &str, to: &str, amount_raw: u128, memo: &str) -> HiveOperation {
    l1(from, to, amount_raw, L1Asset::Hive, memo)
}

fn delegate(delegator: &str, delegatee: &str, vests_raw: u128) -> HiveOperation {
    HiveOperation::DelegateVestingShares(L1DelegateVestsOp {
        delegator: delegator.into(),
        delegatee: delegatee.into(),
        vesting_shares_raw: vests_raw,
    })
}

fn tx(id: String, operations: Vec<HiveOperation>) -> Vec<HiveTransaction> {
    vec![HiveTransaction { tx_id: id, operations }]
}

/// Fixture ops at offset `k` from the fixture start block `b0`.
fn fixture_ops(b0: u64, k: u64) -> Vec<HiveTransaction> {
    let id = |n: &str| format!("{n}-{k}");
    match k {
        0 => tx(
            id("setup"),
            vec![
                hive("alice", TOKEN_CREATE_FEE_ACCOUNT, SYMBOL_RESERVE_HIVE_RAW, "hivedex:reserve:ALPHA"),
                cj("alice", serde_json::json!({
                    "op": "token.create", "symbol": "ALPHA", "precision": 3,
                    "max_supply": ALPHA_SUPPLY.to_string(), "initial_supply": ALPHA_SUPPLY.to_string(),
                    "mintable": false
                })),
                // Order 1: 100,000.000 ALPHA for 100.000 HIVE. Order 2: 10,000.000 ALPHA for 10.000 HIVE.
                cj("alice", serde_json::json!({
                    "op": "order.create", "token": "ALPHA", "sell_amount": "100000000",
                    "want_hive": "100000", "expiry_block": b0 + 5_000
                })),
                cj("alice", serde_json::json!({
                    "op": "order.create", "token": "ALPHA", "sell_amount": "10000000",
                    "want_hive": "10000", "expiry_block": b0 + 5_000
                })),
                // Intents 1 & 2 both expire at b0 + 10.
                cj("alice", serde_json::json!({
                    "op": "intent.sell", "token": "ALPHA", "sell_amount": "1000000",
                    "min_hive": "1000", "solver": "solver1", "expiry_block": b0 + 10
                })),
                cj("alice", serde_json::json!({
                    "op": "intent.sell", "token": "ALPHA", "sell_amount": "1000000",
                    "min_hive": "1000", "solver": "solver1", "expiry_block": b0 + 10
                })),
                // HP launch by carol (delegatee == creator), 1 day, flat.
                hive("carol", TOKEN_CREATE_FEE_ACCOUNT, SYMBOL_RESERVE_HIVE_RAW, "hivedex:reserve:LNCH"),
                cj("carol", serde_json::json!({
                    "op": "token.create", "symbol": "LNCH", "precision": 3,
                    "max_supply": "28800000", "initial_supply": "0", "mintable": false,
                    "hp_launch": { "delegatee": "carol", "duration_blocks": 28800, "emission_curve": "flat" }
                })),
                // Token names with an invisible format char (U+200B) and combining-only marks.
                hive("dave", TOKEN_CREATE_FEE_ACCOUNT, SYMBOL_RESERVE_HIVE_RAW, "hivedex:reserve:ZWNAME"),
                cj("dave", serde_json::json!({
                    "op": "token.create", "symbol": "ZWNAME", "precision": 3,
                    "max_supply": "1000", "initial_supply": "1000", "mintable": false,
                    "metadata": { "name": "ZERO\u{200B}WIDTH" }
                })),
                hive("erin", TOKEN_CREATE_FEE_ACCOUNT, SYMBOL_RESERVE_HIVE_RAW, "hivedex:reserve:CMBNAME"),
                cj("erin", serde_json::json!({
                    "op": "token.create", "symbol": "CMBNAME", "precision": 3,
                    "max_supply": "1000", "initial_supply": "1000", "mintable": false,
                    "metadata": { "name": "\u{0301}\u{0301}" }
                })),
            ],
        ),
        1 => tx(
            id("claims"),
            vec![
                hive("bob", CLAIM_FEE_ACCOUNT, 10, "hivedex:claim:1:10000"), // c1: exact fill
                hive("bob", CLAIM_FEE_ACCOUNT, 10, "hivedex:claim:1:10000"), // c2: overpaid
                hive("bob", CLAIM_FEE_ACCOUNT, 10, "hivedex:claim:1:10000"), // c3: paid at expires_block
                hive("bob", CLAIM_FEE_ACCOUNT, 10, "hivedex:claim:1:10000"), // c4: HBD, then late HIVE
                hive("bob", CLAIM_FEE_ACCOUNT, 10, "hivedex:claim:2:10000"), // c5: late (same block as expiry hook)
                hive("bob", CLAIM_FEE_ACCOUNT, 10, "hivedex:claim:+1:10000"), // c6 pre-only (non-canonical)
                hive("bob", CLAIM_FEE_ACCOUNT, 10, "hivedex:claim:1:010000"), // c7 pre-only (non-canonical)
                delegate("dave", "carol", 1_000_000),
                delegate("gina", "nobody", 7),
            ],
        ),
        2 => tx(
            id("fills"),
            vec![
                hive("bob", "alice", 10_000, "hivedex:fill:1"),
                hive("bob", "alice", 10_001, "hivedex:fill:2"),
                l1("bob", "alice", 10_000, L1Asset::Hbd, "hivedex:fill:4"),
                hive("bob", "alice", 10_000, "hivedex:fill:1"),
                hive("mallory", "alice", 10_000, "hivedex:fill:3"),
                hive("bob", "carol", 10_000, "hivedex:fill:3"),
                hive("bob", "alice", 9_999, "hivedex:fill:3"),
                hive("bob", "alice", 10_000, "hivedex:fill:06"),
                hive("bob", "alice", 10_000, "hivedex:fill:999"),
            ],
        ),
        10 => tx(id("intent-at-expiry"), vec![hive("solver1", "alice", 1_000, "hivedex:fill_intent:1")]),
        11 => tx(id("intent-late"), vec![hive("solver1", "alice", 1_000, "hivedex:fill_intent:2")]),
        61 => tx(id("fill-at-expiry"), vec![hive("bob", "alice", 10_000, "hivedex:fill:3")]),
        62 => tx(id("late-same-block"), vec![hive("bob", "alice", 10_000, "hivedex:fill:5")]),
        70 => tx(id("late"), vec![hive("bob", "alice", 10_000, "hivedex:fill:4")]),
        150 => tx(
            id("set-meta"),
            vec![cj("alice", serde_json::json!({
                "op": "token.set_meta", "symbol": "ALPHA", "metadata": { "name": "AL\u{2060}PHA" }
            }))],
        ),
        28_805 => tx(
            id("post-launch-delegations"),
            vec![delegate("frank", "carol", 500_000), delegate("dave", "carol", 0)],
        ),
        28_806 => tx(
            id("launch-claims"),
            vec![
                cj_posting("dave", serde_json::json!({ "op": "token.claim_launch", "symbol": "LNCH" })),
                cj_posting("frank", serde_json::json!({ "op": "token.claim_launch", "symbol": "LNCH" })),
            ],
        ),
        _ => vec![],
    }
}

struct FixtureRun {
    _dir: TempDir,
    engine: Engine,
    summaries: Vec<BlockSummary>,
}

fn run_fixture(b0: u64, until_k: u64) -> FixtureRun {
    let dir = tempdir().unwrap();
    let engine = Engine::open(dir.path().join("sv2.redb"), b0).unwrap();
    let mut summaries = Vec::new();
    for k in 0..=until_k {
        summaries.push(engine.apply_block(&mk_block(b0 + k, fixture_ops(b0, k))).unwrap());
    }
    FixtureRun { _dir: dir, engine, summaries }
}

fn digest<'a>(items: impl Iterator<Item = &'a str>) -> String {
    let mut h = blake3::Hasher::new();
    for s in items {
        h.update(s.as_bytes());
        h.update(b"\n");
    }
    h.finalize().to_hex().to_string()
}

fn alpha_conserved(e: &Engine) -> u128 {
    ["alice", "bob", "solver1", CLAIM_FEE_ACCOUNT, "mallory", "carol"]
        .iter()
        .map(|a| e.get_balance(a, "ALPHA").unwrap())
        .sum()
}

#[test]
fn security_v2_pre_activation_replay_matches_recorded_roots() {
    const { assert!(PRE_B0 + LAST_K < SECURITY_V2_ACTIVATION_BLOCK) };
    let run = run_fixture(PRE_B0, LAST_K);
    let roots = digest(run.summaries.iter().map(|s| s.state_root.as_str()));
    let cps = digest(run.summaries.iter().filter_map(|s| s.checkpoint_root.as_deref()));
    let final_root = run.engine.status().unwrap().state_root;
    println!("PRE roots digest {roots}\nPRE checkpoints digest {cps}\nPRE final root {final_root}");
    assert_eq!(roots, GOLDEN_PRE_ROOTS_DIGEST);
    assert_eq!(cps, GOLDEN_PRE_CHECKPOINTS_DIGEST);
    assert_eq!(final_root, GOLDEN_PRE_FINAL_ROOT);

    // Legacy behaviour: only c1 (exact) and c6 (non-canonical `fill:06`) settled; no intent filled.
    let e = &run.engine;
    assert_eq!(e.get_balance("bob", "ALPHA").unwrap(), 2 * 9_975_000);
    assert_eq!(e.get_balance("solver1", "ALPHA").unwrap(), 0);
    assert!(e.get_token("ZWNAME").unwrap().is_some());
    assert!(e.get_token("CMBNAME").unwrap().is_some());
    assert_eq!(e.get_token("ALPHA").unwrap().unwrap().metadata.name, "AL\u{2060}PHA");
    assert_eq!(alpha_conserved(e), ALPHA_SUPPLY);
    assert_eq!(e.get_balance("dave", "LNCH").unwrap(), 28_800_000);

    // `fill.unmatched` is emitted pre-activation too (ungated): the roots above were recorded by
    // the code that had no such event, which proves it never reaches `state_root`/`checkpoint_root`.
    assert_eq!(unmatched(e, PRE_B0 + 2).len(), 7);
}

fn unmatched(e: &Engine, block_num: u64) -> Vec<EventRecord> {
    e.list_events_filtered(None, Some(block_num), Some("fill.unmatched"), None, 100)
        .unwrap()
}

fn read_order(e: &Engine, oid: u64) -> OrderRecord {
    let r = e.begin_read().unwrap();
    let t = r.open_table(ORDERS).unwrap();
    serde_json::from_slice(t.get(oid).unwrap().unwrap().value()).unwrap()
}

fn read_claim(e: &Engine, cid: u64) -> Option<ClaimRecord> {
    let r = e.begin_read().unwrap();
    let t = r.open_table(CLAIMS).unwrap();
    t.get(cid)
        .unwrap()
        .map(|v| serde_json::from_slice(v.value()).unwrap())
}

fn hp_index_len(e: &Engine, delegatee: &str) -> usize {
    let r = e.begin_read().unwrap();
    let t = r.open_table(HP_LAUNCHES_BY_DELEGATEE).unwrap();
    t.range((delegatee, "")..=(delegatee, "\u{10ffff}"))
        .unwrap()
        .count()
}

#[test]
fn security_v2_post_activation_rules() {
    let mut run = run_fixture(POST_B0, 1);
    let e = &run.engine;
    // Non-canonical claim memos (`+1`, `010000`) create no claim; invisible/combining names rejected.
    assert!(read_claim(e, 5).is_some());
    assert!(read_claim(e, 6).is_none());
    assert!(e.get_token("ZWNAME").unwrap().is_none());
    assert!(e.get_token("CMBNAME").unwrap().is_none());
    assert_eq!(hp_index_len(e, "carol"), 1);

    let step = |run: &mut FixtureRun, to_k: u64| {
        let from = run.summaries.len() as u64;
        for k in from..=to_k {
            let s = run
                .engine
                .apply_block(&mk_block(POST_B0 + k, fixture_ops(POST_B0, k)))
                .unwrap();
            run.summaries.push(s);
        }
    };

    // k=2: exact fill (c1) and overpayment (c2) settle; the other 7 fill transfers are traced.
    step(&mut run, 2);
    let e = &run.engine;
    assert_eq!(e.get_balance("bob", "ALPHA").unwrap(), 2 * 9_975_000);
    assert_eq!(read_claim(e, 2).unwrap().status, ClaimStatus::Filled);
    let ev = unmatched(e, POST_B0 + 2);
    let reasons: Vec<&str> = ev.iter().map(|x| x.details["reason"].as_str().unwrap()).collect();
    assert_eq!(
        reasons,
        vec![
            "fill must be paid in HIVE",
            "rejected: claim already filled",
            "rejected: fill sender/recipient does not match claim buyer/seller",
            "rejected: fill sender/recipient does not match claim buyer/seller",
            "rejected: fill amount below claim expected_hive",
            "non-canonical number in memo",
            "rejected: claim not found",
        ]
    );
    assert_eq!(ev[0].details["asset"], "HBD");
    assert_eq!(ev[0].details["claim_id"], 4);
    assert_eq!(ev[0].details["amount"], "10000");
    assert_eq!(ev[0].details["tx_id"], "fills-2");
    assert_eq!(ev[2].details["from"], "mallory");
    assert_eq!(ev[3].details["to"], "carol");

    // k=10: intent fill exactly at expiry_block is accepted; k=11 is too late for intent 2.
    step(&mut run, 9);
    assert_eq!(
        run.engine.list_intents(None, None, None, Some(IntentStatus::Open), 10).unwrap().len(),
        2
    );
    step(&mut run, 11);
    let e = &run.engine;
    assert_eq!(e.get_balance("solver1", "ALPHA").unwrap(), 997_500);
    assert_eq!(unmatched(e, POST_B0 + 11).len(), 1);
    assert_eq!(unmatched(e, POST_B0 + 11)[0].details["intent_id"], 2);

    // k=61 == claim.expires_block: the hook has not expired c3/c4/c5 yet; c3 pays on time.
    step(&mut run, 61);
    let e = &run.engine;
    assert_eq!(read_claim(e, 3).unwrap().status, ClaimStatus::Filled);
    assert_eq!(read_claim(e, 4).unwrap().status, ClaimStatus::Active);
    assert_eq!(read_claim(e, 5).unwrap().status, ClaimStatus::Active);
    assert_eq!(e.get_balance("bob", "ALPHA").unwrap(), 3 * 9_975_000);

    // k=62: the hook expires c4/c5 (tokens back to their orders) and, in the same block, the late
    // exact payment for c5 settles from order 2's unclaimed tokens: order 2 is filled, no double credit.
    let alice_before = run.engine.get_balance("alice", "ALPHA").unwrap();
    step(&mut run, 62);
    let e = &run.engine;
    assert_eq!(read_claim(e, 4).unwrap().status, ClaimStatus::Expired);
    assert_eq!(read_claim(e, 5).unwrap().status, ClaimStatus::Filled);
    let o2 = read_order(e, 2);
    assert_eq!((o2.sell_available, o2.sell_claimed, o2.status), (0, 0, OrderStatus::Filled));
    assert_eq!(e.get_balance("alice", "ALPHA").unwrap(), alice_before);
    assert_eq!(e.get_balance("bob", "ALPHA").unwrap(), 4 * 9_975_000);
    let late_ev = e
        .list_events_filtered(None, Some(POST_B0 + 62), Some("order.filled"), None, 10)
        .unwrap();
    assert_eq!(late_ev[0].details["late"], true);

    // k=70: late payment for c4 settles from order 1, which is still open with enough tokens.
    let o1_before = read_order(&run.engine, 1);
    step(&mut run, 70);
    let e = &run.engine;
    assert_eq!(read_claim(e, 4).unwrap().status, ClaimStatus::Filled);
    let o1 = read_order(e, 1);
    assert_eq!(o1.sell_available, o1_before.sell_available - 10_000_000);
    assert_eq!(o1.status, OrderStatus::Open);
    assert_eq!(e.get_balance("bob", "ALPHA").unwrap(), 5 * 9_975_000);

    // k=150: set_meta with U+2060 in the name is rejected.
    step(&mut run, 150);
    assert_eq!(run.engine.get_token("ALPHA").unwrap().unwrap().metadata.name, "");

    // HP launch finishes at k=28_801; the first delegation op after that prunes it from the index,
    // later delegation ops skip it, and the delegator's already-earned rewards stay claimable.
    step(&mut run, 28_804);
    assert_eq!(hp_index_len(&run.engine, "carol"), 1);
    step(&mut run, LAST_K);
    let e = &run.engine;
    assert_eq!(hp_index_len(e, "carol"), 0);
    assert_eq!(e.get_balance("dave", "LNCH").unwrap(), 28_800_000);
    assert_eq!(e.get_balance("frank", "LNCH").unwrap(), 0);
    let lnch = e.get_token("LNCH").unwrap().unwrap();
    assert_eq!(lnch.supply, 28_800_000);

    // Orders expired at b0 + 5000 and refunded: every ALPHA unit is accounted for.
    assert_eq!(alpha_conserved(e), ALPHA_SUPPLY);
    assert_ne!(
        run.engine.status().unwrap().state_root,
        GOLDEN_PRE_FINAL_ROOT,
        "sanity: different fixture block range"
    );
}

/// Claims and intents that straddle the activation block switch to the inclusive window cleanly.
#[test]
fn security_v2_activation_boundary_for_inclusive_expiry() {
    // Claims made at A - 60 expire at exactly A.
    let b0 = SECURITY_V2_ACTIVATION_BLOCK - 61;
    let dir = tempdir().unwrap();
    let e = Engine::open(dir.path().join("boundary.redb"), b0).unwrap();
    let ops = |k: u64| -> Vec<HiveTransaction> {
        match k {
            0 => tx(
                "setup".into(),
                vec![
                    hive("alice", TOKEN_CREATE_FEE_ACCOUNT, SYMBOL_RESERVE_HIVE_RAW, "hivedex:reserve:ALPHA"),
                    cj("alice", serde_json::json!({
                        "op": "token.create", "symbol": "ALPHA", "precision": 3,
                        "max_supply": "1000000000", "initial_supply": "1000000000", "mintable": false
                    })),
                    cj("alice", serde_json::json!({
                        "op": "order.create", "token": "ALPHA", "sell_amount": "100000000",
                        "want_hive": "100000", "expiry_block": b0 + 5_000
                    })),
                ],
            ),
            1 => tx(
                "claims".into(),
                vec![
                    hive("bob", CLAIM_FEE_ACCOUNT, 10, "hivedex:claim:1:10000"),
                    hive("bob", CLAIM_FEE_ACCOUNT, 10, "hivedex:claim:1:10000"),
                ],
            ),
            61 => tx("pay".into(), vec![hive("bob", "alice", 10_000, "hivedex:fill:1")]),
            _ => vec![],
        }
    };
    for k in 0..=61 {
        e.apply_block(&mk_block(b0 + k, ops(k))).unwrap();
    }
    assert_eq!(b0 + 61, SECURITY_V2_ACTIVATION_BLOCK);
    assert_eq!(read_claim(&e, 1).unwrap().expires_block, SECURITY_V2_ACTIVATION_BLOCK);
    assert_eq!(read_claim(&e, 1).unwrap().status, ClaimStatus::Filled);
    assert_eq!(read_claim(&e, 2).unwrap().status, ClaimStatus::Active);
    e.apply_block(&mk_block(b0 + 62, vec![])).unwrap();
    assert_eq!(read_claim(&e, 2).unwrap().status, ClaimStatus::Expired);
    assert_eq!(read_order(&e, 1).sell_claimed, 0);
}

/// From activation, `checkpoint_root` also commits to the `META` id counters and the nine consensus
/// index tables; before activation, changing them leaves the checkpoint untouched.
#[test]
fn security_v2_checkpoint_covers_meta_counters_and_index_tables() {
    let run = run_fixture(POST_B0, 1);
    let pre = SECURITY_V2_ACTIVATION_BLOCK - 1;
    let post = SECURITY_V2_ACTIVATION_BLOCK;
    let roots = |w: &WriteTransaction| {
        (
            compute_checkpoint_root(w, pre).unwrap(),
            compute_checkpoint_root(w, post).unwrap(),
        )
    };

    type Poke = fn(&WriteTransaction);
    let pokes: [(&str, Poke); 11] = [
        ("next_claim_id", |w| {
            w.open_table(META).unwrap().insert("next_claim_id", 99u64.to_be_bytes().as_slice()).unwrap();
        }),
        ("next_unstake_id", |w| {
            w.open_table(META).unwrap().insert("next_unstake_id", 99u64.to_be_bytes().as_slice()).unwrap();
        }),
        ("account_open_orders", |w| {
            w.open_table(ACCOUNT_OPEN_ORDERS).unwrap().insert("alice", 7u64).unwrap();
        }),
        ("account_open_intents", |w| {
            w.open_table(ACCOUNT_OPEN_INTENTS).unwrap().insert("alice", 7u64).unwrap();
        }),
        ("account_pending_unstakes", |w| {
            w.open_table(ACCOUNT_PENDING_UNSTAKES).unwrap().insert("alice:ALPHA", 1u64).unwrap();
        }),
        ("hp_launches_by_delegatee", |w| {
            w.open_table(HP_LAUNCHES_BY_DELEGATEE).unwrap().remove(("carol", "LNCH")).unwrap();
        }),
        ("stakers_by_symbol", |w| {
            w.open_table(STAKERS_BY_SYMBOL).unwrap().insert(("ALPHA", "zed"), ()).unwrap();
        }),
        ("open_orders_by_expiry", |w| {
            w.open_table(OPEN_ORDERS_BY_EXPIRY).unwrap().insert((1u64, 99u64), ()).unwrap();
        }),
        ("active_claims_by_expiry", |w| {
            w.open_table(ACTIVE_CLAIMS_BY_EXPIRY).unwrap().insert((1u64, 99u64), ()).unwrap();
        }),
        ("open_intents_by_expiry", |w| {
            w.open_table(OPEN_INTENTS_BY_EXPIRY).unwrap().insert((1u64, 99u64), ()).unwrap();
        }),
        ("pending_unstakes_by_unlock", |w| {
            w.open_table(PENDING_UNSTAKES_BY_UNLOCK).unwrap().insert((1u64, 99u64), ()).unwrap();
        }),
    ];
    for (name, poke) in pokes {
        let w = run.engine.begin_write().unwrap();
        let (pre_before, post_before) = roots(&w);
        assert_ne!(pre_before, post_before);
        poke(&w);
        let (pre_after, post_after) = roots(&w);
        assert_eq!(pre_before, pre_after, "{name} must not affect a pre-activation checkpoint");
        assert_ne!(post_before, post_after, "{name} must affect a post-activation checkpoint");
        w.abort().unwrap();
    }
    // `next_event_id` (non-consensus) stays out of both.
    let w = run.engine.begin_write().unwrap();
    let before = roots(&w);
    w.open_table(META).unwrap().insert("next_event_id", 999u64.to_be_bytes().as_slice()).unwrap();
    assert_eq!(before, roots(&w));
    w.abort().unwrap();
}

/// `token.create` with `hp_launch` counts the delegatee's active launches. From activation the
/// count judges each launch at the current block and prunes finished ones from the index.
#[test]
fn security_v2_active_launch_count_prunes_finished_launches() {
    let run = run_fixture(POST_B0, 1);
    let w = run.engine.begin_write().unwrap();
    // Make LNCH one active block short of finishing, with a live delegation.
    let mut tok = read_token_w(&w, "LNCH").unwrap().unwrap();
    let hp = tok.hp_launch.as_mut().unwrap();
    hp.active_blocks_elapsed = hp.duration_blocks - 1;
    hp.last_reward_block = POST_B0 + 1;
    hp.total_delegated_vests = 1_000_000;
    let b = serde_json::to_vec(&tok).unwrap();
    w.open_table(TOKENS).unwrap().insert("LNCH", b.as_slice()).unwrap();

    let mut m = OpMutations::default();
    // Legacy rule (stored state only): still counted as active, nothing pruned.
    assert_eq!(count_active_hp_launches_for_delegatee(&w, &mut m, "carol", POST_B0 - 1).unwrap(), 1);
    assert!(m.hp_launches_by_delegatee_del.is_empty());
    // SECURITY_V2 at a block where the launch has finished: not active, and pruned.
    assert_eq!(count_active_hp_launches_for_delegatee(&w, &mut m, "carol", POST_B0 + 2).unwrap(), 0);
    assert!(m
        .hp_launches_by_delegatee_del
        .contains(&("carol".to_string(), "LNCH".to_string())));
    w.abort().unwrap();
}
