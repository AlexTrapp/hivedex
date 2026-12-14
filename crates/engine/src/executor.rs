use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use hivedex_protocol::*;
use redb::{Database, ReadableTable, WriteTransaction};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::state::*;
use crate::store::*;

#[derive(Debug, Error)]
pub enum EngineError {
    #[error("storage error: {0}")]
    Storage(String),
    #[error("protocol error: {0}")]
    Protocol(#[from] ProtocolError),
    #[error("non-contiguous block: expected {expected}, got {got}")]
    NonContiguousBlock { expected: u64, got: u64 },
    #[error("execution rejected: {0}")]
    Rejected(String),
}

impl From<redb::Error> for EngineError {
    fn from(e: redb::Error) -> Self {
        EngineError::Storage(e.to_string())
    }
}
impl From<redb::DatabaseError> for EngineError {
    fn from(e: redb::DatabaseError) -> Self {
        EngineError::Storage(e.to_string())
    }
}
impl From<redb::TableError> for EngineError {
    fn from(e: redb::TableError) -> Self {
        EngineError::Storage(e.to_string())
    }
}
impl From<redb::TransactionError> for EngineError {
    fn from(e: redb::TransactionError) -> Self {
        EngineError::Storage(e.to_string())
    }
}
impl From<redb::StorageError> for EngineError {
    fn from(e: redb::StorageError) -> Self {
        EngineError::Storage(e.to_string())
    }
}
impl From<redb::CommitError> for EngineError {
    fn from(e: redb::CommitError) -> Self {
        EngineError::Storage(e.to_string())
    }
}

#[derive(Debug, Clone)]
pub struct BlockSummary {
    pub block_num: u64,
    pub state_root: String,
    pub checkpoint_root: Option<String>,
    pub ops_applied: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct OpMutations {
    balances: BTreeMap<String, u128>,
    lp_shares: BTreeMap<String, u128>,
    tokens: BTreeMap<String, TokenRecord>,
    reservations_set: BTreeMap<String, ReservationRecord>,
    reservations_del: BTreeSet<String>,
    pools: BTreeMap<String, PoolRecord>,
    orders: BTreeMap<u64, OrderRecord>,
    claims: BTreeMap<u64, ClaimRecord>,
    vaults: BTreeMap<String, VaultRecord>,
    vault_account_links: BTreeMap<String, String>,
    withdrawals: BTreeMap<u64, WithdrawalRecord>,
    indexers: BTreeMap<String, IndexerRecord>,
    reward_state: Option<RewardEpochState>,
    next_order_id: Option<u64>,
    next_claim_id: Option<u64>,
    next_burn_id: Option<u64>,
    events: Vec<(String, String, serde_json::Value)>,
}

pub struct Engine {
    db: Arc<Database>,
    genesis_block: u64,
}

impl Engine {
    pub fn open(path: impl AsRef<Path>, genesis_block: u64) -> Result<Self, EngineError> {
        if let Some(parent) = path.as_ref().parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| EngineError::Storage(e.to_string()))?;
            }
        }
        let db = Database::create(path)?;
        let engine = Self {
            db: Arc::new(db),
            genesis_block,
        };
        engine.init_tables()?;
        Ok(engine)
    }

    fn init_tables(&self) -> Result<(), EngineError> {
        let w = self.db.begin_write()?;
        {
            let mut meta = w.open_table(META)?;
            let _ = w.open_table(STATE_ROOTS)?;
            let _ = w.open_table(TOKENS)?;
            let _ = w.open_table(RESERVATIONS)?;
            let _ = w.open_table(BALANCES)?;
            let _ = w.open_table(POOLS)?;
            let _ = w.open_table(LP_SHARES)?;
            let _ = w.open_table(ORDERS)?;
            let _ = w.open_table(CLAIMS)?;
            let _ = w.open_table(VAULTS)?;
            let _ = w.open_table(VAULT_BY_ACCOUNT)?;
            let _ = w.open_table(WITHDRAWALS)?;
            let _ = w.open_table(WITNESS_LAST_BLOCK)?;
            let _ = w.open_table(INDEXERS)?;
            let _ = w.open_table(EVENTS)?;
            let _ = w.open_table(TX_RESULTS)?;

            if meta.get("genesis_block")?.is_none() {
                meta.insert("genesis_block", self.genesis_block.to_be_bytes().as_slice())?;
                let pre_genesis = self.genesis_block.saturating_sub(1);
                meta.insert("synced_block", pre_genesis.to_be_bytes().as_slice())?;
                let initial_root = blake3::hash(
                    format!("{PROTOCOL_ID}:{PROTOCOL_VERSION}:{}", self.genesis_block).as_bytes(),
                );
                meta.insert("state_root", initial_root.as_bytes().as_slice())?;
                meta.insert("checkpoint_root", initial_root.as_bytes().as_slice())?;
                meta.insert("op_count", 0u64.to_be_bytes().as_slice())?;
                meta.insert("next_order_id", 1u64.to_be_bytes().as_slice())?;
                meta.insert("next_claim_id", 1u64.to_be_bytes().as_slice())?;
                meta.insert("next_burn_id", 1u64.to_be_bytes().as_slice())?;
                meta.insert("next_event_id", 1u64.to_be_bytes().as_slice())?;

                let epoch = self.genesis_block / EPOCH_BLOCKS;
                let reward_state = RewardEpochState {
                    epoch,
                    epoch_start_block: epoch * EPOCH_BLOCKS,
                    epoch_end_block: (epoch + 1) * EPOCH_BLOCKS - 1,
                    recipient: NULL_ACCOUNT.to_string(),
                    total_hive_distributed: 0,
                };
                let bytes = serde_json::to_vec(&reward_state)
                    .map_err(|e| EngineError::Storage(e.to_string()))?;
                meta.insert("reward_state", bytes.as_slice())?;
            }
        }
        w.commit()?;
        Ok(())
    }

    pub fn genesis_block(&self) -> u64 {
        self.genesis_block
    }

    pub fn synced_block(&self) -> Result<u64, EngineError> {
        let r = self.db.begin_read()?;
        let meta = r.open_table(META)?;
        read_u64_meta(&meta, "synced_block")
    }

    pub fn status(&self) -> Result<NodeStatusSnapshot, EngineError> {
        let r = self.db.begin_read()?;
        let meta = r.open_table(META)?;
        Ok(NodeStatusSnapshot {
            protocol_id: PROTOCOL_ID.to_string(),
            version: PROTOCOL_VERSION.to_string(),
            genesis_block: read_u64_meta(&meta, "genesis_block")?,
            synced_block: read_u64_meta(&meta, "synced_block")?,
            state_root: hex::encode(read_bytes_meta(&meta, "state_root")?),
            checkpoint_root: hex::encode(read_bytes_meta(&meta, "checkpoint_root")?),
            op_count: read_u64_meta(&meta, "op_count")?,
        })
    }

    pub fn reward_state(&self) -> Result<RewardEpochState, EngineError> {
        let r = self.db.begin_read()?;
        let meta = r.open_table(META)?;
        let bytes = read_bytes_meta(&meta, "reward_state")?;
        serde_json::from_slice(&bytes).map_err(|e| EngineError::Storage(e.to_string()))
    }

    pub fn list_tokens(&self) -> Result<Vec<TokenRecord>, EngineError> {
        let r = self.db.begin_read()?;
        let t = r.open_table(TOKENS)?;
        let mut out = Vec::new();
        for entry in t.iter()? {
            let (_, v) = entry?;
            let rec: TokenRecord =
                serde_json::from_slice(v.value()).map_err(|e| EngineError::Storage(e.to_string()))?;
            out.push(rec);
        }
        Ok(out)
    }

    pub fn get_token(&self, symbol: &str) -> Result<Option<TokenRecord>, EngineError> {
        let r = self.db.begin_read()?;
        let t = r.open_table(TOKENS)?;
        match t.get(symbol)? {
            Some(v) => Ok(Some(
                serde_json::from_slice(v.value())
                    .map_err(|e| EngineError::Storage(e.to_string()))?,
            )),
            None => Ok(None),
        }
    }

    pub fn get_balance(&self, account: &str, symbol: &str) -> Result<u128, EngineError> {
        let r = self.db.begin_read()?;
        let t = r.open_table(BALANCES)?;
        let key = balance_key(account, symbol);
        Ok(t.get(key.as_str())?.map(|v| v.value()).unwrap_or(0))
    }

    pub fn list_account_balances(&self, account: &str) -> Result<BTreeMap<String, u128>, EngineError> {
        let r = self.db.begin_read()?;
        let t = r.open_table(BALANCES)?;
        let prefix = format!("{account}:");
        let mut out = BTreeMap::new();
        for entry in t.iter()? {
            let (k, v) = entry?;
            if let Some(sym) = k.value().strip_prefix(&prefix) {
                if v.value() > 0 {
                    out.insert(sym.to_string(), v.value());
                }
            }
        }
        Ok(out)
    }

    pub fn list_account_lp_shares(
        &self,
        account: &str,
    ) -> Result<BTreeMap<String, u128>, EngineError> {
        let r = self.db.begin_read()?;
        let t = r.open_table(LP_SHARES)?;
        let suffix = format!(":{account}");
        let mut out = BTreeMap::new();
        for entry in t.iter()? {
            let (k, v) = entry?;
            if let Some(pool_id) = k.value().strip_suffix(&suffix) {
                if v.value() > 0 {
                    out.insert(pool_id.to_string(), v.value());
                }
            }
        }
        Ok(out)
    }

    pub fn list_pools(&self) -> Result<Vec<PoolRecord>, EngineError> {
        let r = self.db.begin_read()?;
        let t = r.open_table(POOLS)?;
        let mut out = Vec::new();
        for entry in t.iter()? {
            let (_, v) = entry?;
            let rec: PoolRecord =
                serde_json::from_slice(v.value()).map_err(|e| EngineError::Storage(e.to_string()))?;
            out.push(rec);
        }
        Ok(out)
    }

    pub fn get_pool(&self, pool_id: &str) -> Result<Option<PoolRecord>, EngineError> {
        let r = self.db.begin_read()?;
        let t = r.open_table(POOLS)?;
        match t.get(pool_id)? {
            Some(v) => Ok(Some(
                serde_json::from_slice(v.value())
                    .map_err(|e| EngineError::Storage(e.to_string()))?,
            )),
            None => Ok(None),
        }
    }

    pub fn list_orders(
        &self,
        token_filter: Option<&str>,
        asset_filter: Option<L1Asset>,
        status_filter: Option<OrderStatus>,
    ) -> Result<Vec<OrderRecord>, EngineError> {
        let r = self.db.begin_read()?;
        let t = r.open_table(ORDERS)?;
        let mut out = Vec::new();
        for entry in t.iter()? {
            let (_, v) = entry?;
            let rec: OrderRecord =
                serde_json::from_slice(v.value()).map_err(|e| EngineError::Storage(e.to_string()))?;
            if let Some(tok) = token_filter {
                if rec.token != tok {
                    continue;
                }
            }
            if let Some(asset) = asset_filter {
                if rec.want_asset != asset {
                    continue;
                }
            }
            if let Some(st) = status_filter {
                if rec.status != st {
                    continue;
                }
            }
            out.push(rec);
        }
        Ok(out)
    }

    pub fn list_claims(&self, order_id: Option<u64>, active_only: bool) -> Result<Vec<ClaimRecord>, EngineError> {
        let r = self.db.begin_read()?;
        let t = r.open_table(CLAIMS)?;
        let mut out = Vec::new();
        for entry in t.iter()? {
            let (_, v) = entry?;
            let rec: ClaimRecord =
                serde_json::from_slice(v.value()).map_err(|e| EngineError::Storage(e.to_string()))?;
            if let Some(oid) = order_id {
                if rec.order_id != oid {
                    continue;
                }
            }
            if active_only && rec.status != ClaimStatus::Active {
                continue;
            }
            out.push(rec);
        }
        Ok(out)
    }

    pub fn list_vaults(&self) -> Result<Vec<(VaultRecord, u128, bool)>, EngineError> {
        let r = self.db.begin_read()?;
        let vt = r.open_table(VAULTS)?;
        let tt = r.open_table(TOKENS)?;
        let mut out = Vec::new();
        for entry in vt.iter()? {
            let (_, v) = entry?;
            let vault: VaultRecord =
                serde_json::from_slice(v.value()).map_err(|e| EngineError::Storage(e.to_string()))?;
            let l2_supply = match tt.get(vault.symbol.as_str())? {
                Some(tv) => {
                    let tok: TokenRecord = serde_json::from_slice(tv.value())
                        .map_err(|e| EngineError::Storage(e.to_string()))?;
                    tok.supply
                }
                None => 0,
            };
            let required = l2_supply.saturating_add(vault.pending_withdrawals_total);
            let solvent = vault.tracked_l1_balance >= required;
            out.push((vault, l2_supply, solvent));
        }
        Ok(out)
    }

    pub fn list_withdrawals(&self, symbol: &str) -> Result<Vec<WithdrawalRecord>, EngineError> {
        let r = self.db.begin_read()?;
        let t = r.open_table(WITHDRAWALS)?;
        let mut out = Vec::new();
        for entry in t.iter()? {
            let (_, v) = entry?;
            let rec: WithdrawalRecord =
                serde_json::from_slice(v.value()).map_err(|e| EngineError::Storage(e.to_string()))?;
            if rec.symbol == symbol {
                out.push(rec);
            }
        }
        out.reverse();
        Ok(out)
    }

    pub fn list_indexers(&self) -> Result<Vec<(IndexerRecord, bool)>, EngineError> {
        let r = self.db.begin_read()?;
        let meta = r.open_table(META)?;
        let synced = read_u64_meta(&meta, "synced_block")?;
        let cur_epoch = synced / EPOCH_BLOCKS;
        let min_epoch = cur_epoch.saturating_sub(HEARTBEAT_WINDOW_EPOCHS.saturating_sub(1));
        let witness_tbl = r.open_table(WITNESS_LAST_BLOCK)?;
        let idx_tbl = r.open_table(INDEXERS)?;
        let mut out = Vec::new();
        for entry in idx_tbl.iter()? {
            let (_, v) = entry?;
            let rec: IndexerRecord =
                serde_json::from_slice(v.value()).map_err(|e| EngineError::Storage(e.to_string()))?;
            let recent_hbs = rec
                .heartbeat_epochs
                .iter()
                .filter(|&&e| e >= min_epoch)
                .count() as u64;
            let witness_ok = witness_tbl
                .get(rec.account.as_str())?
                .map(|b| synced.saturating_sub(b.value()) <= WITNESS_LOOKBACK_BLOCKS)
                .unwrap_or(false);
            let eligible = witness_ok && recent_hbs >= HEARTBEAT_MIN_EPOCHS;
            out.push((rec, eligible));
        }
        Ok(out)
    }

    pub fn list_events(
        &self,
        account: Option<&str>,
        block_num: Option<u64>,
        limit: usize,
    ) -> Result<Vec<EventRecord>, EngineError> {
        let r = self.db.begin_read()?;
        let t = r.open_table(EVENTS)?;
        let mut out = Vec::new();
        let cap = limit.clamp(1, 200);
        for entry in t.iter()?.rev() {
            let (_, v) = entry?;
            let rec: EventRecord =
                serde_json::from_slice(v.value()).map_err(|e| EngineError::Storage(e.to_string()))?;
            if let Some(acct) = account {
                if rec.actor != acct {
                    continue;
                }
            }
            if let Some(bn) = block_num {
                if rec.block_num != bn {
                    continue;
                }
            }
            out.push(rec);
            if out.len() >= cap {
                break;
            }
        }
        Ok(out)
    }

    pub fn get_tx_results(&self, tx_id: &str) -> Result<Option<Vec<TxOpResult>>, EngineError> {
        let r = self.db.begin_read()?;
        let t = r.open_table(TX_RESULTS)?;
        match t.get(tx_id)? {
            Some(v) => Ok(Some(
                serde_json::from_slice(v.value())
                    .map_err(|e| EngineError::Storage(e.to_string()))?,
            )),
            None => Ok(None),
        }
    }

    /// Deterministically apply a single irreversible Hive L1 block inside one ACID transaction.
    pub fn apply_block(&self, block: &HiveBlock) -> Result<BlockSummary, EngineError> {
        let w = self.db.begin_write()?;
        let expected = {
            let meta = w.open_table(META)?;
            read_u64_meta(&meta, "synced_block")? + 1
        };
        if block.block_num != expected {
            return Err(EngineError::NonContiguousBlock {
                expected,
                got: block.block_num,
            });
        }

        let prev_root = {
            let meta = w.open_table(META)?;
            read_bytes_meta(&meta, "state_root")?
        };
        let mut hasher = blake3::Hasher::new();
        hasher.update(&prev_root);
        hasher.update(&block.block_num.to_be_bytes());

        // 1. Record Hive L1 witness header for Sybil-proof indexer eligibility.
        if !block.witness.is_empty() {
            let mut wt = w.open_table(WITNESS_LAST_BLOCK)?;
            wt.insert(block.witness.as_str(), block.block_num)?;
        }

        // 2. Deterministic block-start hooks (expirations & epoch reward recipient selection).
        let hook_muts = run_block_start_hooks(&w, block)?;
        apply_mutations(&w, &hook_muts, block.block_num, "__block__", 0, &mut hasher)?;

        // 3. Process transactions and operations in canonical (tx_idx, op_idx) order.
        let mut ops_applied: u64 = 0;
        for tx in &block.transactions {
            let mut tx_results: Vec<TxOpResult> = Vec::new();
            for (op_idx, op) in tx.operations.iter().enumerate() {
                let op_idx_u32 = op_idx as u32;
                match op {
                    HiveOperation::CustomJson(cj) => match parse_custom_json(cj) {
                        Ok(None) => {}
                        Err(e) => {
                            tx_results.push(TxOpResult {
                                block_num: block.block_num,
                                op_index: op_idx_u32,
                                op_kind: "custom_json".into(),
                                ok: false,
                                error: Some(e.to_string()),
                                event_ids: vec![],
                            });
                        }
                        Ok(Some(parsed)) => {
                            let kind = op_kind_name(&parsed.op).to_string();
                            match execute_protocol_op(&w, block.block_num, &parsed) {
                                Ok(muts) => {
                                    let event_ids = apply_mutations(
                                        &w,
                                        &muts,
                                        block.block_num,
                                        &tx.tx_id,
                                        op_idx_u32,
                                        &mut hasher,
                                    )?;
                                    ops_applied += 1;
                                    tx_results.push(TxOpResult {
                                        block_num: block.block_num,
                                        op_index: op_idx_u32,
                                        op_kind: kind,
                                        ok: true,
                                        error: None,
                                        event_ids,
                                    });
                                }
                                Err(e) => {
                                    tx_results.push(TxOpResult {
                                        block_num: block.block_num,
                                        op_index: op_idx_u32,
                                        op_kind: kind,
                                        ok: false,
                                        error: Some(e.to_string()),
                                        event_ids: vec![],
                                    });
                                }
                            }
                        }
                    },
                    HiveOperation::Transfer(tr) => {
                        match execute_l1_transfer(&w, block.block_num, tr) {
                            Ok(Some((kind, muts))) => {
                                let event_ids = apply_mutations(
                                    &w,
                                    &muts,
                                    block.block_num,
                                    &tx.tx_id,
                                    op_idx_u32,
                                    &mut hasher,
                                )?;
                                ops_applied += 1;
                                tx_results.push(TxOpResult {
                                    block_num: block.block_num,
                                    op_index: op_idx_u32,
                                    op_kind: kind,
                                    ok: true,
                                    error: None,
                                    event_ids,
                                });
                            }
                            Ok(None) => {}
                            Err(e) => {
                                tx_results.push(TxOpResult {
                                    block_num: block.block_num,
                                    op_index: op_idx_u32,
                                    op_kind: "l1.transfer".into(),
                                    ok: false,
                                    error: Some(e.to_string()),
                                    event_ids: vec![],
                                });
                            }
                        }
                    }
                    HiveOperation::Other => {}
                }
            }
            if !tx_results.is_empty() {
                let mut tr_tbl = w.open_table(TX_RESULTS)?;
                let bytes = serde_json::to_vec(&tx_results)
                    .map_err(|e| EngineError::Storage(e.to_string()))?;
                tr_tbl.insert(tx.tx_id.as_str(), bytes.as_slice())?;
            }
        }

        // 4. Finalize rolling state_root and periodic checkpoint_root.
        let new_root = hasher.finalize();
        let checkpoint_root = if block.block_num.is_multiple_of(CHECKPOINT_INTERVAL) {
            let cp = compute_checkpoint_root(&w)?;
            let mut meta = w.open_table(META)?;
            meta.insert("checkpoint_root", cp.as_bytes().as_slice())?;
            Some(hex::encode(cp.as_bytes()))
        } else {
            None
        };

        {
            let mut meta = w.open_table(META)?;
            meta.insert("synced_block", block.block_num.to_be_bytes().as_slice())?;
            meta.insert("state_root", new_root.as_bytes().as_slice())?;
            let old_ops = read_u64_meta(&meta, "op_count")?;
            meta.insert("op_count", (old_ops + ops_applied).to_be_bytes().as_slice())?;
        }
        {
            let mut roots = w.open_table(STATE_ROOTS)?;
            roots.insert(block.block_num, new_root.as_bytes().as_slice())?;
            let prune_before = block.block_num.saturating_sub(500);
            let to_prune: Vec<u64> = roots
                .range(..prune_before)?
                .filter_map(|e| e.ok().map(|(k, _)| k.value()))
                .collect();
            for k in to_prune {
                roots.remove(k)?;
            }
        }

        w.commit()?;
        Ok(BlockSummary {
            block_num: block.block_num,
            state_root: hex::encode(new_root.as_bytes()),
            checkpoint_root,
            ops_applied,
        })
    }
}

// ---------------------------------------------------------------------------
// Block-start hooks (expirations & epoch indexer reward selection)
// ---------------------------------------------------------------------------

fn run_block_start_hooks(
    w: &WriteTransaction,
    block: &HiveBlock,
) -> Result<OpMutations, EngineError> {
    let mut m = OpMutations::default();
    let bn = block.block_num;

    // A. Expire stale symbol reservations.
    {
        let res_tbl = w.open_table(RESERVATIONS)?;
        for entry in res_tbl.iter()? {
            let (k, v) = entry?;
            let rec: ReservationRecord =
                serde_json::from_slice(v.value()).map_err(|e| EngineError::Storage(e.to_string()))?;
            if rec.expires_block < bn {
                m.reservations_del.insert(k.value().to_string());
            }
        }
    }

    // B. Expire stale active claims -> return tokens to parent order (or seller if order closed/expired).
    let mut order_cache: BTreeMap<u64, OrderRecord> = BTreeMap::new();
    let mut bal_deltas: BTreeMap<String, u128> = BTreeMap::new();
    {
        let claims_tbl = w.open_table(CLAIMS)?;
        let orders_tbl = w.open_table(ORDERS)?;
        for entry in claims_tbl.iter()? {
            let (_, v) = entry?;
            let mut claim: ClaimRecord =
                serde_json::from_slice(v.value()).map_err(|e| EngineError::Storage(e.to_string()))?;
            if claim.status == ClaimStatus::Active && claim.expires_block < bn {
                claim.status = ClaimStatus::Expired;
                let order = match order_cache.get_mut(&claim.order_id) {
                    Some(o) => o,
                    None => {
                        let ov = orders_tbl
                            .get(claim.order_id)?
                            .ok_or_else(|| EngineError::Storage("missing parent order".into()))?;
                        let o: OrderRecord = serde_json::from_slice(ov.value())
                            .map_err(|e| EngineError::Storage(e.to_string()))?;
                        order_cache.insert(claim.order_id, o);
                        order_cache.get_mut(&claim.order_id).unwrap()
                    }
                };
                order.sell_claimed = order.sell_claimed.saturating_sub(claim.token_amount);
                if order.status == OrderStatus::Open && order.expiry_block >= bn {
                    order.sell_available = order.sell_available.saturating_add(claim.token_amount);
                } else {
                    // Refund directly to seller if parent order was already cancelled or expired.
                    let bk = balance_key(&order.seller, &order.token);
                    let cur = match bal_deltas.get(&bk) {
                        Some(&v) => v,
                        None => read_balance_w(w, &order.seller, &order.token)?,
                    };
                    bal_deltas.insert(bk, cur.saturating_add(claim.token_amount));
                }
                m.events.push((
                    "order.claim_expired".into(),
                    claim.buyer.clone(),
                    serde_json::json!({
                        "claim_id": claim.claim_id,
                        "order_id": claim.order_id,
                        "token_amount": claim.token_amount.to_string(),
                    }),
                ));
                m.claims.insert(claim.claim_id, claim);
            }
        }
    }

    // C. Expire open orders whose expiry_block < bn.
    {
        let orders_tbl = w.open_table(ORDERS)?;
        for entry in orders_tbl.iter()? {
            let (k, v) = entry?;
            let oid = k.value();
            let mut order = match order_cache.remove(&oid) {
                Some(o) => o,
                None => serde_json::from_slice(v.value())
                    .map_err(|e| EngineError::Storage(e.to_string()))?,
            };
            let mut changed = m.claims.values().any(|c| c.order_id == oid);
            if order.status == OrderStatus::Open && order.expiry_block < bn {
                let refund = order.sell_available;
                order.sell_available = 0;
                order.status = OrderStatus::Expired;
                if refund > 0 {
                    let bk = balance_key(&order.seller, &order.token);
                    let cur = match bal_deltas.get(&bk) {
                        Some(&v) => v,
                        None => read_balance_w(w, &order.seller, &order.token)?,
                    };
                    bal_deltas.insert(bk, cur.saturating_add(refund));
                }
                changed = true;
            }
            if changed {
                m.orders.insert(oid, order);
            }
        }
    }
    for (bk, val) in bal_deltas {
        m.balances.insert(bk, val);
    }

    // D. Epoch boundary: deterministically select the Indexer Reward Recipient.
    let cur_epoch = bn / EPOCH_BLOCKS;
    let cur_reward = read_reward_state_w(w)?;
    if cur_epoch > cur_reward.epoch {
        let min_epoch = cur_epoch.saturating_sub(HEARTBEAT_WINDOW_EPOCHS);
        let witness_tbl = w.open_table(WITNESS_LAST_BLOCK)?;
        let idx_tbl = w.open_table(INDEXERS)?;

        // Collect (account, weight) in deterministic BTree order.
        let mut eligible: Vec<(String, u64)> = Vec::new();
        let mut total_weight: u64 = 0;
        for entry in idx_tbl.iter()? {
            let (_, v) = entry?;
            let rec: IndexerRecord =
                serde_json::from_slice(v.value()).map_err(|e| EngineError::Storage(e.to_string()))?;
            let witness_ok = witness_tbl
                .get(rec.account.as_str())?
                .map(|b| bn.saturating_sub(b.value()) <= WITNESS_LOOKBACK_BLOCKS)
                .unwrap_or(false);
            if !witness_ok {
                continue;
            }
            let weight = rec
                .heartbeat_epochs
                .iter()
                .filter(|&&e| e >= min_epoch && e < cur_epoch)
                .count() as u64;
            if weight >= HEARTBEAT_MIN_EPOCHS {
                total_weight = total_weight.saturating_add(weight);
                eligible.push((rec.account, weight));
            }
        }

        let recipient = if total_weight == 0 {
            NULL_ACCOUNT.to_string()
        } else {
            let mut h = blake3::Hasher::new();
            h.update(block.block_id.as_bytes());
            h.update(b"hivedex-indexer-reward");
            let digest = h.finalize();
            let roll = u64::from_be_bytes(digest.as_bytes()[0..8].try_into().unwrap()) % total_weight;
            let mut acc = 0u64;
            let mut chosen = NULL_ACCOUNT.to_string();
            for (acct, w_val) in eligible {
                acc += w_val;
                if roll < acc {
                    chosen = acct;
                    break;
                }
            }
            chosen
        };

        m.reward_state = Some(RewardEpochState {
            epoch: cur_epoch,
            epoch_start_block: cur_epoch * EPOCH_BLOCKS,
            epoch_end_block: (cur_epoch + 1) * EPOCH_BLOCKS - 1,
            recipient: recipient.clone(),
            total_hive_distributed: cur_reward.total_hive_distributed,
        });
        m.events.push((
            "rewards.epoch_rotated".into(),
            recipient.clone(),
            serde_json::json!({
                "epoch": cur_epoch,
                "recipient": recipient,
                "total_weight": total_weight,
            }),
        ));
    }

    Ok(m)
}

// ---------------------------------------------------------------------------
// Custom JSON protocol operations
// ---------------------------------------------------------------------------

fn execute_protocol_op(
    w: &WriteTransaction,
    block_num: u64,
    parsed: &ParsedCustomJson,
) -> Result<OpMutations, EngineError> {
    let sender = parsed.sender.as_str();
    let mut m = OpMutations::default();

    match &parsed.op {
        ProtocolOp::TokenCreate {
            symbol,
            precision,
            max_supply,
            mintable,
            mode,
            backing_asset,
            vault_account,
            withdraw_fee_bps,
            metadata,
        } => {
            let sym = symbol.as_str();
            if read_token_w(w, sym)?.is_some() {
                return Err(EngineError::Rejected("token already exists".into()));
            }
            let res = read_reservation_w(w, sym)?
                .ok_or_else(|| EngineError::Rejected("symbol not reserved (send 50 HIVE first)".into()))?;
            if res.reserver != sender {
                return Err(EngineError::Rejected("symbol reserved by another account".into()));
            }
            if res.expires_block < block_num {
                return Err(EngineError::Rejected("symbol reservation expired".into()));
            }
            if *max_supply == 0 || *max_supply > MAX_SUPPLY_CAP {
                return Err(EngineError::Rejected("invalid max_supply".into()));
            }
            if *precision > MAX_TOKEN_PRECISION {
                return Err(EngineError::Rejected("precision exceeds max 8".into()));
            }

            let (final_precision, final_mintable) = match mode {
                TokenMode::Standard => (*precision, *mintable),
                TokenMode::L1Backed => {
                    let asset = backing_asset.ok_or_else(|| {
                        EngineError::Rejected("l1_backed requires backing_asset".into())
                    })?;
                    let vault_acct = vault_account.as_ref().ok_or_else(|| {
                        EngineError::Rejected("l1_backed requires vault_account".into())
                    })?;
                    let wfee = withdraw_fee_bps.unwrap_or(0);
                    if wfee > MAX_VAULT_WITHDRAW_FEE_BPS {
                        return Err(EngineError::Rejected("withdraw_fee_bps exceeds 100".into()));
                    }
                    let vak = vault_account_key(vault_acct.as_str(), asset.as_str());
                    if read_vault_symbol_by_account_w(w, &vak)?.is_some() {
                        return Err(EngineError::Rejected(
                            "vault_account already bound to a token for this asset".into(),
                        ));
                    }
                    m.vaults.insert(
                        sym.to_string(),
                        VaultRecord {
                            symbol: sym.to_string(),
                            backing_asset: asset,
                            vault_account: vault_acct.as_str().to_string(),
                            withdraw_fee_bps: wfee,
                            tracked_l1_balance: 0,
                            pending_withdrawals_total: 0,
                            pending_withdrawals_count: 0,
                            fulfilled_count: 0,
                            total_payout_blocks: 0,
                        },
                    );
                    m.vault_account_links.insert(vak, sym.to_string());
                    (HIVE_L1_PRECISION, false)
                }
            };

            let meta = metadata.clone().unwrap_or(TokenMetadata {
                name: sym.to_string(),
                icon_url: String::new(),
                website: String::new(),
                description: String::new(),
            });
            m.tokens.insert(
                sym.to_string(),
                TokenRecord {
                    symbol: sym.to_string(),
                    issuer: sender.to_string(),
                    precision: final_precision,
                    max_supply: *max_supply,
                    supply: 0,
                    mintable: final_mintable,
                    mode: *mode,
                    created_block: block_num,
                    metadata: meta,
                },
            );
            m.reservations_del.insert(sym.to_string());
            m.events.push((
                "token.created".into(),
                sender.to_string(),
                serde_json::json!({ "symbol": sym, "mode": mode }),
            ));
        }

        ProtocolOp::TokenIssue {
            symbol,
            to,
            amount,
            memo,
        } => {
            if *amount == 0 {
                return Err(EngineError::Rejected("amount must be > 0".into()));
            }
            let mut tok = read_token_w(w, symbol.as_str())?
                .ok_or_else(|| EngineError::Rejected("token not found".into()))?;
            if tok.issuer != sender {
                return Err(EngineError::Rejected("only issuer can issue".into()));
            }
            if tok.mode != TokenMode::Standard || !tok.mintable {
                return Err(EngineError::Rejected("token is not manually mintable".into()));
            }
            let new_supply = tok
                .supply
                .checked_add(*amount)
                .ok_or(ProtocolError::Overflow)?;
            if new_supply > tok.max_supply {
                return Err(EngineError::Rejected("exceeds max_supply".into()));
            }
            tok.supply = new_supply;
            let to_bal = read_balance_w(w, to.as_str(), symbol.as_str())?
                .checked_add(*amount)
                .ok_or(ProtocolError::Overflow)?;
            m.tokens.insert(tok.symbol.clone(), tok);
            m.balances
                .insert(balance_key(to.as_str(), symbol.as_str()), to_bal);
            m.events.push((
                "token.issued".into(),
                sender.to_string(),
                serde_json::json!({
                    "symbol": symbol.as_str(),
                    "to": to.as_str(),
                    "amount": amount.to_string(),
                    "memo": memo,
                }),
            ));
        }

        ProtocolOp::TokenRenounceMint { symbol } => {
            let mut tok = read_token_w(w, symbol.as_str())?
                .ok_or_else(|| EngineError::Rejected("token not found".into()))?;
            if tok.issuer != sender {
                return Err(EngineError::Rejected("only issuer can renounce mint".into()));
            }
            tok.mintable = false;
            m.tokens.insert(tok.symbol.clone(), tok);
            m.events.push((
                "token.mint_renounced".into(),
                sender.to_string(),
                serde_json::json!({ "symbol": symbol.as_str() }),
            ));
        }

        ProtocolOp::TokenTransfer {
            symbol,
            to,
            amount,
            memo,
        } => {
            if *amount == 0 {
                return Err(EngineError::Rejected("amount must be > 0".into()));
            }
            if to.as_str() == sender {
                return Err(EngineError::Rejected("cannot transfer to self".into()));
            }
            if read_token_w(w, symbol.as_str())?.is_none() {
                return Err(EngineError::Rejected("token not found".into()));
            }
            let from_bal = read_balance_w(w, sender, symbol.as_str())?;
            if from_bal < *amount {
                return Err(EngineError::Rejected("insufficient balance".into()));
            }
            let to_bal = read_balance_w(w, to.as_str(), symbol.as_str())?
                .checked_add(*amount)
                .ok_or(ProtocolError::Overflow)?;
            m.balances
                .insert(balance_key(sender, symbol.as_str()), from_bal - *amount);
            m.balances
                .insert(balance_key(to.as_str(), symbol.as_str()), to_bal);
            m.events.push((
                "token.transferred".into(),
                sender.to_string(),
                serde_json::json!({
                    "symbol": symbol.as_str(),
                    "to": to.as_str(),
                    "amount": amount.to_string(),
                    "memo": memo,
                }),
            ));
        }

        ProtocolOp::TokenBurn {
            symbol,
            amount,
            memo,
        } => {
            if *amount == 0 {
                return Err(EngineError::Rejected("amount must be > 0".into()));
            }
            let mut tok = read_token_w(w, symbol.as_str())?
                .ok_or_else(|| EngineError::Rejected("token not found".into()))?;
            let from_bal = read_balance_w(w, sender, symbol.as_str())?;
            if from_bal < *amount {
                return Err(EngineError::Rejected("insufficient balance".into()));
            }
            m.balances
                .insert(balance_key(sender, symbol.as_str()), from_bal - *amount);

            if tok.mode == TokenMode::L1Backed {
                let mut vault = read_vault_w(w, symbol.as_str())?
                    .ok_or_else(|| EngineError::Storage("missing vault record".into()))?;
                let fee = compute_bps_ceil(*amount, vault.withdraw_fee_bps)?;
                if fee >= *amount {
                    return Err(EngineError::Rejected("burn amount too small after fee".into()));
                }
                let net_l1 = *amount - fee;
                tok.supply = tok
                    .supply
                    .checked_sub(net_l1)
                    .ok_or(ProtocolError::Overflow)?;
                if fee > 0 {
                    let vbal = read_balance_w(w, &vault.vault_account, symbol.as_str())?
                        .checked_add(fee)
                        .ok_or(ProtocolError::Overflow)?;
                    m.balances
                        .insert(balance_key(&vault.vault_account, symbol.as_str()), vbal);
                }
                let burn_id = read_meta_u64_w(w, "next_burn_id")?;
                m.next_burn_id = Some(burn_id + 1);
                vault.pending_withdrawals_total = vault
                    .pending_withdrawals_total
                    .checked_add(net_l1)
                    .ok_or(ProtocolError::Overflow)?;
                vault.pending_withdrawals_count += 1;
                let wrec = WithdrawalRecord {
                    burn_id,
                    symbol: tok.symbol.clone(),
                    account: sender.to_string(),
                    backing_asset: vault.backing_asset,
                    gross_amount: *amount,
                    fee_amount: fee,
                    net_l1_amount: net_l1,
                    memo: memo.clone(),
                    created_block: block_num,
                    fulfilled_block: None,
                    status: WithdrawalStatus::Pending,
                };
                m.vaults.insert(vault.symbol.clone(), vault);
                m.withdrawals.insert(burn_id, wrec);
                m.tokens.insert(tok.symbol.clone(), tok);
                m.events.push((
                    "vault.withdrawal_queued".into(),
                    sender.to_string(),
                    serde_json::json!({
                        "burn_id": burn_id,
                        "symbol": symbol.as_str(),
                        "net_l1_amount": net_l1.to_string(),
                        "fee_amount": fee.to_string(),
                    }),
                ));
            } else {
                tok.supply = tok
                    .supply
                    .checked_sub(*amount)
                    .ok_or(ProtocolError::Overflow)?;
                m.tokens.insert(tok.symbol.clone(), tok);
                m.events.push((
                    "token.burned".into(),
                    sender.to_string(),
                    serde_json::json!({
                        "symbol": symbol.as_str(),
                        "amount": amount.to_string(),
                        "memo": memo,
                    }),
                ));
            }
        }

        ProtocolOp::TokenSetMeta { symbol, metadata } => {
            let mut tok = read_token_w(w, symbol.as_str())?
                .ok_or_else(|| EngineError::Rejected("token not found".into()))?;
            if tok.issuer != sender {
                return Err(EngineError::Rejected("only issuer can set metadata".into()));
            }
            tok.metadata = metadata.clone();
            m.tokens.insert(tok.symbol.clone(), tok);
            m.events.push((
                "token.meta_updated".into(),
                sender.to_string(),
                serde_json::json!({ "symbol": symbol.as_str() }),
            ));
        }

        ProtocolOp::PoolCreate {
            token_a,
            token_b,
            amount_a,
            amount_b,
            total_fee_bps,
        } => {
            if !ALLOWED_FEE_TIERS.contains(total_fee_bps) {
                return Err(EngineError::Rejected("fee tier must be 10, 50, or 100 bps".into()));
            }
            let (pool_id, canon_a, canon_b, swapped) = PoolId::canonical(token_a, token_b)?;
            let (amt_a, amt_b) = if swapped {
                (*amount_b, *amount_a)
            } else {
                (*amount_a, *amount_b)
            };
            if read_token_w(w, canon_a.as_str())?.is_none()
                || read_token_w(w, canon_b.as_str())?.is_none()
            {
                return Err(EngineError::Rejected("both tokens must exist".into()));
            }
            if read_pool_w(w, pool_id.as_str())?.is_some() {
                return Err(EngineError::Rejected("pool already exists".into()));
            }
            let bal_a = read_balance_w(w, sender, canon_a.as_str())?;
            let bal_b = read_balance_w(w, sender, canon_b.as_str())?;
            if bal_a < amt_a || bal_b < amt_b {
                return Err(EngineError::Rejected("insufficient balance".into()));
            }
            let (creator_lp, locked_lp) = compute_initial_lp(amt_a, amt_b)?;
            let total_lp = creator_lp + locked_lp;

            m.balances
                .insert(balance_key(sender, canon_a.as_str()), bal_a - amt_a);
            m.balances
                .insert(balance_key(sender, canon_b.as_str()), bal_b - amt_b);
            m.lp_shares
                .insert(lp_key(pool_id.as_str(), NULL_ACCOUNT), locked_lp);
            m.lp_shares
                .insert(lp_key(pool_id.as_str(), sender), creator_lp);
            m.pools.insert(
                pool_id.as_str().to_string(),
                PoolRecord {
                    pool_id: pool_id.as_str().to_string(),
                    token_a: canon_a.as_str().to_string(),
                    token_b: canon_b.as_str().to_string(),
                    reserve_a: amt_a,
                    reserve_b: amt_b,
                    total_lp_shares: total_lp,
                    total_fee_bps: *total_fee_bps,
                    cumulative_vol_a: 0,
                    cumulative_vol_b: 0,
                    cumulative_lp_fees_a: 0,
                    cumulative_lp_fees_b: 0,
                    created_block: block_num,
                },
            );
            m.events.push((
                "pool.created".into(),
                sender.to_string(),
                serde_json::json!({
                    "pool_id": pool_id.as_str(),
                    "reserve_a": amt_a.to_string(),
                    "reserve_b": amt_b.to_string(),
                    "total_fee_bps": total_fee_bps,
                    "creator_lp": creator_lp.to_string(),
                }),
            ));
        }

        ProtocolOp::PoolAddLiquidity {
            pool_id,
            amount_a_desired,
            amount_b_desired,
            min_a,
            min_b,
            max_block,
        } => {
            if block_num > *max_block {
                return Err(EngineError::Rejected("deadline expired".into()));
            }
            let mut pool = read_pool_w(w, pool_id.as_str())?
                .ok_or_else(|| EngineError::Rejected("pool not found".into()))?;
            let res = compute_add_liquidity(
                pool.reserve_a,
                pool.reserve_b,
                pool.total_lp_shares,
                *amount_a_desired,
                *amount_b_desired,
                *min_a,
                *min_b,
            )?;
            let bal_a = read_balance_w(w, sender, &pool.token_a)?;
            let bal_b = read_balance_w(w, sender, &pool.token_b)?;
            if bal_a < res.used_a || bal_b < res.used_b {
                return Err(EngineError::Rejected("insufficient balance".into()));
            }
            let cur_lp = read_lp_w(w, pool_id.as_str(), sender)?;
            pool.reserve_a = pool
                .reserve_a
                .checked_add(res.used_a)
                .ok_or(ProtocolError::Overflow)?;
            pool.reserve_b = pool
                .reserve_b
                .checked_add(res.used_b)
                .ok_or(ProtocolError::Overflow)?;
            pool.total_lp_shares = pool
                .total_lp_shares
                .checked_add(res.lp_minted)
                .ok_or(ProtocolError::Overflow)?;

            m.balances
                .insert(balance_key(sender, &pool.token_a), bal_a - res.used_a);
            m.balances
                .insert(balance_key(sender, &pool.token_b), bal_b - res.used_b);
            m.lp_shares
                .insert(lp_key(pool_id.as_str(), sender), cur_lp + res.lp_minted);
            m.pools.insert(pool.pool_id.clone(), pool);
            m.events.push((
                "pool.liquidity_added".into(),
                sender.to_string(),
                serde_json::json!({
                    "pool_id": pool_id.as_str(),
                    "used_a": res.used_a.to_string(),
                    "used_b": res.used_b.to_string(),
                    "lp_minted": res.lp_minted.to_string(),
                }),
            ));
        }

        ProtocolOp::PoolRemoveLiquidity {
            pool_id,
            lp_shares,
            min_a,
            min_b,
            max_block,
        } => {
            if block_num > *max_block {
                return Err(EngineError::Rejected("deadline expired".into()));
            }
            let mut pool = read_pool_w(w, pool_id.as_str())?
                .ok_or_else(|| EngineError::Rejected("pool not found".into()))?;
            let cur_lp = read_lp_w(w, pool_id.as_str(), sender)?;
            if cur_lp < *lp_shares {
                return Err(EngineError::Rejected("insufficient lp shares".into()));
            }
            let (out_a, out_b) = compute_remove_liquidity(
                pool.reserve_a,
                pool.reserve_b,
                pool.total_lp_shares,
                *lp_shares,
                *min_a,
                *min_b,
            )?;
            let bal_a = read_balance_w(w, sender, &pool.token_a)?
                .checked_add(out_a)
                .ok_or(ProtocolError::Overflow)?;
            let bal_b = read_balance_w(w, sender, &pool.token_b)?
                .checked_add(out_b)
                .ok_or(ProtocolError::Overflow)?;

            pool.reserve_a -= out_a;
            pool.reserve_b -= out_b;
            pool.total_lp_shares -= *lp_shares;

            m.balances.insert(balance_key(sender, &pool.token_a), bal_a);
            m.balances.insert(balance_key(sender, &pool.token_b), bal_b);
            m.lp_shares
                .insert(lp_key(pool_id.as_str(), sender), cur_lp - *lp_shares);
            m.pools.insert(pool.pool_id.clone(), pool);
            m.events.push((
                "pool.liquidity_removed".into(),
                sender.to_string(),
                serde_json::json!({
                    "pool_id": pool_id.as_str(),
                    "lp_burned": lp_shares.to_string(),
                    "out_a": out_a.to_string(),
                    "out_b": out_b.to_string(),
                }),
            ));
        }

        ProtocolOp::PoolSwap {
            route,
            token_in,
            amount_in,
            min_out,
            max_block,
            fee_to,
        } => {
            if block_num > *max_block {
                return Err(EngineError::Rejected("deadline expired".into()));
            }
            if route.is_empty() || route.len() > MAX_SWAP_HOPS {
                return Err(EngineError::Rejected("route must have 1..=3 hops".into()));
            }
            if *amount_in == 0 {
                return Err(EngineError::Rejected("amount_in must be > 0".into()));
            }
            // Reject duplicate pools in route to keep invariant accounting clean.
            let mut seen = BTreeSet::new();
            for pid in route {
                if !seen.insert(pid.as_str()) {
                    return Err(EngineError::Rejected("duplicate pool in route".into()));
                }
            }

            let start_bal = read_balance_w(w, sender, token_in.as_str())?;
            if start_bal < *amount_in {
                return Err(EngineError::Rejected("insufficient balance".into()));
            }

            let valid_referrer = fee_to
                .as_ref()
                .filter(|f| f.as_str() != sender && f.as_str() != NULL_ACCOUNT);

            let mut cur_token = token_in.as_str().to_string();
            let mut cur_amt = *amount_in;
            let mut ref_fee_paid: u128 = 0;

            for (hop_idx, pid) in route.iter().enumerate() {
                let mut pool = read_pool_w(w, pid.as_str())?
                    .ok_or_else(|| EngineError::Rejected(format!("pool not found: {pid}")))?;
                let a_to_b = if pool.token_a == cur_token {
                    true
                } else if pool.token_b == cur_token {
                    false
                } else {
                    return Err(EngineError::Rejected(format!(
                        "token {cur_token} not in pool {pid}"
                    )));
                };
                let (res_in, res_out) = if a_to_b {
                    (pool.reserve_a, pool.reserve_b)
                } else {
                    (pool.reserve_b, pool.reserve_a)
                };
                let take_ref = hop_idx == 0 && valid_referrer.is_some();
                let hop = compute_swap_hop(res_in, res_out, cur_amt, pool.total_fee_bps, take_ref)?;

                if a_to_b {
                    pool.reserve_a = hop.new_reserve_in;
                    pool.reserve_b = hop.new_reserve_out;
                    pool.cumulative_vol_a = pool.cumulative_vol_a.saturating_add(cur_amt);
                    pool.cumulative_lp_fees_a =
                        pool.cumulative_lp_fees_a.saturating_add(hop.lp_fee);
                    cur_token = pool.token_b.clone();
                } else {
                    pool.reserve_b = hop.new_reserve_in;
                    pool.reserve_a = hop.new_reserve_out;
                    pool.cumulative_vol_b = pool.cumulative_vol_b.saturating_add(cur_amt);
                    pool.cumulative_lp_fees_b =
                        pool.cumulative_lp_fees_b.saturating_add(hop.lp_fee);
                    cur_token = pool.token_a.clone();
                }
                if hop_idx == 0 {
                    ref_fee_paid = hop.referrer_fee;
                }
                cur_amt = hop.amount_out;
                m.pools.insert(pool.pool_id.clone(), pool);
            }

            if cur_amt < *min_out {
                return Err(EngineError::Rejected("slippage exceeded (amount_out < min_out)".into()));
            }
            if cur_token == token_in.as_str() {
                return Err(EngineError::Rejected("round-trip swap to same token".into()));
            }

            // Deduct input from sender, credit output to sender, credit referrer fee if any.
            m.balances
                .insert(balance_key(sender, token_in.as_str()), start_bal - *amount_in);
            let out_bal = read_balance_w(w, sender, &cur_token)?
                .checked_add(cur_amt)
                .ok_or(ProtocolError::Overflow)?;
            m.balances.insert(balance_key(sender, &cur_token), out_bal);

            if let (Some(ref_acct), fee) = (valid_referrer, ref_fee_paid) {
                if fee > 0 {
                    let ref_bal = read_balance_w(w, ref_acct.as_str(), token_in.as_str())?
                        .checked_add(fee)
                        .ok_or(ProtocolError::Overflow)?;
                    m.balances
                        .insert(balance_key(ref_acct.as_str(), token_in.as_str()), ref_bal);
                }
            }

            m.events.push((
                "pool.swapped".into(),
                sender.to_string(),
                serde_json::json!({
                    "route": route.iter().map(|p| p.as_str()).collect::<Vec<_>>(),
                    "token_in": token_in.as_str(),
                    "token_out": cur_token,
                    "amount_in": amount_in.to_string(),
                    "amount_out": cur_amt.to_string(),
                    "fee_to": valid_referrer.map(|f| f.as_str()),
                    "referrer_fee": ref_fee_paid.to_string(),
                }),
            ));
        }

        ProtocolOp::OrderCreate {
            token,
            sell_amount,
            want_asset,
            want_amount,
            min_fill_l1,
            expiry_block,
        } => {
            if *sell_amount == 0 || *want_amount == 0 {
                return Err(EngineError::Rejected("amounts must be > 0".into()));
            }
            if *expiry_block <= block_num {
                return Err(EngineError::Rejected("expiry_block must be in the future".into()));
            }
            let min_fill = min_fill_l1.unwrap_or(DEFAULT_MIN_FILL_L1);
            if min_fill == 0 || min_fill > *want_amount {
                return Err(EngineError::Rejected("invalid min_fill_l1".into()));
            }
            if read_token_w(w, token.as_str())?.is_none() {
                return Err(EngineError::Rejected("token not found".into()));
            }
            let bal = read_balance_w(w, sender, token.as_str())?;
            if bal < *sell_amount {
                return Err(EngineError::Rejected("insufficient balance".into()));
            }
            let order_id = read_meta_u64_w(w, "next_order_id")?;
            m.next_order_id = Some(order_id + 1);
            m.balances
                .insert(balance_key(sender, token.as_str()), bal - *sell_amount);
            m.orders.insert(
                order_id,
                OrderRecord {
                    order_id,
                    seller: sender.to_string(),
                    token: token.as_str().to_string(),
                    sell_total: *sell_amount,
                    sell_available: *sell_amount,
                    sell_claimed: 0,
                    want_asset: *want_asset,
                    want_total: *want_amount,
                    min_fill_l1: min_fill,
                    created_block: block_num,
                    expiry_block: *expiry_block,
                    status: OrderStatus::Open,
                },
            );
            m.events.push((
                "order.created".into(),
                sender.to_string(),
                serde_json::json!({
                    "order_id": order_id,
                    "token": token.as_str(),
                    "sell_amount": sell_amount.to_string(),
                    "want_asset": want_asset,
                    "want_amount": want_amount.to_string(),
                }),
            ));
        }

        ProtocolOp::OrderCancel { order_id } => {
            let mut order = read_order_w(w, *order_id)?
                .ok_or_else(|| EngineError::Rejected("order not found".into()))?;
            if order.seller != sender {
                return Err(EngineError::Rejected("only seller can cancel".into()));
            }
            if order.status != OrderStatus::Open {
                return Err(EngineError::Rejected("order is not open".into()));
            }
            let refund = order.sell_available;
            order.sell_available = 0;
            order.status = OrderStatus::Cancelled;
            if refund > 0 {
                let bal = read_balance_w(w, sender, &order.token)?
                    .checked_add(refund)
                    .ok_or(ProtocolError::Overflow)?;
                m.balances.insert(balance_key(sender, &order.token), bal);
            }
            m.orders.insert(*order_id, order);
            m.events.push((
                "order.cancelled".into(),
                sender.to_string(),
                serde_json::json!({
                    "order_id": order_id,
                    "refunded": refund.to_string(),
                }),
            ));
        }

        ProtocolOp::NodeHeartbeat {
            block,
            state_root,
            rpc_url,
        } => {
            if *block >= block_num || block_num.saturating_sub(*block) > HEARTBEAT_MAX_AGE_BLOCKS {
                return Err(EngineError::Rejected("heartbeat block out of window".into()));
            }
            let expected_root = {
                let rt = w.open_table(STATE_ROOTS)?;
                let res = rt.get(*block)?.map(|v| hex::encode(v.value()));
                res
            };
            let Some(expected_hex) = expected_root else {
                return Err(EngineError::Rejected("unknown historical block root".into()));
            };
            if expected_hex != state_root.to_ascii_lowercase() {
                return Err(EngineError::Rejected("state_root mismatch".into()));
            }
            let epoch = block_num / EPOCH_BLOCKS;
            let min_keep = epoch.saturating_sub(HEARTBEAT_WINDOW_EPOCHS);
            let mut rec = read_indexer_w(w, sender)?.unwrap_or(IndexerRecord {
                account: sender.to_string(),
                rpc_url: rpc_url.clone(),
                last_heartbeat_block: 0,
                last_state_root: String::new(),
                heartbeat_epochs: Vec::new(),
            });
            if rec.heartbeat_epochs.last() == Some(&epoch) {
                return Err(EngineError::Rejected("already sent heartbeat this epoch".into()));
            }
            rec.rpc_url = rpc_url.clone();
            rec.last_heartbeat_block = block_num;
            rec.last_state_root = expected_hex;
            rec.heartbeat_epochs.retain(|&e| e >= min_keep);
            rec.heartbeat_epochs.push(epoch);
            m.indexers.insert(sender.to_string(), rec);
            m.events.push((
                "node.heartbeat".into(),
                sender.to_string(),
                serde_json::json!({
                    "block": block,
                    "epoch": epoch,
                    "rpc_url": rpc_url,
                }),
            ));
        }
    }

    Ok(m)
}

// ---------------------------------------------------------------------------
// Native Hive L1 Transfer Triggers
// ---------------------------------------------------------------------------

fn execute_l1_transfer(
    w: &WriteTransaction,
    block_num: u64,
    tr: &L1TransferOp,
) -> Result<Option<(String, OpMutations)>, EngineError> {
    let mut m = OpMutations::default();

    // Check if sender is a registered `l1_backed` vault account (tracks solvency & withdrawals).
    let from_vak = vault_account_key(&tr.from, tr.asset.as_str());
    if let Some(vault_sym) = read_vault_symbol_by_account_w(w, &from_vak)? {
        let mut vault = read_vault_w(w, &vault_sym)?
            .ok_or_else(|| EngineError::Storage("missing vault".into()))?;
        vault.tracked_l1_balance = vault.tracked_l1_balance.saturating_sub(tr.amount_raw);

        if let Some(L1MemoAction::VaultWithdrawFulfilled { burn_id }) = parse_l1_memo(&tr.memo) {
            if let Some(mut wrec) = read_withdrawal_w(w, burn_id)? {
                if wrec.status == WithdrawalStatus::Pending
                    && wrec.symbol == vault_sym
                    && wrec.net_l1_amount == tr.amount_raw
                {
                    wrec.status = WithdrawalStatus::Fulfilled;
                    wrec.fulfilled_block = Some(block_num);
                    vault.pending_withdrawals_total = vault
                        .pending_withdrawals_total
                        .saturating_sub(wrec.net_l1_amount);
                    vault.pending_withdrawals_count =
                        vault.pending_withdrawals_count.saturating_sub(1);
                    vault.fulfilled_count += 1;
                    vault.total_payout_blocks = vault
                        .total_payout_blocks
                        .saturating_add(block_num.saturating_sub(wrec.created_block));
                    m.withdrawals.insert(burn_id, wrec);
                    m.events.push((
                        "vault.withdrawal_fulfilled".into(),
                        tr.from.clone(),
                        serde_json::json!({
                            "burn_id": burn_id,
                            "symbol": vault_sym,
                            "to": tr.to,
                            "amount": tr.amount_raw.to_string(),
                        }),
                    ));
                }
            }
        } else {
            m.events.push((
                "vault.l1_outflow".into(),
                tr.from.clone(),
                serde_json::json!({
                    "symbol": vault_sym,
                    "to": tr.to,
                    "amount": tr.amount_raw.to_string(),
                }),
            ));
        }
        m.vaults.insert(vault_sym, vault);
        return Ok(Some(("vault.outflow".into(), m)));
    }

    // Check if recipient is a registered `l1_backed` vault account (auto peg-in / refill).
    let to_vak = vault_account_key(&tr.to, tr.asset.as_str());
    if let Some(vault_sym) = read_vault_symbol_by_account_w(w, &to_vak)? {
        let mut vault = read_vault_w(w, &vault_sym)?
            .ok_or_else(|| EngineError::Storage("missing vault".into()))?;
        vault.tracked_l1_balance = vault
            .tracked_l1_balance
            .checked_add(tr.amount_raw)
            .ok_or(ProtocolError::Overflow)?;

        match parse_l1_memo(&tr.memo) {
            Some(L1MemoAction::VaultRefill) => {
                m.vaults.insert(vault_sym.clone(), vault);
                m.events.push((
                    "vault.refilled".into(),
                    tr.from.clone(),
                    serde_json::json!({
                        "symbol": vault_sym,
                        "amount": tr.amount_raw.to_string(),
                    }),
                ));
                return Ok(Some(("vault.refill".into(), m)));
            }
            Some(L1MemoAction::VaultPegIn { recipient }) => {
                let mut tok = read_token_w(w, &vault_sym)?
                    .ok_or_else(|| EngineError::Storage("missing vault token".into()))?;
                let new_supply = tok
                    .supply
                    .checked_add(tr.amount_raw)
                    .ok_or(ProtocolError::Overflow)?;
                if new_supply <= tok.max_supply {
                    let target = recipient
                        .as_ref()
                        .map(|r| r.as_str())
                        .unwrap_or(tr.from.as_str());
                    let cur_bal = read_balance_w(w, target, &vault_sym)?
                        .checked_add(tr.amount_raw)
                        .ok_or(ProtocolError::Overflow)?;
                    tok.supply = new_supply;
                    m.tokens.insert(vault_sym.clone(), tok);
                    m.balances.insert(balance_key(target, &vault_sym), cur_bal);
                    m.events.push((
                        "vault.pegged_in".into(),
                        tr.from.clone(),
                        serde_json::json!({
                            "symbol": vault_sym,
                            "recipient": target,
                            "amount": tr.amount_raw.to_string(),
                        }),
                    ));
                }
                m.vaults.insert(vault_sym, vault);
                return Ok(Some(("vault.peg_in".into(), m)));
            }
            _ => {
                // Unknown memo sent to vault still increments tracked L1 reserves without minting.
                m.vaults.insert(vault_sym, vault);
                return Ok(Some(("vault.deposit".into(), m)));
            }
        }
    }

    // Otherwise inspect `hivedex:` memos for reserve / claim / fill triggers.
    let Some(action) = parse_l1_memo(&tr.memo) else {
        return Ok(None);
    };
    match action {
        L1MemoAction::ReserveSymbol { symbol } => {
            let mut reward_state = read_reward_state_w(w)?;
            if tr.asset != L1Asset::Hive {
                return Err(EngineError::Rejected("symbol reservation must be paid in HIVE".into()));
            }
            if tr.amount_raw < SYMBOL_RESERVE_HIVE_RAW {
                return Err(EngineError::Rejected("symbol reservation requires 50.000 HIVE".into()));
            }
            if tr.to != reward_state.recipient {
                return Err(EngineError::Rejected(format!(
                    "symbol reservation must be paid to current epoch recipient @{}",
                    reward_state.recipient
                )));
            }
            let sym = symbol.as_str();
            if read_token_w(w, sym)?.is_some() {
                return Err(EngineError::Rejected("symbol already exists".into()));
            }
            if let Some(existing) = read_reservation_w(w, sym)? {
                if existing.expires_block >= block_num {
                    return Err(EngineError::Rejected("symbol already reserved".into()));
                }
            }
            reward_state.total_hive_distributed = reward_state
                .total_hive_distributed
                .saturating_add(tr.amount_raw);
            m.reward_state = Some(reward_state);
            m.reservations_set.insert(
                sym.to_string(),
                ReservationRecord {
                    symbol: sym.to_string(),
                    reserver: tr.from.clone(),
                    paid_to: tr.to.clone(),
                    paid_hive_raw: tr.amount_raw,
                    reserved_block: block_num,
                    expires_block: block_num + RESERVATION_TTL_BLOCKS,
                },
            );
            m.events.push((
                "token.reserved".into(),
                tr.from.clone(),
                serde_json::json!({
                    "symbol": sym,
                    "paid_to": tr.to,
                    "paid_hive_raw": tr.amount_raw.to_string(),
                    "expires_block": block_num + RESERVATION_TTL_BLOCKS,
                }),
            ));
            Ok(Some(("l1.reserve".into(), m)))
        }

        L1MemoAction::ClaimOrder {
            order_id,
            l1_amount,
            fee_to,
        } => {
            if tr.to != NULL_ACCOUNT || tr.amount_raw < CLAIM_BURN_RAW {
                return Err(EngineError::Rejected(
                    "claim requires >= 0.001 HIVE/HBD burn to @null".into(),
                ));
            }
            let mut order = read_order_w(w, order_id)?
                .ok_or_else(|| EngineError::Rejected("order not found".into()))?;
            if order.status != OrderStatus::Open || order.expiry_block < block_num {
                return Err(EngineError::Rejected("order is not open".into()));
            }
            if tr.from == order.seller {
                return Err(EngineError::Rejected("cannot claim own order".into()));
            }
            if l1_amount < order.min_fill_l1 || l1_amount > order.want_total {
                return Err(EngineError::Rejected("claim l1_amount out of bounds".into()));
            }
            let token_amount =
                compute_order_token_amount(l1_amount, order.sell_total, order.want_total)?;
            if token_amount > order.sell_available {
                return Err(EngineError::Rejected("insufficient available tokens on order".into()));
            }
            let claim_id = read_meta_u64_w(w, "next_claim_id")?;
            m.next_claim_id = Some(claim_id + 1);
            order.sell_available -= token_amount;
            order.sell_claimed += token_amount;

            let valid_fee_to = fee_to
                .filter(|f| {
                    f.as_str() != tr.from
                        && f.as_str() != order.seller
                        && f.as_str() != NULL_ACCOUNT
                })
                .map(|f| f.as_str().to_string());

            let claim = ClaimRecord {
                claim_id,
                order_id,
                buyer: tr.from.clone(),
                seller: order.seller.clone(),
                token: order.token.clone(),
                token_amount,
                want_asset: order.want_asset,
                expected_l1_amount: l1_amount,
                fee_to: valid_fee_to,
                created_block: block_num,
                expires_block: block_num + CLAIM_WINDOW_BLOCKS,
                status: ClaimStatus::Active,
            };
            m.orders.insert(order_id, order);
            m.claims.insert(claim_id, claim.clone());
            m.events.push((
                "order.claimed".into(),
                tr.from.clone(),
                serde_json::json!({
                    "claim_id": claim_id,
                    "order_id": order_id,
                    "token_amount": token_amount.to_string(),
                    "expected_l1_amount": l1_amount.to_string(),
                    "expires_block": claim.expires_block,
                }),
            ));
            Ok(Some(("l1.claim".into(), m)))
        }

        L1MemoAction::FillClaim { claim_id } => {
            let mut claim = read_claim_w(w, claim_id)?
                .ok_or_else(|| EngineError::Rejected("claim not found".into()))?;
            if claim.status != ClaimStatus::Active || claim.expires_block < block_num {
                return Err(EngineError::Rejected("claim is not active".into()));
            }
            if tr.from != claim.buyer
                || tr.to != claim.seller
                || tr.asset != claim.want_asset
                || tr.amount_raw != claim.expected_l1_amount
            {
                return Err(EngineError::Rejected(
                    "L1 transfer does not match claim buyer/seller/asset/amount".into(),
                ));
            }

            let mut order = read_order_w(w, claim.order_id)?
                .ok_or_else(|| EngineError::Storage("missing parent order".into()))?;
            claim.status = ClaimStatus::Filled;
            order.sell_claimed = order.sell_claimed.saturating_sub(claim.token_amount);
            if order.sell_available == 0 && order.sell_claimed == 0 && order.status == OrderStatus::Open
            {
                order.status = OrderStatus::Filled;
            }

            let ref_fee = if claim.fee_to.is_some() {
                compute_bps_floor(claim.token_amount, ORDER_FILL_REFERRER_BPS)?
            } else {
                0
            };
            let buyer_receive = claim.token_amount - ref_fee;

            let buyer_bal = read_balance_w(w, &claim.buyer, &claim.token)?
                .checked_add(buyer_receive)
                .ok_or(ProtocolError::Overflow)?;
            m.balances
                .insert(balance_key(&claim.buyer, &claim.token), buyer_bal);
            if let (Some(ref_acct), fee) = (&claim.fee_to, ref_fee) {
                if fee > 0 {
                    let ref_bal = read_balance_w(w, ref_acct, &claim.token)?
                        .checked_add(fee)
                        .ok_or(ProtocolError::Overflow)?;
                    m.balances
                        .insert(balance_key(ref_acct, &claim.token), ref_bal);
                }
            }

            m.orders.insert(order.order_id, order);
            m.claims.insert(claim_id, claim.clone());
            m.events.push((
                "order.filled".into(),
                tr.from.clone(),
                serde_json::json!({
                    "claim_id": claim_id,
                    "order_id": claim.order_id,
                    "buyer_received": buyer_receive.to_string(),
                    "referrer_fee": ref_fee.to_string(),
                    "l1_paid": tr.amount_raw.to_string(),
                    "l1_asset": tr.asset,
                }),
            ));
            Ok(Some(("l1.fill".into(), m)))
        }

        // Empty memo / peg / refill / withdraw not targeting a registered vault are normal Hive transfers.
        L1MemoAction::VaultPegIn { .. }
        | L1MemoAction::VaultRefill
        | L1MemoAction::VaultWithdrawFulfilled { .. } => Ok(None),
    }
}

// ---------------------------------------------------------------------------
// Mutation application & deterministic Blake3 hashing
// ---------------------------------------------------------------------------

fn apply_mutations(
    w: &WriteTransaction,
    m: &OpMutations,
    block_num: u64,
    tx_id: &str,
    op_index: u32,
    hasher: &mut blake3::Hasher,
) -> Result<Vec<u64>, EngineError> {
    let mut is_empty = true;

    if !m.balances.is_empty() {
        is_empty = false;
        let mut t = w.open_table(BALANCES)?;
        for (k, v) in &m.balances {
            if *v == 0 {
                t.remove(k.as_str())?;
            } else {
                t.insert(k.as_str(), *v)?;
            }
        }
    }
    if !m.lp_shares.is_empty() {
        is_empty = false;
        let mut t = w.open_table(LP_SHARES)?;
        for (k, v) in &m.lp_shares {
            if *v == 0 {
                t.remove(k.as_str())?;
            } else {
                t.insert(k.as_str(), *v)?;
            }
        }
    }
    if !m.tokens.is_empty() {
        is_empty = false;
        let mut t = w.open_table(TOKENS)?;
        for (k, v) in &m.tokens {
            let b = serde_json::to_vec(v).map_err(|e| EngineError::Storage(e.to_string()))?;
            t.insert(k.as_str(), b.as_slice())?;
        }
    }
    if !m.reservations_set.is_empty() || !m.reservations_del.is_empty() {
        is_empty = false;
        let mut t = w.open_table(RESERVATIONS)?;
        for k in &m.reservations_del {
            t.remove(k.as_str())?;
        }
        for (k, v) in &m.reservations_set {
            let b = serde_json::to_vec(v).map_err(|e| EngineError::Storage(e.to_string()))?;
            t.insert(k.as_str(), b.as_slice())?;
        }
    }
    if !m.pools.is_empty() {
        is_empty = false;
        let mut t = w.open_table(POOLS)?;
        for (k, v) in &m.pools {
            let b = serde_json::to_vec(v).map_err(|e| EngineError::Storage(e.to_string()))?;
            t.insert(k.as_str(), b.as_slice())?;
        }
    }
    if !m.orders.is_empty() {
        is_empty = false;
        let mut t = w.open_table(ORDERS)?;
        for (k, v) in &m.orders {
            let b = serde_json::to_vec(v).map_err(|e| EngineError::Storage(e.to_string()))?;
            t.insert(*k, b.as_slice())?;
        }
    }
    if !m.claims.is_empty() {
        is_empty = false;
        let mut t = w.open_table(CLAIMS)?;
        for (k, v) in &m.claims {
            let b = serde_json::to_vec(v).map_err(|e| EngineError::Storage(e.to_string()))?;
            t.insert(*k, b.as_slice())?;
        }
    }
    if !m.vaults.is_empty() {
        is_empty = false;
        let mut t = w.open_table(VAULTS)?;
        for (k, v) in &m.vaults {
            let b = serde_json::to_vec(v).map_err(|e| EngineError::Storage(e.to_string()))?;
            t.insert(k.as_str(), b.as_slice())?;
        }
    }
    if !m.vault_account_links.is_empty() {
        is_empty = false;
        let mut t = w.open_table(VAULT_BY_ACCOUNT)?;
        for (k, v) in &m.vault_account_links {
            t.insert(k.as_str(), v.as_str())?;
        }
    }
    if !m.withdrawals.is_empty() {
        is_empty = false;
        let mut t = w.open_table(WITHDRAWALS)?;
        for (k, v) in &m.withdrawals {
            let b = serde_json::to_vec(v).map_err(|e| EngineError::Storage(e.to_string()))?;
            t.insert(*k, b.as_slice())?;
        }
    }
    if !m.indexers.is_empty() {
        is_empty = false;
        let mut t = w.open_table(INDEXERS)?;
        for (k, v) in &m.indexers {
            let b = serde_json::to_vec(v).map_err(|e| EngineError::Storage(e.to_string()))?;
            t.insert(k.as_str(), b.as_slice())?;
        }
    }
    if m.reward_state.is_some()
        || m.next_order_id.is_some()
        || m.next_claim_id.is_some()
        || m.next_burn_id.is_some()
    {
        is_empty = false;
        let mut meta = w.open_table(META)?;
        if let Some(rs) = &m.reward_state {
            let b = serde_json::to_vec(rs).map_err(|e| EngineError::Storage(e.to_string()))?;
            meta.insert("reward_state", b.as_slice())?;
        }
        if let Some(v) = m.next_order_id {
            meta.insert("next_order_id", v.to_be_bytes().as_slice())?;
        }
        if let Some(v) = m.next_claim_id {
            meta.insert("next_claim_id", v.to_be_bytes().as_slice())?;
        }
        if let Some(v) = m.next_burn_id {
            meta.insert("next_burn_id", v.to_be_bytes().as_slice())?;
        }
    }

    let mut event_ids = Vec::new();
    if !m.events.is_empty() {
        is_empty = false;
        let mut next_ev = read_meta_u64_w(w, "next_event_id")?;
        let mut ev_tbl = w.open_table(EVENTS)?;
        for (kind, actor, details) in &m.events {
            let rec = EventRecord {
                event_id: next_ev,
                block_num,
                tx_id: tx_id.to_string(),
                op_index,
                kind: kind.clone(),
                actor: actor.clone(),
                details: details.clone(),
            };
            let b = serde_json::to_vec(&rec).map_err(|e| EngineError::Storage(e.to_string()))?;
            ev_tbl.insert(next_ev, b.as_slice())?;
            event_ids.push(next_ev);
            next_ev += 1;
        }
        let mut meta = w.open_table(META)?;
        meta.insert("next_event_id", next_ev.to_be_bytes().as_slice())?;
    }

    if !is_empty {
        let canonical =
            serde_json::to_vec(m).map_err(|e| EngineError::Storage(e.to_string()))?;
        hasher.update(&canonical);
    }

    Ok(event_ids)
}

fn compute_checkpoint_root(w: &WriteTransaction) -> Result<blake3::Hash, EngineError> {
    let mut h = blake3::Hasher::new();
    h.update(b"hivedex-checkpoint-v1");

    macro_rules! hash_str_bytes_table {
        ($tag:expr, $tbl:expr) => {{
            h.update($tag);
            let t = w.open_table($tbl)?;
            for entry in t.iter()? {
                let (k, v) = entry?;
                h.update(k.value().as_bytes());
                h.update(v.value());
            }
        }};
    }
    macro_rules! hash_str_u128_table {
        ($tag:expr, $tbl:expr) => {{
            h.update($tag);
            let t = w.open_table($tbl)?;
            for entry in t.iter()? {
                let (k, v) = entry?;
                h.update(k.value().as_bytes());
                h.update(&v.value().to_be_bytes());
            }
        }};
    }
    macro_rules! hash_u64_bytes_table {
        ($tag:expr, $tbl:expr) => {{
            h.update($tag);
            let t = w.open_table($tbl)?;
            for entry in t.iter()? {
                let (k, v) = entry?;
                h.update(&k.value().to_be_bytes());
                h.update(v.value());
            }
        }};
    }

    hash_str_bytes_table!(b"TOKENS", TOKENS);
    hash_str_bytes_table!(b"RESERVATIONS", RESERVATIONS);
    hash_str_u128_table!(b"BALANCES", BALANCES);
    hash_str_bytes_table!(b"POOLS", POOLS);
    hash_str_u128_table!(b"LP_SHARES", LP_SHARES);
    hash_u64_bytes_table!(b"ORDERS", ORDERS);
    hash_u64_bytes_table!(b"CLAIMS", CLAIMS);
    hash_str_bytes_table!(b"VAULTS", VAULTS);
    hash_u64_bytes_table!(b"WITHDRAWALS", WITHDRAWALS);
    hash_str_bytes_table!(b"INDEXERS", INDEXERS);

    Ok(h.finalize())
}

// ---------------------------------------------------------------------------
// Internal redb read helpers
// ---------------------------------------------------------------------------

fn read_u64_meta(t: &impl ReadableTable<&'static str, &'static [u8]>, key: &str) -> Result<u64, EngineError> {
    let v = t
        .get(key)?
        .ok_or_else(|| EngineError::Storage(format!("missing meta key: {key}")))?;
    let bytes: [u8; 8] = v
        .value()
        .try_into()
        .map_err(|_| EngineError::Storage(format!("corrupt u64 meta: {key}")))?;
    Ok(u64::from_be_bytes(bytes))
}

fn read_bytes_meta(
    t: &impl ReadableTable<&'static str, &'static [u8]>,
    key: &str,
) -> Result<Vec<u8>, EngineError> {
    let v = t
        .get(key)?
        .ok_or_else(|| EngineError::Storage(format!("missing meta key: {key}")))?;
    Ok(v.value().to_vec())
}

fn read_meta_u64_w(w: &WriteTransaction, key: &str) -> Result<u64, EngineError> {
    let t = w.open_table(META)?;
    read_u64_meta(&t, key)
}

fn read_reward_state_w(w: &WriteTransaction) -> Result<RewardEpochState, EngineError> {
    let t = w.open_table(META)?;
    let b = read_bytes_meta(&t, "reward_state")?;
    serde_json::from_slice(&b).map_err(|e| EngineError::Storage(e.to_string()))
}

fn read_balance_w(w: &WriteTransaction, account: &str, symbol: &str) -> Result<u128, EngineError> {
    let t = w.open_table(BALANCES)?;
    let k = balance_key(account, symbol);
    let res = t.get(k.as_str())?.map(|v| v.value()).unwrap_or(0);
    Ok(res)
}

fn read_lp_w(w: &WriteTransaction, pool_id: &str, account: &str) -> Result<u128, EngineError> {
    let t = w.open_table(LP_SHARES)?;
    let k = lp_key(pool_id, account);
    let res = t.get(k.as_str())?.map(|v| v.value()).unwrap_or(0);
    Ok(res)
}

fn read_token_w(w: &WriteTransaction, symbol: &str) -> Result<Option<TokenRecord>, EngineError> {
    let t = w.open_table(TOKENS)?;
    let res = match t.get(symbol)? {
        Some(v) => Some(
            serde_json::from_slice(v.value()).map_err(|e| EngineError::Storage(e.to_string()))?,
        ),
        None => None,
    };
    Ok(res)
}

fn read_reservation_w(
    w: &WriteTransaction,
    symbol: &str,
) -> Result<Option<ReservationRecord>, EngineError> {
    let t = w.open_table(RESERVATIONS)?;
    let res = match t.get(symbol)? {
        Some(v) => Some(
            serde_json::from_slice(v.value()).map_err(|e| EngineError::Storage(e.to_string()))?,
        ),
        None => None,
    };
    Ok(res)
}

fn read_pool_w(w: &WriteTransaction, pool_id: &str) -> Result<Option<PoolRecord>, EngineError> {
    let t = w.open_table(POOLS)?;
    let res = match t.get(pool_id)? {
        Some(v) => Some(
            serde_json::from_slice(v.value()).map_err(|e| EngineError::Storage(e.to_string()))?,
        ),
        None => None,
    };
    Ok(res)
}

fn read_order_w(w: &WriteTransaction, order_id: u64) -> Result<Option<OrderRecord>, EngineError> {
    let t = w.open_table(ORDERS)?;
    let res = match t.get(order_id)? {
        Some(v) => Some(
            serde_json::from_slice(v.value()).map_err(|e| EngineError::Storage(e.to_string()))?,
        ),
        None => None,
    };
    Ok(res)
}

fn read_claim_w(w: &WriteTransaction, claim_id: u64) -> Result<Option<ClaimRecord>, EngineError> {
    let t = w.open_table(CLAIMS)?;
    let res = match t.get(claim_id)? {
        Some(v) => Some(
            serde_json::from_slice(v.value()).map_err(|e| EngineError::Storage(e.to_string()))?,
        ),
        None => None,
    };
    Ok(res)
}

fn read_vault_w(w: &WriteTransaction, symbol: &str) -> Result<Option<VaultRecord>, EngineError> {
    let t = w.open_table(VAULTS)?;
    let res = match t.get(symbol)? {
        Some(v) => Some(
            serde_json::from_slice(v.value()).map_err(|e| EngineError::Storage(e.to_string()))?,
        ),
        None => None,
    };
    Ok(res)
}

fn read_vault_symbol_by_account_w(
    w: &WriteTransaction,
    key: &str,
) -> Result<Option<String>, EngineError> {
    let t = w.open_table(VAULT_BY_ACCOUNT)?;
    let res = t.get(key)?.map(|v| v.value().to_string());
    Ok(res)
}

fn read_withdrawal_w(
    w: &WriteTransaction,
    burn_id: u64,
) -> Result<Option<WithdrawalRecord>, EngineError> {
    let t = w.open_table(WITHDRAWALS)?;
    let res = match t.get(burn_id)? {
        Some(v) => Some(
            serde_json::from_slice(v.value()).map_err(|e| EngineError::Storage(e.to_string()))?,
        ),
        None => None,
    };
    Ok(res)
}

fn read_indexer_w(w: &WriteTransaction, account: &str) -> Result<Option<IndexerRecord>, EngineError> {
    let t = w.open_table(INDEXERS)?;
    let res = match t.get(account)? {
        Some(v) => Some(
            serde_json::from_slice(v.value()).map_err(|e| EngineError::Storage(e.to_string()))?,
        ),
        None => None,
    };
    Ok(res)
}

fn op_kind_name(op: &ProtocolOp) -> &'static str {
    match op {
        ProtocolOp::TokenCreate { .. } => "token.create",
        ProtocolOp::TokenIssue { .. } => "token.issue",
        ProtocolOp::TokenRenounceMint { .. } => "token.renounce_mint",
        ProtocolOp::TokenTransfer { .. } => "token.transfer",
        ProtocolOp::TokenBurn { .. } => "token.burn",
        ProtocolOp::TokenSetMeta { .. } => "token.set_meta",
        ProtocolOp::PoolCreate { .. } => "pool.create",
        ProtocolOp::PoolAddLiquidity { .. } => "pool.add_liquidity",
        ProtocolOp::PoolRemoveLiquidity { .. } => "pool.remove_liquidity",
        ProtocolOp::PoolSwap { .. } => "pool.swap",
        ProtocolOp::OrderCreate { .. } => "order.create",
        ProtocolOp::OrderCancel { .. } => "order.cancel",
        ProtocolOp::NodeHeartbeat { .. } => "node.heartbeat",
    }
}
