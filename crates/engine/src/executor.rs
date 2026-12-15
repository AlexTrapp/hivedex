use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;
use std::sync::RwLock;

use hivedex_protocol::*;
use redb::{Database, ReadableTable, WriteTransaction};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::state::*;
use crate::store::*;

const MAX_EVENT_SCAN: usize = 2_000;
const MAX_ERROR_LEN: usize = 128;

#[derive(Debug, Error)]
pub enum EngineError {
    #[error("storage error: {0}")]
    Storage(String),
    #[error("protocol error: {0}")]
    Protocol(#[from] ProtocolError),
    #[error("non-contiguous block: expected {expected}, got {got}")]
    NonContiguousBlock { expected: u64, got: u64 },
    #[error("broken block hash chain at block {block_num}")]
    BrokenHashChain { block_num: u64 },
    #[error("genesis block mismatch: db has {db_genesis}, cli requested {cli_genesis}")]
    GenesisMismatch { db_genesis: u64, cli_genesis: u64 },
    #[error("genesis_block must be > 0 when initializing a new database")]
    InvalidGenesisBlock,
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

/// Zero-allocation streaming adapter from `serde_json::to_writer` into `blake3::Hasher`.
struct Blake3Writer<'a>(&'a mut blake3::Hasher);

impl io::Write for Blake3Writer<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.update(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn truncate_err(msg: &str) -> String {
    if msg.len() <= MAX_ERROR_LEN {
        msg.to_string()
    } else {
        let mut end = MAX_ERROR_LEN;
        while !msg.is_char_boundary(end) {
            end -= 1;
        }
        msg[..end].to_string()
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
    staked_balances: BTreeMap<String, u128>,
    delegations: BTreeMap<String, u128>,
    delegated_out: BTreeMap<String, u128>,
    delegated_in: BTreeMap<String, u128>,
    pending_unstake_totals: BTreeMap<String, u128>,
    unstakes: BTreeMap<u64, UnstakeRecord>,
    pending_unstakes_unlock_add: BTreeSet<(u64, u64)>,
    pending_unstakes_unlock_del: BTreeSet<(u64, u64)>,
    account_pending_unstakes: BTreeMap<String, u64>,
    stakers_by_symbol_add: BTreeSet<(String, String)>,
    stakers_by_symbol_del: BTreeSet<(String, String)>,
    lp_shares: BTreeMap<String, u128>,
    lp_shares_by_account: BTreeMap<String, u128>,
    tokens: BTreeMap<String, TokenRecord>,
    reserve_burns_set: BTreeMap<String, u64>,
    reserve_burns_del: BTreeSet<String>,
    reservations_set: BTreeMap<String, ReservationRecord>,
    reservations_del: BTreeSet<String>,
    pools: BTreeMap<String, PoolRecord>,
    orders: BTreeMap<u64, OrderRecord>,
    open_orders_expiry_add: BTreeSet<(u64, u64)>,
    open_orders_expiry_del: BTreeSet<(u64, u64)>,
    account_open_orders: BTreeMap<String, u64>,
    claims: BTreeMap<u64, ClaimRecord>,
    active_claims_expiry_add: BTreeSet<(u64, u64)>,
    active_claims_expiry_del: BTreeSet<(u64, u64)>,
    vaults: BTreeMap<String, VaultRecord>,
    vault_account_links: BTreeMap<String, String>,
    withdrawals: BTreeMap<u64, WithdrawalRecord>,
    indexers_set: BTreeMap<String, IndexerRecord>,
    indexers_del: BTreeSet<String>,
    reward_state: Option<RewardEpochState>,
    next_order_id: Option<u64>,
    next_claim_id: Option<u64>,
    next_burn_id: Option<u64>,
    next_unstake_id: Option<u64>,
    events: Vec<(String, String, serde_json::Value)>,
}

impl OpMutations {
    fn is_empty(&self) -> bool {
        self.balances.is_empty()
            && self.staked_balances.is_empty()
            && self.delegations.is_empty()
            && self.delegated_out.is_empty()
            && self.delegated_in.is_empty()
            && self.pending_unstake_totals.is_empty()
            && self.unstakes.is_empty()
            && self.pending_unstakes_unlock_add.is_empty()
            && self.pending_unstakes_unlock_del.is_empty()
            && self.account_pending_unstakes.is_empty()
            && self.stakers_by_symbol_add.is_empty()
            && self.stakers_by_symbol_del.is_empty()
            && self.lp_shares.is_empty()
            && self.lp_shares_by_account.is_empty()
            && self.tokens.is_empty()
            && self.reserve_burns_set.is_empty()
            && self.reserve_burns_del.is_empty()
            && self.reservations_set.is_empty()
            && self.reservations_del.is_empty()
            && self.pools.is_empty()
            && self.orders.is_empty()
            && self.open_orders_expiry_add.is_empty()
            && self.open_orders_expiry_del.is_empty()
            && self.account_open_orders.is_empty()
            && self.claims.is_empty()
            && self.active_claims_expiry_add.is_empty()
            && self.active_claims_expiry_del.is_empty()
            && self.vaults.is_empty()
            && self.vault_account_links.is_empty()
            && self.withdrawals.is_empty()
            && self.indexers_set.is_empty()
            && self.indexers_del.is_empty()
            && self.reward_state.is_none()
            && self.next_order_id.is_none()
            && self.next_claim_id.is_none()
            && self.next_burn_id.is_none()
            && self.next_unstake_id.is_none()
            && self.events.is_empty()
    }

    fn set_lp(&mut self, pool_id: &str, account: &str, val: u128) {
        self.lp_shares.insert(lp_key(pool_id, account), val);
        self.lp_shares_by_account
            .insert(lp_by_account_key(account, pool_id), val);
    }
}

pub struct Engine {
    db: RwLock<Database>,
    genesis_block: u64,
    history_days: u64,
    history_retention_blocks: Option<u64>,
}

impl Engine {
    fn begin_read(&self) -> Result<redb::ReadTransaction, EngineError> {
        let guard = self
            .db
            .read()
            .map_err(|_| EngineError::Storage("db rwlock poisoned".into()))?;
        Ok(guard.begin_read()?)
    }

    fn begin_write(&self) -> Result<WriteTransaction, EngineError> {
        let guard = self
            .db
            .read()
            .map_err(|_| EngineError::Storage("db rwlock poisoned".into()))?;
        Ok(guard.begin_write()?)
    }

    /// Probe whether an existing DB already has a persisted `genesis_block`.
    pub fn probe_genesis(path: impl AsRef<Path>) -> Result<Option<u64>, EngineError> {
        if !path.as_ref().exists() {
            return Ok(None);
        }
        let db = Database::create(path)?;
        let r = db.begin_read()?;
        let Ok(meta) = r.open_table(META) else {
            return Ok(None);
        };
        match meta.get("genesis_block")? {
            Some(v) => {
                let bytes: [u8; 8] = v
                    .value()
                    .try_into()
                    .map_err(|_| EngineError::Storage("corrupt genesis_block".into()))?;
                Ok(Some(u64::from_be_bytes(bytes)))
            }
            None => Ok(None),
        }
    }

    /// Open (or initialize) the database with default 7-day history retention.
    pub fn open(path: impl AsRef<Path>, genesis_block: u64) -> Result<Self, EngineError> {
        Self::open_with_config(path, genesis_block, EngineConfig::default())
    }

    /// Open (or initialize) the database with custom non-consensus storage configuration
    /// (e.g. `history_days: 0` for full archive mode since `genesis_block`).
    pub fn open_with_config(
        path: impl AsRef<Path>,
        genesis_block: u64,
        config: EngineConfig,
    ) -> Result<Self, EngineError> {
        if let Some(parent) = path.as_ref().parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| EngineError::Storage(e.to_string()))?;
            }
        }
        let db = Database::create(path)?;
        let persisted_genesis = init_or_verify_tables(&db, genesis_block)?;
        let history_retention_blocks = if config.history_days == 0 {
            None
        } else {
            Some(config.history_days.saturating_mul(28_800))
        };
        Ok(Self {
            db: RwLock::new(db),
            genesis_block: persisted_genesis,
            history_days: config.history_days,
            history_retention_blocks,
        })
    }

    pub fn genesis_block(&self) -> u64 {
        self.genesis_block
    }

    pub fn history_days(&self) -> u64 {
        self.history_days
    }

    /// Physically compact freed pages in the underlying `redb` file.
    pub fn compact(&self) -> Result<bool, EngineError> {
        let mut guard = self
            .db
            .write()
            .map_err(|_| EngineError::Storage("db rwlock poisoned".into()))?;
        guard
            .compact()
            .map_err(|e| EngineError::Storage(e.to_string()))
    }

    /// List latest OHLCV candlesticks for a pool in ascending chronological order.
    pub fn list_pool_candles(
        &self,
        pool_id: &str,
        interval: CandleInterval,
        limit: usize,
    ) -> Result<Vec<CandleRecord>, EngineError> {
        let cap = limit.clamp(1, 500);
        let r = self.begin_read()?;
        let t = r.open_table(CANDLES)?;
        let iv = interval.as_str();
        let mut out = Vec::new();
        for entry in t.range((pool_id, iv, 0u64)..=(pool_id, iv, u64::MAX))?.rev() {
            let (_, v) = entry?;
            let rec: CandleRecord =
                serde_json::from_slice(v.value()).map_err(|e| EngineError::Storage(e.to_string()))?;
            out.push(rec);
            if out.len() >= cap {
                break;
            }
        }
        out.reverse();
        Ok(out)
    }

    pub fn synced_block(&self) -> Result<u64, EngineError> {
        let r = self.begin_read()?;
        let meta = r.open_table(META)?;
        read_u64_meta(&meta, "synced_block")
    }

    pub fn get_state_root_at(&self, block_num: u64) -> Result<Option<String>, EngineError> {
        let r = self.begin_read()?;
        let rt = r.open_table(STATE_ROOTS)?;
        let res = rt.get(block_num)?.map(|v| hex::encode(v.value()));
        Ok(res)
    }

    pub fn status(&self) -> Result<NodeStatusSnapshot, EngineError> {
        let r = self.begin_read()?;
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
        let r = self.begin_read()?;
        let meta = r.open_table(META)?;
        let bytes = read_bytes_meta(&meta, "reward_state")?;
        serde_json::from_slice(&bytes).map_err(|e| EngineError::Storage(e.to_string()))
    }

    pub fn list_tokens(&self) -> Result<Vec<TokenRecord>, EngineError> {
        self.list_tokens_paginated(200, 0)
    }

    pub fn list_tokens_paginated(
        &self,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<TokenRecord>, EngineError> {
        let cap = limit.clamp(1, 200);
        let r = self.begin_read()?;
        let t = r.open_table(TOKENS)?;
        let mut out = Vec::new();
        for entry in t.iter()?.skip(offset) {
            let (_, v) = entry?;
            let rec: TokenRecord =
                serde_json::from_slice(v.value()).map_err(|e| EngineError::Storage(e.to_string()))?;
            out.push(rec);
            if out.len() >= cap {
                break;
            }
        }
        Ok(out)
    }

    pub fn get_token(&self, symbol: &str) -> Result<Option<TokenRecord>, EngineError> {
        let r = self.begin_read()?;
        let t = r.open_table(TOKENS)?;
        let res = match t.get(symbol)? {
            Some(v) => Some(
                serde_json::from_slice(v.value())
                    .map_err(|e| EngineError::Storage(e.to_string()))?,
            ),
            None => None,
        };
        Ok(res)
    }

    pub fn get_vault(&self, symbol: &str) -> Result<Option<(VaultRecord, u128, bool)>, EngineError> {
        let r = self.begin_read()?;
        let vt = r.open_table(VAULTS)?;
        let tt = r.open_table(TOKENS)?;
        let Some(v) = vt.get(symbol)? else {
            return Ok(None);
        };
        let vault: VaultRecord =
            serde_json::from_slice(v.value()).map_err(|e| EngineError::Storage(e.to_string()))?;
        let l2_supply = match tt.get(symbol)? {
            Some(tv) => {
                let tok: TokenRecord = serde_json::from_slice(tv.value())
                    .map_err(|e| EngineError::Storage(e.to_string()))?;
                tok.supply
            }
            None => 0,
        };
        let required = l2_supply.saturating_add(vault.pending_withdrawals_total);
        let solvent = vault.tracked_l1_balance >= required;
        Ok(Some((vault, l2_supply, solvent)))
    }

    pub fn get_balance(&self, account: &str, symbol: &str) -> Result<u128, EngineError> {
        let r = self.begin_read()?;
        let t = r.open_table(BALANCES)?;
        let key = balance_key(account, symbol);
        let res = t.get(key.as_str())?.map(|v| v.value()).unwrap_or(0);
        Ok(res)
    }

    pub fn get_staked_balance(&self, account: &str, symbol: &str) -> Result<u128, EngineError> {
        let r = self.begin_read()?;
        let t = r.open_table(STAKED_BALANCES)?;
        let key = balance_key(account, symbol);
        let res = t.get(key.as_str())?.map(|v| v.value()).unwrap_or(0);
        Ok(res)
    }

    fn scan_account_u128_table(
        &self,
        def: redb::TableDefinition<&str, u128>,
        account: &str,
    ) -> Result<BTreeMap<String, u128>, EngineError> {
        let r = self.begin_read()?;
        let t = r.open_table(def)?;
        let prefix = format!("{account}:");
        let mut out = BTreeMap::new();
        for entry in t.range(prefix.as_str()..)? {
            let (k, v) = entry?;
            let Some(sym) = k.value().strip_prefix(&prefix) else {
                break;
            };
            if v.value() > 0 {
                out.insert(sym.to_string(), v.value());
            }
            if out.len() >= 500 {
                break;
            }
        }
        Ok(out)
    }

    /// O(k) B-tree prefix range scan for a single account's token balances.
    pub fn list_account_balances(&self, account: &str) -> Result<BTreeMap<String, u128>, EngineError> {
        self.scan_account_u128_table(BALANCES, account)
    }

    pub fn list_account_staked(&self, account: &str) -> Result<BTreeMap<String, u128>, EngineError> {
        self.scan_account_u128_table(STAKED_BALANCES, account)
    }

    pub fn list_account_delegated_out(
        &self,
        account: &str,
    ) -> Result<BTreeMap<String, u128>, EngineError> {
        self.scan_account_u128_table(DELEGATED_OUT, account)
    }

    pub fn list_account_delegated_in(
        &self,
        account: &str,
    ) -> Result<BTreeMap<String, u128>, EngineError> {
        self.scan_account_u128_table(DELEGATED_IN, account)
    }

    pub fn list_account_pending_unstake_totals(
        &self,
        account: &str,
    ) -> Result<BTreeMap<String, u128>, EngineError> {
        self.scan_account_u128_table(PENDING_UNSTAKE_TOTALS, account)
    }

    pub fn list_account_pending_unstakes(
        &self,
        account: &str,
        limit: usize,
    ) -> Result<Vec<UnstakeRecord>, EngineError> {
        let cap = limit.clamp(1, 200);
        let r = self.begin_read()?;
        let idx = r.open_table(PENDING_UNSTAKES_BY_UNLOCK)?;
        let ut = r.open_table(UNSTAKES)?;
        let mut out = Vec::new();
        for entry in idx.iter()? {
            let (k, _) = entry?;
            let (_, uid) = k.value();
            let Some(v) = ut.get(uid)? else { continue };
            let rec: UnstakeRecord =
                serde_json::from_slice(v.value()).map_err(|e| EngineError::Storage(e.to_string()))?;
            if rec.account == account {
                out.push(rec);
                if out.len() >= cap {
                    break;
                }
            }
        }
        Ok(out)
    }

    /// O(k) indexed staker/governance snapshot for a given token symbol.
    pub fn list_symbol_stakers(
        &self,
        symbol: &str,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<StakerSummary>, EngineError> {
        let cap = limit.clamp(1, 500);
        let r = self.begin_read()?;
        let idx = r.open_table(STAKERS_BY_SYMBOL)?;
        let st_tbl = r.open_table(STAKED_BALANCES)?;
        let din_tbl = r.open_table(DELEGATED_IN)?;
        let dout_tbl = r.open_table(DELEGATED_OUT)?;
        let pu_tbl = r.open_table(PENDING_UNSTAKE_TOTALS)?;
        let mut out = Vec::new();
        for entry in idx.range((symbol, "")..=(symbol, "\u{10ffff}"))?.skip(offset) {
            let (k, _) = entry?;
            let (_, acct) = k.value();
            let bk = balance_key(acct, symbol);
            let staked = st_tbl.get(bk.as_str())?.map(|v| v.value()).unwrap_or(0);
            let delegated_in = din_tbl.get(bk.as_str())?.map(|v| v.value()).unwrap_or(0);
            let delegated_out = dout_tbl.get(bk.as_str())?.map(|v| v.value()).unwrap_or(0);
            let pending_unstake = pu_tbl.get(bk.as_str())?.map(|v| v.value()).unwrap_or(0);
            let effective_stake = staked.saturating_add(delegated_in);
            if effective_stake > 0 || delegated_out > 0 || pending_unstake > 0 {
                out.push(StakerSummary {
                    account: acct.to_string(),
                    staked,
                    delegated_in,
                    delegated_out,
                    effective_stake,
                    pending_unstake,
                });
                if out.len() >= cap {
                    break;
                }
            }
        }
        Ok(out)
    }

    /// O(k) B-tree prefix range scan for a single account's LP shares.
    pub fn list_account_lp_shares(
        &self,
        account: &str,
    ) -> Result<BTreeMap<String, u128>, EngineError> {
        self.scan_account_u128_table(LP_SHARES_BY_ACCOUNT, account)
    }

    pub fn list_pools(&self) -> Result<Vec<PoolRecord>, EngineError> {
        self.list_pools_paginated(500, 0)
    }

    pub fn list_pools_paginated(
        &self,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<PoolRecord>, EngineError> {
        let cap = limit.clamp(1, 500);
        let r = self.begin_read()?;
        let t = r.open_table(POOLS)?;
        let mut out = Vec::new();
        for entry in t.iter()?.skip(offset) {
            let (_, v) = entry?;
            let rec: PoolRecord =
                serde_json::from_slice(v.value()).map_err(|e| EngineError::Storage(e.to_string()))?;
            out.push(rec);
            if out.len() >= cap {
                break;
            }
        }
        Ok(out)
    }

    pub fn get_pool(&self, pool_id: &str) -> Result<Option<PoolRecord>, EngineError> {
        let r = self.begin_read()?;
        let t = r.open_table(POOLS)?;
        let res = match t.get(pool_id)? {
            Some(v) => Some(
                serde_json::from_slice(v.value())
                    .map_err(|e| EngineError::Storage(e.to_string()))?,
            ),
            None => None,
        };
        Ok(res)
    }

    pub fn list_orders(
        &self,
        token_filter: Option<&str>,
        asset_filter: Option<L1Asset>,
        status_filter: Option<OrderStatus>,
        limit: usize,
    ) -> Result<Vec<OrderRecord>, EngineError> {
        let cap = limit.clamp(1, 200);
        let r = self.begin_read()?;
        let t = r.open_table(ORDERS)?;
        let mut out = Vec::new();
        if status_filter == Some(OrderStatus::Open) {
            // Fast path: scan only active open orders via expiry index.
            let idx = r.open_table(OPEN_ORDERS_BY_EXPIRY)?;
            for entry in idx.iter()? {
                let (k, _) = entry?;
                let (_, oid) = k.value();
                let Some(v) = t.get(oid)? else { continue };
                let rec: OrderRecord = serde_json::from_slice(v.value())
                    .map_err(|e| EngineError::Storage(e.to_string()))?;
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
                out.push(rec);
                if out.len() >= cap {
                    break;
                }
            }
        } else {
            let mut scanned = 0usize;
            for entry in t.iter()?.rev() {
                scanned += 1;
                if scanned > MAX_EVENT_SCAN {
                    break;
                }
                let (_, v) = entry?;
                let rec: OrderRecord = serde_json::from_slice(v.value())
                    .map_err(|e| EngineError::Storage(e.to_string()))?;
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
                if out.len() >= cap {
                    break;
                }
            }
        }
        Ok(out)
    }

    pub fn list_active_claims(
        &self,
        token_filter: Option<&str>,
        asset_filter: Option<L1Asset>,
        limit: usize,
    ) -> Result<Vec<ClaimRecord>, EngineError> {
        let cap = limit.clamp(1, 200);
        let r = self.begin_read()?;
        let idx = r.open_table(ACTIVE_CLAIMS_BY_EXPIRY)?;
        let ct = r.open_table(CLAIMS)?;
        let mut out = Vec::new();
        for entry in idx.iter()? {
            let (k, _) = entry?;
            let (_, cid) = k.value();
            let Some(v) = ct.get(cid)? else { continue };
            let rec: ClaimRecord =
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
            out.push(rec);
            if out.len() >= cap {
                break;
            }
        }
        Ok(out)
    }

    pub fn list_vaults(&self) -> Result<Vec<(VaultRecord, u128, bool)>, EngineError> {
        let r = self.begin_read()?;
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
            if out.len() >= 200 {
                break;
            }
        }
        Ok(out)
    }

    pub fn list_withdrawals(
        &self,
        symbol: &str,
        limit: usize,
    ) -> Result<Vec<WithdrawalRecord>, EngineError> {
        let cap = limit.clamp(1, 200);
        let r = self.begin_read()?;
        let t = r.open_table(WITHDRAWALS)?;
        let mut out = Vec::new();
        let mut scanned = 0usize;
        for entry in t.iter()?.rev() {
            scanned += 1;
            if scanned > MAX_EVENT_SCAN {
                break;
            }
            let (_, v) = entry?;
            let rec: WithdrawalRecord =
                serde_json::from_slice(v.value()).map_err(|e| EngineError::Storage(e.to_string()))?;
            if rec.symbol == symbol {
                out.push(rec);
                if out.len() >= cap {
                    break;
                }
            }
        }
        Ok(out)
    }

    pub fn list_indexers(&self) -> Result<Vec<(IndexerRecord, bool)>, EngineError> {
        let r = self.begin_read()?;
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
            if out.len() >= 200 {
                break;
            }
        }
        Ok(out)
    }

    pub fn list_events(
        &self,
        account: Option<&str>,
        block_num: Option<u64>,
        limit: usize,
    ) -> Result<Vec<EventRecord>, EngineError> {
        let r = self.begin_read()?;
        let t = r.open_table(EVENTS)?;
        let mut out = Vec::new();
        let cap = limit.clamp(1, 200);
        if let Some(bn) = block_num {
            let idx = r.open_table(EVENTS_BY_BLOCK)?;
            for entry in idx.range((bn, 0)..=(bn, u64::MAX))? {
                let (k, _) = entry?;
                let (_, ev_id) = k.value();
                let Some(v) = t.get(ev_id)? else { continue };
                let rec: EventRecord = serde_json::from_slice(v.value())
                    .map_err(|e| EngineError::Storage(e.to_string()))?;
                if let Some(acct) = account {
                    if rec.actor != acct {
                        continue;
                    }
                }
                out.push(rec);
                if out.len() >= cap {
                    break;
                }
            }
            return Ok(out);
        }

        let mut scanned = 0usize;
        for entry in t.iter()?.rev() {
            scanned += 1;
            if scanned > MAX_EVENT_SCAN {
                break;
            }
            let (_, v) = entry?;
            let rec: EventRecord =
                serde_json::from_slice(v.value()).map_err(|e| EngineError::Storage(e.to_string()))?;
            if let Some(acct) = account {
                if rec.actor != acct {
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
        let r = self.begin_read()?;
        let t = r.open_table(TX_RESULTS)?;
        let res = match t.get(tx_id)? {
            Some(v) => Some(
                serde_json::from_slice(v.value())
                    .map_err(|e| EngineError::Storage(e.to_string()))?,
            ),
            None => None,
        };
        Ok(res)
    }

    /// Deterministically apply a single irreversible Hive L1 block inside one ACID transaction.
    pub fn apply_block(&self, block: &HiveBlock) -> Result<BlockSummary, EngineError> {
        let w = self.begin_write()?;
        let (expected, last_block_id) = {
            let meta = w.open_table(META)?;
            let synced = read_u64_meta(&meta, "synced_block")?;
            let expected = synced.checked_add(1).ok_or(ProtocolError::Overflow)?;
            let prev_id = meta
                .get("last_block_id")?
                .map(|v| String::from_utf8_lossy(v.value()).to_string())
                .unwrap_or_default();
            (expected, prev_id)
        };
        if block.block_num != expected {
            return Err(EngineError::NonContiguousBlock {
                expected,
                got: block.block_num,
            });
        }
        // Verify Hive hash-chain linkage between consecutive blocks!
        if !last_block_id.is_empty() && !block.previous.is_empty() && block.previous != last_block_id {
            return Err(EngineError::BrokenHashChain {
                block_num: block.block_num,
            });
        }

        let prev_root = {
            let meta = w.open_table(META)?;
            read_bytes_meta(&meta, "state_root")?
        };
        let mut hasher = blake3::Hasher::new();
        hasher.update(&prev_root);
        hasher.update(&block.block_num.to_be_bytes());

        // 1. Record Hive L1 witness header and rolling 21-block entropy window.
        if !block.witness.is_empty() {
            let mut wt = w.open_table(WITNESS_LAST_BLOCK)?;
            wt.insert(block.witness.as_str(), block.block_num)?;
        }
        let recent_ids = update_recent_block_ids(&w, &block.block_id)?;

        // 2. Deterministic block-start hooks (O(K) indexed expirations & multi-block epoch reward rotation).
        let hook_muts = run_block_start_hooks(&w, block, &recent_ids)?;
        apply_mutations(&w, &hook_muts, block.block_num, "__block__", 0, &mut hasher)?;

        // 3. Process transactions and operations in canonical (tx_idx, op_idx) order.
        let mut ops_applied: u64 = 0;
        for tx in &block.transactions {
            let mut tx_results: Vec<TxOpResult> = Vec::new();
            for (op_idx, op) in tx.operations.iter().enumerate() {
                let op_idx_u32 = op_idx as u32;
                match op {
                    HiveOperation::CustomJson(cj) => match parse_custom_json(cj) {
                        // Do NOT store unauthenticated / parse-failing spam in TX_RESULTS (blocks H-2 disk bloat!).
                        Ok(None) | Err(_) => {}
                        Ok(Some(parsed)) => {
                            let kind = op_kind_name(&parsed.op).to_string();
                            match execute_protocol_op(&w, block.block_num, &parsed) {
                                Ok(muts) => {
                                    // Record local non-consensus OHLCV candlesticks on successful swaps
                                    // BEFORE muts overwrites old pool volumes.
                                    if matches!(parsed.op, ProtocolOp::PoolSwap { .. })
                                        && !muts.pools.is_empty()
                                    {
                                        record_swap_candles(
                                            &w,
                                            block.block_num,
                                            &block.timestamp,
                                            &muts.pools,
                                        )?;
                                    }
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
                                        error: Some(truncate_err(&e.to_string())),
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
                                    error: Some(truncate_err(&e.to_string())),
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
                let mut tr_idx = w.open_table(TX_RESULTS_BY_BLOCK)?;
                let bytes = serde_json::to_vec(&tx_results)
                    .map_err(|e| EngineError::Storage(e.to_string()))?;
                tr_tbl.insert(tx.tx_id.as_str(), bytes.as_slice())?;
                tr_idx.insert((block.block_num, tx.tx_id.as_str()), ())?;
            }
        }

        // 4. Optional rolling non-consensus history & short-candle pruning (disabled in archive mode).
        prune_old_history(&w, block.block_num, self.history_retention_blocks)?;

        // 5. Finalize rolling state_root and periodic checkpoint_root.
        let new_root = hasher.finalize();
        {
            let mut meta = w.open_table(META)?;
            meta.insert("synced_block", block.block_num.to_be_bytes().as_slice())?;
            meta.insert("state_root", new_root.as_bytes().as_slice())?;
            if !block.block_id.is_empty() {
                meta.insert("last_block_id", block.block_id.as_bytes())?;
            }
            let old_ops = read_u64_meta(&meta, "op_count")?;
            meta.insert("op_count", (old_ops + ops_applied).to_be_bytes().as_slice())?;
        }

        let checkpoint_root = if block.block_num.is_multiple_of(CHECKPOINT_INTERVAL) {
            let cp = compute_checkpoint_root(&w)?;
            let mut meta = w.open_table(META)?;
            meta.insert("checkpoint_root", cp.as_bytes().as_slice())?;
            Some(hex::encode(cp.as_bytes()))
        } else {
            None
        };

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

        // Daily physical compaction on light nodes after pruning (~every 24h = 28,800 blocks).
        if self.history_retention_blocks.is_some()
            && block.block_num > self.genesis_block
            && block.block_num.is_multiple_of(28_800)
        {
            let _ = self.compact();
        }

        Ok(BlockSummary {
            block_num: block.block_num,
            state_root: hex::encode(new_root.as_bytes()),
            checkpoint_root,
            ops_applied,
        })
    }
}

fn init_or_verify_tables(db: &Database, cli_genesis: u64) -> Result<u64, EngineError> {
    let w = db.begin_write()?;
    let persisted_genesis = {
        let mut meta = w.open_table(META)?;
        let _ = w.open_table(STATE_ROOTS)?;
        let _ = w.open_table(TOKENS)?;
        let _ = w.open_table(RESERVE_BURNS)?;
        let _ = w.open_table(RESERVATIONS)?;
        let _ = w.open_table(BALANCES)?;
        let _ = w.open_table(STAKED_BALANCES)?;
        let _ = w.open_table(DELEGATIONS)?;
        let _ = w.open_table(DELEGATED_OUT)?;
        let _ = w.open_table(DELEGATED_IN)?;
        let _ = w.open_table(PENDING_UNSTAKE_TOTALS)?;
        let _ = w.open_table(UNSTAKES)?;
        let _ = w.open_table(PENDING_UNSTAKES_BY_UNLOCK)?;
        let _ = w.open_table(ACCOUNT_PENDING_UNSTAKES)?;
        let _ = w.open_table(STAKERS_BY_SYMBOL)?;
        let _ = w.open_table(POOLS)?;
        let _ = w.open_table(LP_SHARES)?;
        let _ = w.open_table(LP_SHARES_BY_ACCOUNT)?;
        let _ = w.open_table(ORDERS)?;
        let _ = w.open_table(OPEN_ORDERS_BY_EXPIRY)?;
        let _ = w.open_table(ACCOUNT_OPEN_ORDERS)?;
        let _ = w.open_table(CLAIMS)?;
        let _ = w.open_table(ACTIVE_CLAIMS_BY_EXPIRY)?;
        let _ = w.open_table(VAULTS)?;
        let _ = w.open_table(VAULT_BY_ACCOUNT)?;
        let _ = w.open_table(WITHDRAWALS)?;
        let _ = w.open_table(WITNESS_LAST_BLOCK)?;
        let _ = w.open_table(INDEXERS)?;
        let _ = w.open_table(EVENTS)?;
        let _ = w.open_table(EVENTS_BY_BLOCK)?;
        let _ = w.open_table(TX_RESULTS)?;
        let _ = w.open_table(TX_RESULTS_BY_BLOCK)?;
        let _ = w.open_table(CANDLES)?;
        let _ = w.open_table(CANDLES_BY_BUCKET)?;

        let existing_genesis = meta
            .get("genesis_block")?
            .map(|existing| -> Result<u64, EngineError> {
                let bytes: [u8; 8] = existing
                    .value()
                    .try_into()
                    .map_err(|_| EngineError::Storage("corrupt genesis_block".into()))?;
                Ok(u64::from_be_bytes(bytes))
            })
            .transpose()?;

        if let Some(db_genesis) = existing_genesis {
            if cli_genesis != 0 && cli_genesis != db_genesis {
                return Err(EngineError::GenesisMismatch {
                    db_genesis,
                    cli_genesis,
                });
            }
            db_genesis
        } else {
            if cli_genesis == 0 {
                return Err(EngineError::InvalidGenesisBlock);
            }
            meta.insert("genesis_block", cli_genesis.to_be_bytes().as_slice())?;
            let pre_genesis = cli_genesis - 1;
            meta.insert("synced_block", pre_genesis.to_be_bytes().as_slice())?;
            let initial_root = blake3::hash(
                format!("{PROTOCOL_ID}:{PROTOCOL_VERSION}:{cli_genesis}").as_bytes(),
            );
            meta.insert("state_root", initial_root.as_bytes().as_slice())?;
            meta.insert("checkpoint_root", initial_root.as_bytes().as_slice())?;
            meta.insert("last_block_id", b"".as_slice())?;
            meta.insert("recent_block_ids", b"[]".as_slice())?;
            meta.insert("op_count", 0u64.to_be_bytes().as_slice())?;
            meta.insert("next_order_id", 1u64.to_be_bytes().as_slice())?;
            meta.insert("next_claim_id", 1u64.to_be_bytes().as_slice())?;
            meta.insert("next_burn_id", 1u64.to_be_bytes().as_slice())?;
            meta.insert("next_unstake_id", 1u64.to_be_bytes().as_slice())?;
            meta.insert("next_event_id", 1u64.to_be_bytes().as_slice())?;

            let epoch = cli_genesis / EPOCH_BLOCKS;
            let reward_state = RewardEpochState {
                epoch,
                epoch_start_block: epoch * EPOCH_BLOCKS,
                epoch_end_block: (epoch + 1) * EPOCH_BLOCKS - 1,
                recipient: NULL_ACCOUNT.to_string(),
                prev_recipient: None,
                prev_recipient_grace_until: 0,
                total_hive_distributed: 0,
            };
            let bytes = serde_json::to_vec(&reward_state)
                .map_err(|e| EngineError::Storage(e.to_string()))?;
            meta.insert("reward_state", bytes.as_slice())?;
            cli_genesis
        }
    };
    w.commit()?;
    Ok(persisted_genesis)
}

fn update_recent_block_ids(
    w: &WriteTransaction,
    block_id: &str,
) -> Result<Vec<String>, EngineError> {
    let mut meta = w.open_table(META)?;
    let mut ids: Vec<String> = match meta.get("recent_block_ids")? {
        Some(v) => serde_json::from_slice(v.value()).unwrap_or_default(),
        None => Vec::new(),
    };
    if !block_id.is_empty() {
        ids.push(block_id.to_string());
        if ids.len() > ENTROPY_BLOCK_WINDOW {
            let excess = ids.len() - ENTROPY_BLOCK_WINDOW;
            ids.drain(0..excess);
        }
        let bytes = serde_json::to_vec(&ids).map_err(|e| EngineError::Storage(e.to_string()))?;
        meta.insert("recent_block_ids", bytes.as_slice())?;
    }
    Ok(ids)
}

fn record_swap_candles(
    w: &WriteTransaction,
    block_num: u64,
    timestamp: &str,
    updated_pools: &BTreeMap<String, PoolRecord>,
) -> Result<(), EngineError> {
    let mut updates: Vec<(String, f64, u128, u128)> = Vec::new();
    for (pool_id, new_pool) in updated_pools {
        let Some(old_pool) = read_pool_w(w, pool_id)? else {
            continue;
        };
        let vol_a = new_pool.cumulative_vol_a.saturating_sub(old_pool.cumulative_vol_a);
        let vol_b = new_pool.cumulative_vol_b.saturating_sub(old_pool.cumulative_vol_b);
        if (vol_a == 0 && vol_b == 0) || new_pool.reserve_a == 0 || new_pool.reserve_b == 0 {
            continue;
        }
        let prec_a = read_token_w(w, &new_pool.token_a)?
            .map(|t| t.precision)
            .unwrap_or(3);
        let prec_b = read_token_w(w, &new_pool.token_b)?
            .map(|t| t.precision)
            .unwrap_or(3);
        let human_a = (new_pool.reserve_a as f64) / 10f64.powi(i32::from(prec_a));
        let human_b = (new_pool.reserve_b as f64) / 10f64.powi(i32::from(prec_b));
        if human_a > 0.0 && human_b.is_finite() {
            let price = human_b / human_a;
            if price.is_finite() && price > 0.0 {
                updates.push((pool_id.clone(), price, vol_a, vol_b));
            }
        }
    }
    if updates.is_empty() {
        return Ok(());
    }

    let mut ct = w.open_table(CANDLES)?;
    let mut cidx = w.open_table(CANDLES_BY_BUCKET)?;
    for (pool_id, price, vol_a, vol_b) in updates {
        for iv in CandleInterval::ALL {
            let iv_str = iv.as_str();
            let bucket = (block_num / iv.blocks()) * iv.blocks();
            let existing = ct
                .get((pool_id.as_str(), iv_str, bucket))?
                .map(|v| {
                    serde_json::from_slice::<CandleRecord>(v.value())
                        .map_err(|e| EngineError::Storage(e.to_string()))
                })
                .transpose()?;
            let rec = match existing {
                Some(mut c) => {
                    if price > c.high {
                        c.high = price;
                    }
                    if price < c.low {
                        c.low = price;
                    }
                    c.close = price;
                    c.volume_a = c.volume_a.saturating_add(vol_a);
                    c.volume_b = c.volume_b.saturating_add(vol_b);
                    c.trades = c.trades.saturating_add(1);
                    c
                }
                None => CandleRecord {
                    bucket_block: bucket,
                    timestamp: timestamp.to_string(),
                    open: price,
                    high: price,
                    low: price,
                    close: price,
                    volume_a: vol_a,
                    volume_b: vol_b,
                    trades: 1,
                },
            };
            let bytes =
                serde_json::to_vec(&rec).map_err(|e| EngineError::Storage(e.to_string()))?;
            ct.insert((pool_id.as_str(), iv_str, bucket), bytes.as_slice())?;
            cidx.insert((iv_str, bucket, pool_id.as_str()), ())?;
        }
    }
    Ok(())
}

fn prune_old_history(
    w: &WriteTransaction,
    block_num: u64,
    retention_blocks: Option<u64>,
) -> Result<(), EngineError> {
    let Some(ret) = retention_blocks else {
        // Archive mode (`history_days == 0`): keep all events, tx_results, and candles forever!
        return Ok(());
    };
    if let Some(cutoff) = block_num.checked_sub(ret) {
        // Prune EVENTS <= cutoff (bounded per block so catchup never spikes)
        {
            let mut idx = w.open_table(EVENTS_BY_BLOCK)?;
            let mut ev = w.open_table(EVENTS)?;
            let keys: Vec<(u64, u64)> = idx
                .range(..=(cutoff, u64::MAX))?
                .take(500)
                .filter_map(|e| e.ok().map(|(k, _)| k.value()))
                .collect();
            for (bn, eid) in keys {
                idx.remove((bn, eid))?;
                ev.remove(eid)?;
            }
        }
        // Prune TX_RESULTS <= cutoff
        {
            let mut idx = w.open_table(TX_RESULTS_BY_BLOCK)?;
            let mut tr = w.open_table(TX_RESULTS)?;
            let keys: Vec<(u64, String)> = idx
                .range(..=(cutoff, "\u{10FFFF}"))?
                .take(500)
                .filter_map(|e| e.ok().map(|(k, _)| (k.value().0, k.value().1.to_string())))
                .collect();
            for (bn, txid) in keys {
                idx.remove((bn, txid.as_str()))?;
                tr.remove(txid.as_str())?;
            }
        }
    }

    // Prune short-timeframe candles (`5m` > 7d, `15m` > 30d, `1h` > 180d); `4h` & `1d` kept forever.
    {
        let mut cidx = w.open_table(CANDLES_BY_BUCKET)?;
        let mut ct = w.open_table(CANDLES)?;
        for iv in CandleInterval::ALL {
            let Some(iv_ret) = iv.light_retention_blocks() else {
                continue;
            };
            let Some(cutoff) = block_num.checked_sub(iv_ret) else {
                continue;
            };
            let iv_str = iv.as_str();
            let keys: Vec<(u64, String)> = cidx
                .range((iv_str, 0u64, "")..=(iv_str, cutoff, "\u{10FFFF}"))?
                .take(200)
                .filter_map(|e| e.ok().map(|(k, _)| (k.value().1, k.value().2.to_string())))
                .collect();
            for (bucket, pid) in keys {
                cidx.remove((iv_str, bucket, pid.as_str()))?;
                ct.remove((pid.as_str(), iv_str, bucket))?;
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Block-start hooks (O(K) indexed expirations & multi-block epoch reward selection)
// ---------------------------------------------------------------------------

fn run_block_start_hooks(
    w: &WriteTransaction,
    block: &HiveBlock,
    recent_block_ids: &[String],
) -> Result<OpMutations, EngineError> {
    let mut m = OpMutations::default();
    let bn = block.block_num;

    // A. Expire stale symbol reservations & reserve-burns (bounded table, 50 HIVE each).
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
        let rb_tbl = w.open_table(RESERVE_BURNS)?;
        for entry in rb_tbl.iter()? {
            let (k, v) = entry?;
            if v.value() < bn {
                m.reserve_burns_del.insert(k.value().to_string());
            }
        }
    }

    // B. O(K) indexed claim expiration (capped at MAX_EXPIRIES_PER_BLOCK FIFO).
    let mut order_cache: BTreeMap<u64, OrderRecord> = BTreeMap::new();
    let mut processed_expiries = 0usize;
    if bn > 0 {
        let idx = w.open_table(ACTIVE_CLAIMS_BY_EXPIRY)?;
        let claims_tbl = w.open_table(CLAIMS)?;
        let orders_tbl = w.open_table(ORDERS)?;
        let expired_claims: Vec<(u64, u64)> = idx
            .range(..=(bn - 1, u64::MAX))?
            .take(MAX_EXPIRIES_PER_BLOCK)
            .filter_map(|e| e.ok().map(|(k, _)| k.value()))
            .collect();

        for (exp_blk, cid) in expired_claims {
            processed_expiries += 1;
            m.active_claims_expiry_del.insert((exp_blk, cid));
            let Some(cv) = claims_tbl.get(cid)? else { continue };
            let mut claim: ClaimRecord = serde_json::from_slice(cv.value())
                .map_err(|e| EngineError::Storage(e.to_string()))?;
            if claim.status != ClaimStatus::Active {
                continue;
            }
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
                let cur = staged_balance(w, &m, &order.seller, &order.token)?;
                m.balances.insert(
                    balance_key(&order.seller, &order.token),
                    cur.saturating_add(claim.token_amount),
                );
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

    // C. O(K) indexed open-order expiration (respecting remaining per-block expiry budget).
    let remaining_budget = MAX_EXPIRIES_PER_BLOCK.saturating_sub(processed_expiries);
    if bn > 0 && remaining_budget > 0 {
        let idx = w.open_table(OPEN_ORDERS_BY_EXPIRY)?;
        let orders_tbl = w.open_table(ORDERS)?;
        let expired_orders: Vec<(u64, u64)> = idx
            .range(..=(bn - 1, u64::MAX))?
            .take(remaining_budget)
            .filter_map(|e| e.ok().map(|(k, _)| k.value()))
            .collect();

        for (exp_blk, oid) in expired_orders {
            processed_expiries += 1;
            m.open_orders_expiry_del.insert((exp_blk, oid));
            let mut order = match order_cache.remove(&oid) {
                Some(o) => o,
                None => {
                    let Some(ov) = orders_tbl.get(oid)? else { continue };
                    serde_json::from_slice(ov.value())
                        .map_err(|e| EngineError::Storage(e.to_string()))?
                }
            };
            if order.status == OrderStatus::Open {
                let refund = order.sell_available;
                order.sell_available = 0;
                order.status = OrderStatus::Expired;
                if refund > 0 {
                    let cur = staged_balance(w, &m, &order.seller, &order.token)?;
                    m.balances.insert(
                        balance_key(&order.seller, &order.token),
                        cur.saturating_add(refund),
                    );
                }
                let open_cnt = staged_open_order_count(w, &m, &order.seller)?;
                m.account_open_orders
                    .insert(order.seller.clone(), open_cnt.saturating_sub(1));
            }
            m.orders.insert(oid, order);
        }
    }
    // Flush any remaining orders modified by claim expirations above.
    for (oid, order) in order_cache {
        m.orders.insert(oid, order);
    }

    // C2. O(K) indexed pending unstake & undelegate cooldown releases (sharing per-block budget).
    let unstake_budget = MAX_EXPIRIES_PER_BLOCK.saturating_sub(processed_expiries);
    if unstake_budget > 0 {
        let idx = w.open_table(PENDING_UNSTAKES_BY_UNLOCK)?;
        let ut = w.open_table(UNSTAKES)?;
        let ready: Vec<(u64, u64)> = idx
            .range(..=(bn, u64::MAX))?
            .take(unstake_budget)
            .filter_map(|e| e.ok().map(|(k, _)| k.value()))
            .collect();

        for (unlock_blk, uid) in ready {
            m.pending_unstakes_unlock_del.insert((unlock_blk, uid));
            let Some(uv) = ut.get(uid)? else { continue };
            let mut rec: UnstakeRecord =
                serde_json::from_slice(uv.value()).map_err(|e| EngineError::Storage(e.to_string()))?;
            if rec.status != UnstakeStatus::Pending {
                continue;
            }
            rec.status = UnstakeStatus::Completed;
            let bk = balance_key(&rec.account, &rec.symbol);
            let cur_pu = staged_pending_unstake_total(w, &m, &rec.account, &rec.symbol)?;
            m.pending_unstake_totals
                .insert(bk.clone(), cur_pu.saturating_sub(rec.amount));
            let cur_cnt = staged_pending_unstake_count(w, &m, &rec.account, &rec.symbol)?;
            m.account_pending_unstakes
                .insert(bk.clone(), cur_cnt.saturating_sub(1));

            match rec.kind {
                UnstakeKind::Unstake => {
                    let cur_liq = staged_balance(w, &m, &rec.account, &rec.symbol)?;
                    m.balances
                        .insert(bk, cur_liq.saturating_add(rec.amount));
                    m.events.push((
                        "token.unstake_completed".into(),
                        rec.account.clone(),
                        serde_json::json!({
                            "unstake_id": rec.unstake_id,
                            "symbol": rec.symbol,
                            "amount": rec.amount.to_string(),
                        }),
                    ));
                }
                UnstakeKind::Undelegate => {
                    let cur_st = staged_staked(w, &m, &rec.account, &rec.symbol)?;
                    m.staked_balances
                        .insert(bk, cur_st.saturating_add(rec.amount));
                    m.events.push((
                        "token.undelegate_completed".into(),
                        rec.account.clone(),
                        serde_json::json!({
                            "unstake_id": rec.unstake_id,
                            "symbol": rec.symbol,
                            "amount": rec.amount.to_string(),
                        }),
                    ));
                }
            }
            sync_staker_index(w, &mut m, &rec.symbol, &rec.account)?;
            m.unstakes.insert(uid, rec);
        }
    }

    // D. Epoch boundary: deterministically select the Indexer Reward Recipient using 21-block entropy
    //    and prune inactive stale indexers.
    let cur_epoch = bn / EPOCH_BLOCKS;
    let cur_reward = read_reward_state_w(w)?;
    if cur_epoch > cur_reward.epoch {
        let min_epoch = cur_epoch.saturating_sub(HEARTBEAT_WINDOW_EPOCHS);
        let witness_tbl = w.open_table(WITNESS_LAST_BLOCK)?;
        let idx_tbl = w.open_table(INDEXERS)?;

        let mut eligible: Vec<(String, u64)> = Vec::new();
        let mut total_weight: u64 = 0;
        for entry in idx_tbl.iter()? {
            let (_, v) = entry?;
            let rec: IndexerRecord =
                serde_json::from_slice(v.value()).map_err(|e| EngineError::Storage(e.to_string()))?;
            let weight = rec
                .heartbeat_epochs
                .iter()
                .filter(|&&e| e >= min_epoch && e < cur_epoch)
                .count() as u64;
            if weight == 0 {
                m.indexers_del.insert(rec.account);
                continue;
            }
            let witness_ok = witness_tbl
                .get(rec.account.as_str())?
                .map(|b| bn.saturating_sub(b.value()) <= WITNESS_LOOKBACK_BLOCKS)
                .unwrap_or(false);
            if !witness_ok {
                continue;
            }
            if weight >= HEARTBEAT_MIN_EPOCHS {
                total_weight = total_weight.saturating_add(weight);
                eligible.push((rec.account, weight));
            }
        }

        let recipient = if total_weight == 0 {
            NULL_ACCOUNT.to_string()
        } else {
            // Mix all recent 21 irreversible block IDs so no single witness can grind epoch selection.
            let mut h = blake3::Hasher::new();
            for bid in recent_block_ids {
                h.update(bid.as_bytes());
            }
            h.update(&cur_epoch.to_be_bytes());
            h.update(b"hivedex-indexer-reward-v1");
            let digest = h.finalize();
            let roll =
                u64::from_be_bytes(digest.as_bytes()[0..8].try_into().unwrap()) % total_weight;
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

        let epoch_start = cur_epoch * EPOCH_BLOCKS;
        m.reward_state = Some(RewardEpochState {
            epoch: cur_epoch,
            epoch_start_block: epoch_start,
            epoch_end_block: (cur_epoch + 1) * EPOCH_BLOCKS - 1,
            recipient: recipient.clone(),
            prev_recipient: Some(cur_reward.recipient),
            prev_recipient_grace_until: epoch_start + EPOCH_GRACE_BLOCKS,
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
            initial_supply,
            unstake_cooldown_blocks,
            backing_asset,
            vault_account,
            withdraw_fee_bps,
            metadata,
        } => {
            let sym = symbol.as_str();
            if read_token_w(w, sym)?.is_some() {
                return Err(EngineError::Rejected("token already exists".into()));
            }
            let res = read_reservation_w(w, sym)?.ok_or_else(|| {
                EngineError::Rejected("symbol not reserved (send 25 HIVE burn + 25 HIVE reward)".into())
            })?;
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

            let (final_precision, final_mintable, final_max_supply, final_initial_supply, final_cooldown) =
                match mode {
                    TokenMode::Standard => {
                        let init_sup = initial_supply.unwrap_or(0);
                        if init_sup > *max_supply {
                            return Err(EngineError::Rejected(
                                "initial_supply exceeds max_supply".into(),
                            ));
                        }
                        if !*mintable && init_sup == 0 {
                            return Err(EngineError::Rejected(
                                "non-mintable standard token requires initial_supply > 0".into(),
                            ));
                        }
                        let cd = unstake_cooldown_blocks.unwrap_or(0);
                        if cd != 0
                            && !(MIN_UNSTAKE_COOLDOWN_BLOCKS..=MAX_UNSTAKE_COOLDOWN_BLOCKS)
                                .contains(&cd)
                        {
                            return Err(EngineError::Rejected(
                                "unstake_cooldown_blocks must be 0 or 1200..=806400".into(),
                            ));
                        }
                        (*precision, *mintable, *max_supply, init_sup, cd)
                    }
                    TokenMode::L1Backed => {
                        if initial_supply.unwrap_or(0) > 0 {
                            return Err(EngineError::Rejected(
                                "l1_backed token cannot have initial_supply".into(),
                            ));
                        }
                        if unstake_cooldown_blocks.unwrap_or(0) > 0 {
                            return Err(EngineError::Rejected(
                                "l1_backed vault tokens cannot enable staking".into(),
                            ));
                        }
                        let asset = backing_asset.ok_or_else(|| {
                            EngineError::Rejected("l1_backed requires backing_asset".into())
                        })?;
                        let vault_acct = vault_account.as_ref().ok_or_else(|| {
                            EngineError::Rejected("l1_backed requires vault_account".into())
                        })?;
                        // CRITICAL FIX (C-2): vault_account MUST be the authenticated sender and never @null!
                        if vault_acct.as_str() != sender || sender == NULL_ACCOUNT {
                            return Err(EngineError::Rejected(
                                "l1_backed vault_account must match sender and cannot be @null".into(),
                            ));
                        }
                        let wfee = withdraw_fee_bps.unwrap_or(0);
                        if wfee > MAX_VAULT_WITHDRAW_FEE_BPS {
                            return Err(EngineError::Rejected("withdraw_fee_bps exceeds 100".into()));
                        }
                        let vak = vault_account_key(vault_acct.as_str(), asset.as_str());
                        if read_vault_symbol_by_account_w(w, &vak)?.is_some() {
                            return Err(EngineError::Rejected(
                                "vault_account already bound for this asset".into(),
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
                        // Force MAX_SUPPLY_CAP on l1_backed tokens so valid L1 deposits can never hit a cap.
                        (HIVE_L1_PRECISION, false, MAX_SUPPLY_CAP, 0, 0)
                    }
                };

            let meta = metadata.clone().unwrap_or(TokenMetadata {
                name: sym.to_string(),
                icon_url: String::new(),
                website: String::new(),
                description: String::new(),
                metadata_uri: String::new(),
            });
            m.tokens.insert(
                sym.to_string(),
                TokenRecord {
                    symbol: sym.to_string(),
                    issuer: sender.to_string(),
                    precision: final_precision,
                    max_supply: final_max_supply,
                    supply: final_initial_supply,
                    mintable: final_mintable,
                    mode: *mode,
                    unstake_cooldown_blocks: final_cooldown,
                    created_block: block_num,
                    last_meta_block: 0,
                    metadata: meta,
                },
            );
            if final_initial_supply > 0 {
                m.balances
                    .insert(balance_key(sender, sym), final_initial_supply);
            }
            m.reservations_del.insert(sym.to_string());
            m.events.push((
                "token.created".into(),
                sender.to_string(),
                serde_json::json!({
                    "symbol": sym,
                    "mode": mode,
                    "initial_supply": final_initial_supply.to_string(),
                    "unstake_cooldown_blocks": final_cooldown,
                }),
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
            let to_bal = staged_balance(w, &m, to.as_str(), symbol.as_str())?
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
            if !tok.mintable {
                return Err(EngineError::Rejected("mint already renounced".into()));
            }
            tok.mintable = false;
            m.tokens.insert(tok.symbol.clone(), tok);
            m.events.push((
                "token.mint_renounced".into(),
                sender.to_string(),
                serde_json::json!({ "symbol": symbol.as_str() }),
            ));
        }

        ProtocolOp::TokenTransferIssuer { symbol, new_issuer } => {
            let mut tok = read_token_w(w, symbol.as_str())?
                .ok_or_else(|| EngineError::Rejected("token not found".into()))?;
            if tok.issuer != sender {
                return Err(EngineError::Rejected("only issuer can transfer issuer role".into()));
            }
            if new_issuer.as_str() == sender {
                return Err(EngineError::Rejected("new_issuer matches current issuer".into()));
            }
            tok.issuer = new_issuer.as_str().to_string();
            if new_issuer.as_str() == NULL_ACCOUNT {
                tok.mintable = false;
            }
            m.tokens.insert(tok.symbol.clone(), tok);
            m.events.push((
                "token.issuer_transferred".into(),
                sender.to_string(),
                serde_json::json!({
                    "symbol": symbol.as_str(),
                    "new_issuer": new_issuer.as_str(),
                }),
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
            if to.as_str() == NULL_ACCOUNT {
                return Err(EngineError::Rejected(
                    "use token.burn instead of transferring to @null".into(),
                ));
            }
            if read_token_w(w, symbol.as_str())?.is_none() {
                return Err(EngineError::Rejected("token not found".into()));
            }
            let from_bal = staged_balance(w, &m, sender, symbol.as_str())?;
            if from_bal < *amount {
                return Err(EngineError::Rejected("insufficient balance".into()));
            }
            m.balances
                .insert(balance_key(sender, symbol.as_str()), from_bal - *amount);
            let to_bal = staged_balance(w, &m, to.as_str(), symbol.as_str())?
                .checked_add(*amount)
                .ok_or(ProtocolError::Overflow)?;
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
            let from_bal = staged_balance(w, &m, sender, symbol.as_str())?;
            if from_bal < *amount {
                return Err(EngineError::Rejected("insufficient balance".into()));
            }

            if tok.mode == TokenMode::L1Backed {
                if *amount < MIN_VAULT_BURN_RAW {
                    return Err(EngineError::Rejected(
                        "l1_backed burn requires >= 1.000 HIVE/HBD".into(),
                    ));
                }
                let mut vault = read_vault_w(w, symbol.as_str())?
                    .ok_or_else(|| EngineError::Storage("missing vault record".into()))?;
                // CRITICAL FIX (C-1): Waive fee when sender == vault_account & ALWAYS read via staged_balance!
                let fee = if sender == vault.vault_account {
                    0
                } else {
                    compute_bps_ceil(*amount, vault.withdraw_fee_bps)?
                };
                if fee >= *amount {
                    return Err(EngineError::Rejected("burn amount too small after fee".into()));
                }
                let net_l1 = *amount - fee;
                tok.supply = tok
                    .supply
                    .checked_sub(net_l1)
                    .ok_or(ProtocolError::Overflow)?;

                // Deduct from sender first, then credit fee via staged_balance (cannot clobber!).
                m.balances
                    .insert(balance_key(sender, symbol.as_str()), from_bal - *amount);
                if fee > 0 {
                    let vbal = staged_balance(w, &m, &vault.vault_account, symbol.as_str())?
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
                m.balances
                    .insert(balance_key(sender, symbol.as_str()), from_bal - *amount);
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
            if tok.last_meta_block > 0
                && block_num.saturating_sub(tok.last_meta_block) < SET_META_COOLDOWN_BLOCKS
            {
                return Err(EngineError::Rejected("token.set_meta cooldown active".into()));
            }
            if tok.metadata == *metadata {
                return Err(EngineError::Rejected("metadata unchanged".into()));
            }
            tok.metadata = metadata.clone();
            tok.last_meta_block = block_num;
            m.tokens.insert(tok.symbol.clone(), tok);
            m.events.push((
                "token.meta_updated".into(),
                sender.to_string(),
                serde_json::json!({ "symbol": symbol.as_str() }),
            ));
        }

        ProtocolOp::TokenStake { symbol, amount, to } => {
            if *amount == 0 {
                return Err(EngineError::Rejected("amount must be > 0".into()));
            }
            let sym = symbol.as_str();
            let tok = read_token_w(w, sym)?
                .ok_or_else(|| EngineError::Rejected("token not found".into()))?;
            if tok.unstake_cooldown_blocks == 0 {
                return Err(EngineError::Rejected("staking is not enabled for this token".into()));
            }
            let recipient = to.as_ref().map(|a| a.as_str()).unwrap_or(sender);
            if recipient == NULL_ACCOUNT {
                return Err(EngineError::Rejected("cannot stake to @null".into()));
            }
            let from_bal = staged_balance(w, &m, sender, sym)?;
            if from_bal < *amount {
                return Err(EngineError::Rejected("insufficient liquid balance".into()));
            }
            m.balances.insert(balance_key(sender, sym), from_bal - *amount);
            let cur_st = staged_staked(w, &m, recipient, sym)?
                .checked_add(*amount)
                .ok_or(ProtocolError::Overflow)?;
            m.staked_balances.insert(balance_key(recipient, sym), cur_st);
            sync_staker_index(w, &mut m, sym, recipient)?;
            m.events.push((
                "token.staked".into(),
                sender.to_string(),
                serde_json::json!({
                    "symbol": sym,
                    "to": recipient,
                    "amount": amount.to_string(),
                }),
            ));
        }

        ProtocolOp::TokenUnstake { symbol, amount } => {
            if *amount == 0 {
                return Err(EngineError::Rejected("amount must be > 0".into()));
            }
            let sym = symbol.as_str();
            let tok = read_token_w(w, sym)?
                .ok_or_else(|| EngineError::Rejected("token not found".into()))?;
            if tok.unstake_cooldown_blocks == 0 {
                return Err(EngineError::Rejected("staking is not enabled for this token".into()));
            }
            let cur_st = staged_staked(w, &m, sender, sym)?;
            if cur_st < *amount {
                return Err(EngineError::Rejected("insufficient staked balance".into()));
            }
            let cur_cnt = staged_pending_unstake_count(w, &m, sender, sym)?;
            if cur_cnt >= MAX_PENDING_UNSTAKES_PER_ACCOUNT_TOKEN {
                return Err(EngineError::Rejected(
                    "max 10 concurrent pending unstakes per token reached".into(),
                ));
            }
            let bk = balance_key(sender, sym);
            let unstake_id = read_meta_u64_w(w, "next_unstake_id")?;
            let unlock_block = block_num.saturating_add(tok.unstake_cooldown_blocks);
            m.next_unstake_id = Some(unstake_id + 1);
            m.staked_balances.insert(bk.clone(), cur_st - *amount);
            let cur_pu = staged_pending_unstake_total(w, &m, sender, sym)?
                .checked_add(*amount)
                .ok_or(ProtocolError::Overflow)?;
            m.pending_unstake_totals.insert(bk.clone(), cur_pu);
            m.account_pending_unstakes.insert(bk, cur_cnt + 1);
            m.pending_unstakes_unlock_add.insert((unlock_block, unstake_id));
            m.unstakes.insert(
                unstake_id,
                UnstakeRecord {
                    unstake_id,
                    kind: UnstakeKind::Unstake,
                    account: sender.to_string(),
                    symbol: sym.to_string(),
                    amount: *amount,
                    created_block: block_num,
                    unlock_block,
                    status: UnstakeStatus::Pending,
                },
            );
            sync_staker_index(w, &mut m, sym, sender)?;
            m.events.push((
                "token.unstake_started".into(),
                sender.to_string(),
                serde_json::json!({
                    "unstake_id": unstake_id,
                    "symbol": sym,
                    "amount": amount.to_string(),
                    "unlock_block": unlock_block,
                }),
            ));
        }

        ProtocolOp::TokenCancelUnstake { unstake_id } => {
            let mut rec = read_unstake_w(w, *unstake_id)?
                .ok_or_else(|| EngineError::Rejected("unstake record not found".into()))?;
            if rec.account != sender {
                return Err(EngineError::Rejected("only owner can cancel unstake".into()));
            }
            if rec.status != UnstakeStatus::Pending {
                return Err(EngineError::Rejected("unstake is not pending".into()));
            }
            if rec.kind != UnstakeKind::Unstake {
                return Err(EngineError::Rejected(
                    "undelegate cooldown cannot be cancelled".into(),
                ));
            }
            rec.status = UnstakeStatus::Cancelled;
            let bk = balance_key(sender, &rec.symbol);
            let cur_st = staged_staked(w, &m, sender, &rec.symbol)?
                .checked_add(rec.amount)
                .ok_or(ProtocolError::Overflow)?;
            m.staked_balances.insert(bk.clone(), cur_st);
            let cur_pu = staged_pending_unstake_total(w, &m, sender, &rec.symbol)?;
            m.pending_unstake_totals
                .insert(bk.clone(), cur_pu.saturating_sub(rec.amount));
            let cur_cnt = staged_pending_unstake_count(w, &m, sender, &rec.symbol)?;
            m.account_pending_unstakes
                .insert(bk, cur_cnt.saturating_sub(1));
            m.pending_unstakes_unlock_del
                .insert((rec.unlock_block, *unstake_id));
            let sym_clone = rec.symbol.clone();
            let amt_str = rec.amount.to_string();
            m.unstakes.insert(*unstake_id, rec);
            sync_staker_index(w, &mut m, &sym_clone, sender)?;
            m.events.push((
                "token.unstake_cancelled".into(),
                sender.to_string(),
                serde_json::json!({
                    "unstake_id": unstake_id,
                    "symbol": sym_clone,
                    "amount": amt_str,
                }),
            ));
        }

        ProtocolOp::TokenDelegate { symbol, to, amount } => {
            if *amount == 0 {
                return Err(EngineError::Rejected("amount must be > 0".into()));
            }
            let sym = symbol.as_str();
            let to_acct = to.as_str();
            if to_acct == sender || to_acct == NULL_ACCOUNT {
                return Err(EngineError::Rejected("invalid delegation recipient".into()));
            }
            let tok = read_token_w(w, sym)?
                .ok_or_else(|| EngineError::Rejected("token not found".into()))?;
            if tok.unstake_cooldown_blocks == 0 {
                return Err(EngineError::Rejected("staking is not enabled for this token".into()));
            }
            let cur_st = staged_staked(w, &m, sender, sym)?;
            if cur_st < *amount {
                return Err(EngineError::Rejected("insufficient staked balance to delegate".into()));
            }
            m.staked_balances
                .insert(balance_key(sender, sym), cur_st - *amount);
            let cur_edge = staged_delegation(w, &m, sender, to_acct, sym)?
                .checked_add(*amount)
                .ok_or(ProtocolError::Overflow)?;
            m.delegations
                .insert(delegation_key(sender, to_acct, sym), cur_edge);
            let cur_out = staged_delegated_out(w, &m, sender, sym)?
                .checked_add(*amount)
                .ok_or(ProtocolError::Overflow)?;
            m.delegated_out.insert(balance_key(sender, sym), cur_out);
            let cur_in = staged_delegated_in(w, &m, to_acct, sym)?
                .checked_add(*amount)
                .ok_or(ProtocolError::Overflow)?;
            m.delegated_in.insert(balance_key(to_acct, sym), cur_in);
            sync_staker_index(w, &mut m, sym, sender)?;
            sync_staker_index(w, &mut m, sym, to_acct)?;
            m.events.push((
                "token.delegated".into(),
                sender.to_string(),
                serde_json::json!({
                    "symbol": sym,
                    "to": to_acct,
                    "amount": amount.to_string(),
                }),
            ));
        }

        ProtocolOp::TokenUndelegate {
            symbol,
            from,
            amount,
        } => {
            if *amount == 0 {
                return Err(EngineError::Rejected("amount must be > 0".into()));
            }
            let sym = symbol.as_str();
            let from_acct = from.as_str();
            let tok = read_token_w(w, sym)?
                .ok_or_else(|| EngineError::Rejected("token not found".into()))?;
            if tok.unstake_cooldown_blocks == 0 {
                return Err(EngineError::Rejected("staking is not enabled for this token".into()));
            }
            let cur_edge = staged_delegation(w, &m, sender, from_acct, sym)?;
            if cur_edge < *amount {
                return Err(EngineError::Rejected("insufficient delegated amount".into()));
            }
            let cur_cnt = staged_pending_unstake_count(w, &m, sender, sym)?;
            if cur_cnt >= MAX_PENDING_UNSTAKES_PER_ACCOUNT_TOKEN {
                return Err(EngineError::Rejected(
                    "max 10 concurrent pending unstakes/undelegates per token reached".into(),
                ));
            }
            let bk_sender = balance_key(sender, sym);
            let unstake_id = read_meta_u64_w(w, "next_unstake_id")?;
            let unlock_block = block_num.saturating_add(tok.unstake_cooldown_blocks);
            m.next_unstake_id = Some(unstake_id + 1);
            m.delegations
                .insert(delegation_key(sender, from_acct, sym), cur_edge - *amount);
            let cur_out = staged_delegated_out(w, &m, sender, sym)?;
            m.delegated_out
                .insert(bk_sender.clone(), cur_out.saturating_sub(*amount));
            let cur_in = staged_delegated_in(w, &m, from_acct, sym)?;
            m.delegated_in
                .insert(balance_key(from_acct, sym), cur_in.saturating_sub(*amount));
            let cur_pu = staged_pending_unstake_total(w, &m, sender, sym)?
                .checked_add(*amount)
                .ok_or(ProtocolError::Overflow)?;
            m.pending_unstake_totals.insert(bk_sender.clone(), cur_pu);
            m.account_pending_unstakes.insert(bk_sender, cur_cnt + 1);
            m.pending_unstakes_unlock_add.insert((unlock_block, unstake_id));
            m.unstakes.insert(
                unstake_id,
                UnstakeRecord {
                    unstake_id,
                    kind: UnstakeKind::Undelegate,
                    account: sender.to_string(),
                    symbol: sym.to_string(),
                    amount: *amount,
                    created_block: block_num,
                    unlock_block,
                    status: UnstakeStatus::Pending,
                },
            );
            sync_staker_index(w, &mut m, sym, sender)?;
            sync_staker_index(w, &mut m, sym, from_acct)?;
            m.events.push((
                "token.undelegate_started".into(),
                sender.to_string(),
                serde_json::json!({
                    "unstake_id": unstake_id,
                    "symbol": sym,
                    "from": from_acct,
                    "amount": amount.to_string(),
                    "unlock_block": unlock_block,
                }),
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
            let (pool_id, canon_a, canon_b, swapped) =
                PoolId::canonical(token_a, token_b, *total_fee_bps)?;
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
            let bal_a = staged_balance(w, &m, sender, canon_a.as_str())?;
            let bal_b = staged_balance(w, &m, sender, canon_b.as_str())?;
            if bal_a < amt_a || bal_b < amt_b {
                return Err(EngineError::Rejected("insufficient balance".into()));
            }
            let (creator_lp, locked_lp) = compute_initial_lp(amt_a, amt_b)?;
            let total_lp = creator_lp + locked_lp;

            m.balances
                .insert(balance_key(sender, canon_a.as_str()), bal_a - amt_a);
            m.balances
                .insert(balance_key(sender, canon_b.as_str()), bal_b - amt_b);
            m.set_lp(pool_id.as_str(), NULL_ACCOUNT, locked_lp);
            m.set_lp(pool_id.as_str(), sender, creator_lp);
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
            let bal_a = staged_balance(w, &m, sender, &pool.token_a)?;
            let bal_b = staged_balance(w, &m, sender, &pool.token_b)?;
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
            m.set_lp(pool_id.as_str(), sender, cur_lp + res.lp_minted);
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
            let bal_a = staged_balance(w, &m, sender, &pool.token_a)?
                .checked_add(out_a)
                .ok_or(ProtocolError::Overflow)?;
            m.balances.insert(balance_key(sender, &pool.token_a), bal_a);
            let bal_b = staged_balance(w, &m, sender, &pool.token_b)?
                .checked_add(out_b)
                .ok_or(ProtocolError::Overflow)?;
            m.balances.insert(balance_key(sender, &pool.token_b), bal_b);

            pool.reserve_a -= out_a;
            pool.reserve_b -= out_b;
            pool.total_lp_shares -= *lp_shares;

            m.set_lp(pool_id.as_str(), sender, cur_lp - *lp_shares);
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
            let mut seen = BTreeSet::new();
            for pid in route {
                if !seen.insert(pid.as_str()) {
                    return Err(EngineError::Rejected("duplicate pool in route".into()));
                }
            }

            let start_bal = staged_balance(w, &m, sender, token_in.as_str())?;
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
                    .ok_or_else(|| EngineError::Rejected("pool not found".into()))?;
                let a_to_b = if pool.token_a == cur_token {
                    true
                } else if pool.token_b == cur_token {
                    false
                } else {
                    return Err(EngineError::Rejected("token not in pool".into()));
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
                return Err(EngineError::Rejected("slippage exceeded".into()));
            }
            if cur_token == token_in.as_str() {
                return Err(EngineError::Rejected("round-trip swap to same token".into()));
            }

            m.balances
                .insert(balance_key(sender, token_in.as_str()), start_bal - *amount_in);
            let out_bal = staged_balance(w, &m, sender, &cur_token)?
                .checked_add(cur_amt)
                .ok_or(ProtocolError::Overflow)?;
            m.balances.insert(balance_key(sender, &cur_token), out_bal);

            if let (Some(ref_acct), fee) = (valid_referrer, ref_fee_paid) {
                if fee > 0 {
                    let ref_bal = staged_balance(w, &m, ref_acct.as_str(), token_in.as_str())?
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
            if *expiry_block < block_num.saturating_add(MIN_ORDER_TTL_BLOCKS)
                || expiry_block.saturating_sub(block_num) > MAX_ORDER_TTL_BLOCKS
            {
                return Err(EngineError::Rejected(
                    "expiry_block out of valid TTL range (60..=864000 blocks)".into(),
                ));
            }
            let min_fill = min_fill_l1.unwrap_or(DEFAULT_MIN_FILL_L1);
            if min_fill < DEFAULT_MIN_FILL_L1 || min_fill > *want_amount {
                return Err(EngineError::Rejected(
                    "min_fill_l1 must be >= 1.000 and <= want_amount".into(),
                ));
            }
            // Guarantee the order is actually fillable at min_fill_l1 (non-zero token output).
            if compute_order_token_amount(min_fill, *sell_amount, *want_amount).is_err() {
                return Err(EngineError::Rejected(
                    "order ratio yields zero tokens at min_fill_l1".into(),
                ));
            }
            let open_cnt = staged_open_order_count(w, &m, sender)?;
            if open_cnt >= MAX_OPEN_ORDERS_PER_ACCOUNT {
                return Err(EngineError::Rejected(
                    "account open order limit reached (max 50)".into(),
                ));
            }
            if read_token_w(w, token.as_str())?.is_none() {
                return Err(EngineError::Rejected("token not found".into()));
            }
            let bal = staged_balance(w, &m, sender, token.as_str())?;
            if bal < *sell_amount {
                return Err(EngineError::Rejected("insufficient balance".into()));
            }
            let order_id = read_meta_u64_w(w, "next_order_id")?;
            m.next_order_id = Some(order_id + 1);
            m.balances
                .insert(balance_key(sender, token.as_str()), bal - *sell_amount);
            m.account_open_orders
                .insert(sender.to_string(), open_cnt + 1);
            m.open_orders_expiry_add.insert((*expiry_block, order_id));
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
            m.open_orders_expiry_del
                .insert((order.expiry_block, *order_id));
            let open_cnt = staged_open_order_count(w, &m, sender)?;
            m.account_open_orders
                .insert(sender.to_string(), open_cnt.saturating_sub(1));
            if refund > 0 {
                let bal = staged_balance(w, &m, sender, &order.token)?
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
            // HARDENED (M-5): Only active Hive L1 witnesses can populate INDEXERS.
            let witness_ok = {
                let wt = w.open_table(WITNESS_LAST_BLOCK)?;
                let res = wt
                    .get(sender)?
                    .map(|b| block_num.saturating_sub(b.value()) <= WITNESS_LOOKBACK_BLOCKS)
                    .unwrap_or(false);
                res
            };
            if !witness_ok {
                return Err(EngineError::Rejected(
                    "node.heartbeat restricted to active Hive L1 witnesses".into(),
                ));
            }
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
            m.indexers_set.insert(sender.to_string(), rec);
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
    let mut matched_kind: Option<String> = None;

    let from_vak = vault_account_key(&tr.from, tr.asset.as_str());
    let to_vak = vault_account_key(&tr.to, tr.asset.as_str());
    let from_vault_sym = read_vault_symbol_by_account_w(w, &from_vak)?;
    let to_vault_sym = read_vault_symbol_by_account_w(w, &to_vak)?;
    let memo_action = parse_l1_memo(&tr.memo);

    // 1. Track L1 outflow from any registered vault (HARDENED H-4: independent of to_vak + verifies tr.to == wrec.account).
    if let Some(vault_sym) = &from_vault_sym {
        let mut vault = read_vault_w(w, vault_sym)?
            .ok_or_else(|| EngineError::Storage("missing vault".into()))?;
        vault.tracked_l1_balance = vault.tracked_l1_balance.saturating_sub(tr.amount_raw);

        let mut fulfilled = false;
        if let Some(L1MemoAction::VaultWithdrawFulfilled { burn_id }) = memo_action {
            if let Some(mut wrec) = read_withdrawal_w(w, burn_id)? {
                if wrec.status == WithdrawalStatus::Pending
                    && wrec.symbol == *vault_sym
                    && wrec.account == tr.to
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
                    fulfilled = true;
                }
            }
        }
        if !fulfilled {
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
        m.vaults.insert(vault_sym.clone(), vault);
        matched_kind = Some("vault.outflow".into());
    }

    // 2. Track L1 inflow to any registered vault (independent of from_vak so vault-to-vault stays accurate!).
    if let Some(vault_sym) = &to_vault_sym {
        let mut vault = match m.vaults.get(vault_sym).cloned() {
            Some(v) => v,
            None => read_vault_w(w, vault_sym)?
                .ok_or_else(|| EngineError::Storage("missing vault".into()))?,
        };
        vault.tracked_l1_balance = vault
            .tracked_l1_balance
            .checked_add(tr.amount_raw)
            .ok_or(ProtocolError::Overflow)?;

        match &memo_action {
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
                matched_kind = Some("vault.refill".into());
            }
            Some(L1MemoAction::VaultPegIn { recipient }) => {
                let mut tok = read_token_w(w, vault_sym)?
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
                    let cur_bal = staged_balance(w, &m, target, vault_sym)?
                        .checked_add(tr.amount_raw)
                        .ok_or(ProtocolError::Overflow)?;
                    tok.supply = new_supply;
                    m.tokens.insert(vault_sym.clone(), tok);
                    m.balances.insert(balance_key(target, vault_sym), cur_bal);
                    m.events.push((
                        "vault.pegged_in".into(),
                        tr.from.clone(),
                        serde_json::json!({
                            "symbol": vault_sym,
                            "recipient": target,
                            "amount": tr.amount_raw.to_string(),
                        }),
                    ));
                } else {
                    m.events.push((
                        "vault.peg_in_rejected".into(),
                        tr.from.clone(),
                        serde_json::json!({
                            "symbol": vault_sym,
                            "amount": tr.amount_raw.to_string(),
                            "reason": "max_supply_exceeded",
                        }),
                    ));
                }
                m.vaults.insert(vault_sym.clone(), vault);
                matched_kind = Some("vault.peg_in".into());
            }
            // Non-vault protocol memos targeting a vault account still count toward L1 reserves,
            // AND continue into step 3 below so reserve/claim/fill can NEVER be shadowed!
            Some(L1MemoAction::ReserveBurn { .. })
            | Some(L1MemoAction::ReserveSymbol { .. })
            | Some(L1MemoAction::ClaimOrder { .. })
            | Some(L1MemoAction::FillClaim { .. }) => {
                m.vaults.insert(vault_sym.clone(), vault);
            }
            _ => {
                m.vaults.insert(vault_sym.clone(), vault);
                m.events.push((
                    "vault.unmatched_deposit".into(),
                    tr.from.clone(),
                    serde_json::json!({
                        "symbol": vault_sym,
                        "amount": tr.amount_raw.to_string(),
                    }),
                ));
                matched_kind = Some("vault.unmatched_deposit".into());
            }
        }
    }

    // 3. Process explicit protocol L1 memo triggers (reserve-burn, reserve, claim, fill).
    match memo_action {
        Some(L1MemoAction::ReserveBurn { symbol }) => {
            if tr.asset != L1Asset::Hive
                || tr.to != NULL_ACCOUNT
                || tr.amount_raw < SYMBOL_RESERVE_BURN_HIVE_RAW
            {
                return Err(EngineError::Rejected(
                    "reserve-burn requires >= 25.000 HIVE to @null".into(),
                ));
            }
            let sym = symbol.as_str();
            if read_token_w(w, sym)?.is_some() {
                return Err(EngineError::Rejected("symbol already exists".into()));
            }
            let key = reserve_burn_key(&tr.from, sym);
            let exp = block_num + RESERVATION_TTL_BLOCKS;
            m.reserve_burns_set.insert(key, exp);
            m.events.push((
                "token.reserve_burned".into(),
                tr.from.clone(),
                serde_json::json!({
                    "symbol": sym,
                    "burned_hive_raw": tr.amount_raw.to_string(),
                    "expires_block": exp,
                }),
            ));
            return Ok(Some(("l1.reserve_burn".into(), m)));
        }

        Some(L1MemoAction::ReserveSymbol { symbol }) => {
            let mut reward_state = read_reward_state_w(w)?;
            if tr.asset != L1Asset::Hive {
                return Err(EngineError::Rejected("symbol reservation must be paid in HIVE".into()));
            }
            if tr.amount_raw < SYMBOL_RESERVE_REWARD_HIVE_RAW {
                return Err(EngineError::Rejected(
                    "symbol reservation reward requires >= 25.000 HIVE".into(),
                ));
            }
            // Accept current epoch recipient OR previous epoch recipient during grace window!
            let in_grace = block_num <= reward_state.prev_recipient_grace_until
                && reward_state.prev_recipient.as_deref() == Some(tr.to.as_str());
            if tr.to != reward_state.recipient && !in_grace {
                return Err(EngineError::Rejected(
                    "symbol reservation must be paid to current epoch recipient".into(),
                ));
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
            // Verify mandatory 25.000 HIVE anti-squatting burn was recorded for (from, symbol)!
            let burn_key = reserve_burn_key(&tr.from, sym);
            let burn_exp = read_reserve_burn_w(w, &burn_key)?.ok_or_else(|| {
                EngineError::Rejected(
                    "missing 25.000 HIVE reserve-burn to @null for this symbol".into(),
                )
            })?;
            if burn_exp < block_num {
                return Err(EngineError::Rejected("reserve-burn expired".into()));
            }
            m.reserve_burns_del.insert(burn_key);

            if tr.to != NULL_ACCOUNT {
                reward_state.total_hive_distributed = reward_state
                    .total_hive_distributed
                    .saturating_add(tr.amount_raw);
            }
            m.reward_state = Some(reward_state);
            m.reservations_set.insert(
                sym.to_string(),
                ReservationRecord {
                    symbol: sym.to_string(),
                    reserver: tr.from.clone(),
                    paid_to: tr.to.clone(),
                    paid_hive_raw: SYMBOL_RESERVE_BURN_HIVE_RAW + tr.amount_raw,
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
            return Ok(Some(("l1.reserve".into(), m)));
        }

        Some(L1MemoAction::ClaimOrder {
            order_id,
            l1_amount,
            fee_to,
        }) => {
            let required_burn = compute_required_claim_burn(l1_amount)?;
            if tr.to != NULL_ACCOUNT || tr.amount_raw < required_burn {
                return Err(EngineError::Rejected(
                    "claim burn below required anti-griefing minimum".into(),
                ));
            }
            let mut order = read_order_w(w, order_id)?
                .ok_or_else(|| EngineError::Rejected("order not found".into()))?;
            if order.status != OrderStatus::Open
                || order.expiry_block.saturating_sub(block_num) < MIN_CLAIM_REMAINING_ORDER_BLOCKS
            {
                return Err(EngineError::Rejected(
                    "order not open or too close to expiry".into(),
                ));
            }
            if tr.from == order.seller {
                return Err(EngineError::Rejected("cannot claim own order".into()));
            }
            if l1_amount == 0 || l1_amount > order.want_total {
                return Err(EngineError::Rejected("claim l1_amount out of bounds".into()));
            }
            let token_amount =
                compute_order_token_amount(l1_amount, order.sell_total, order.want_total)?;
            if token_amount > order.sell_available {
                return Err(EngineError::Rejected("insufficient available tokens on order".into()));
            }

            // Allow exact final sweep of remaining tokens even if below min_fill_l1;
            // otherwise require l1_amount >= min_fill_l1 AND prevent stranding dust below min_fill_l1.
            let remaining_after = order.sell_available - token_amount;
            if remaining_after > 0 {
                if l1_amount < order.min_fill_l1 {
                    return Err(EngineError::Rejected("below order min_fill_l1".into()));
                }
                let min_fill_tokens =
                    compute_order_token_amount(order.min_fill_l1, order.sell_total, order.want_total)?;
                if remaining_after < min_fill_tokens {
                    return Err(EngineError::Rejected(
                        "partial claim would strand dust below min_fill_l1".into(),
                    ));
                }
            }

            let claim_id = read_meta_u64_w(w, "next_claim_id")?;
            m.next_claim_id = Some(claim_id + 1);
            order.sell_available = remaining_after;
            order.sell_claimed += token_amount;

            let valid_fee_to = fee_to
                .filter(|f| {
                    f.as_str() != tr.from
                        && f.as_str() != order.seller
                        && f.as_str() != NULL_ACCOUNT
                })
                .map(|f| f.as_str().to_string());

            let expires_block = (block_num + CLAIM_WINDOW_BLOCKS).min(order.expiry_block);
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
                expires_block,
                status: ClaimStatus::Active,
            };
            m.orders.insert(order_id, order);
            m.claims.insert(claim_id, claim.clone());
            m.active_claims_expiry_add.insert((expires_block, claim_id));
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
            return Ok(Some(("l1.claim".into(), m)));
        }

        Some(L1MemoAction::FillClaim { claim_id }) => {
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
            m.active_claims_expiry_del
                .insert((claim.expires_block, claim_id));
            order.sell_claimed = order.sell_claimed.saturating_sub(claim.token_amount);
            if order.sell_available == 0
                && order.sell_claimed == 0
                && order.status == OrderStatus::Open
            {
                order.status = OrderStatus::Filled;
                m.open_orders_expiry_del
                    .insert((order.expiry_block, order.order_id));
                let open_cnt = staged_open_order_count(w, &m, &order.seller)?;
                m.account_open_orders
                    .insert(order.seller.clone(), open_cnt.saturating_sub(1));
            }

            let ref_fee = if claim.fee_to.is_some() {
                compute_bps_floor(claim.token_amount, ORDER_FILL_REFERRER_BPS)?
            } else {
                0
            };
            let buyer_receive = claim.token_amount - ref_fee;

            let buyer_bal = staged_balance(w, &m, &claim.buyer, &claim.token)?
                .checked_add(buyer_receive)
                .ok_or(ProtocolError::Overflow)?;
            m.balances
                .insert(balance_key(&claim.buyer, &claim.token), buyer_bal);
            if let (Some(ref_acct), fee) = (&claim.fee_to, ref_fee) {
                if fee > 0 {
                    let ref_bal = staged_balance(w, &m, ref_acct, &claim.token)?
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
            return Ok(Some(("l1.fill".into(), m)));
        }

        _ => {}
    }

    match matched_kind {
        Some(k) => Ok(Some((k, m))),
        None => Ok(None),
    }
}

// ---------------------------------------------------------------------------
// Mutation application & streaming Blake3 hashing
// ---------------------------------------------------------------------------

fn apply_mutations(
    w: &WriteTransaction,
    m: &OpMutations,
    block_num: u64,
    tx_id: &str,
    op_index: u32,
    hasher: &mut blake3::Hasher,
) -> Result<Vec<u64>, EngineError> {
    if m.is_empty() {
        return Ok(Vec::new());
    }

    if !m.balances.is_empty() {
        let mut t = w.open_table(BALANCES)?;
        for (k, v) in &m.balances {
            if *v == 0 {
                t.remove(k.as_str())?;
            } else {
                t.insert(k.as_str(), *v)?;
            }
        }
    }
    if !m.staked_balances.is_empty() {
        let mut t = w.open_table(STAKED_BALANCES)?;
        for (k, v) in &m.staked_balances {
            if *v == 0 {
                t.remove(k.as_str())?;
            } else {
                t.insert(k.as_str(), *v)?;
            }
        }
    }
    if !m.delegations.is_empty() {
        let mut t = w.open_table(DELEGATIONS)?;
        for (k, v) in &m.delegations {
            if *v == 0 {
                t.remove(k.as_str())?;
            } else {
                t.insert(k.as_str(), *v)?;
            }
        }
    }
    if !m.delegated_out.is_empty() {
        let mut t = w.open_table(DELEGATED_OUT)?;
        for (k, v) in &m.delegated_out {
            if *v == 0 {
                t.remove(k.as_str())?;
            } else {
                t.insert(k.as_str(), *v)?;
            }
        }
    }
    if !m.delegated_in.is_empty() {
        let mut t = w.open_table(DELEGATED_IN)?;
        for (k, v) in &m.delegated_in {
            if *v == 0 {
                t.remove(k.as_str())?;
            } else {
                t.insert(k.as_str(), *v)?;
            }
        }
    }
    if !m.pending_unstake_totals.is_empty() {
        let mut t = w.open_table(PENDING_UNSTAKE_TOTALS)?;
        for (k, v) in &m.pending_unstake_totals {
            if *v == 0 {
                t.remove(k.as_str())?;
            } else {
                t.insert(k.as_str(), *v)?;
            }
        }
    }
    if !m.unstakes.is_empty() {
        let mut t = w.open_table(UNSTAKES)?;
        for (k, v) in &m.unstakes {
            let b = serde_json::to_vec(v).map_err(|e| EngineError::Storage(e.to_string()))?;
            t.insert(*k, b.as_slice())?;
        }
    }
    if !m.pending_unstakes_unlock_add.is_empty() || !m.pending_unstakes_unlock_del.is_empty() {
        let mut t = w.open_table(PENDING_UNSTAKES_BY_UNLOCK)?;
        for k in &m.pending_unstakes_unlock_del {
            t.remove(*k)?;
        }
        for k in &m.pending_unstakes_unlock_add {
            t.insert(*k, ())?;
        }
    }
    if !m.account_pending_unstakes.is_empty() {
        let mut t = w.open_table(ACCOUNT_PENDING_UNSTAKES)?;
        for (k, v) in &m.account_pending_unstakes {
            if *v == 0 {
                t.remove(k.as_str())?;
            } else {
                t.insert(k.as_str(), *v)?;
            }
        }
    }
    if !m.stakers_by_symbol_add.is_empty() || !m.stakers_by_symbol_del.is_empty() {
        let mut t = w.open_table(STAKERS_BY_SYMBOL)?;
        for (sym, acct) in &m.stakers_by_symbol_del {
            t.remove((sym.as_str(), acct.as_str()))?;
        }
        for (sym, acct) in &m.stakers_by_symbol_add {
            t.insert((sym.as_str(), acct.as_str()), ())?;
        }
    }
    if !m.lp_shares.is_empty() {
        let mut t = w.open_table(LP_SHARES)?;
        for (k, v) in &m.lp_shares {
            if *v == 0 {
                t.remove(k.as_str())?;
            } else {
                t.insert(k.as_str(), *v)?;
            }
        }
    }
    if !m.lp_shares_by_account.is_empty() {
        let mut t = w.open_table(LP_SHARES_BY_ACCOUNT)?;
        for (k, v) in &m.lp_shares_by_account {
            if *v == 0 {
                t.remove(k.as_str())?;
            } else {
                t.insert(k.as_str(), *v)?;
            }
        }
    }
    if !m.tokens.is_empty() {
        let mut t = w.open_table(TOKENS)?;
        for (k, v) in &m.tokens {
            let b = serde_json::to_vec(v).map_err(|e| EngineError::Storage(e.to_string()))?;
            t.insert(k.as_str(), b.as_slice())?;
        }
    }
    if !m.reserve_burns_set.is_empty() || !m.reserve_burns_del.is_empty() {
        let mut t = w.open_table(RESERVE_BURNS)?;
        for k in &m.reserve_burns_del {
            t.remove(k.as_str())?;
        }
        for (k, v) in &m.reserve_burns_set {
            t.insert(k.as_str(), *v)?;
        }
    }
    if !m.reservations_set.is_empty() || !m.reservations_del.is_empty() {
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
        let mut t = w.open_table(POOLS)?;
        for (k, v) in &m.pools {
            let b = serde_json::to_vec(v).map_err(|e| EngineError::Storage(e.to_string()))?;
            t.insert(k.as_str(), b.as_slice())?;
        }
    }
    if !m.orders.is_empty() {
        let mut t = w.open_table(ORDERS)?;
        for (k, v) in &m.orders {
            let b = serde_json::to_vec(v).map_err(|e| EngineError::Storage(e.to_string()))?;
            t.insert(*k, b.as_slice())?;
        }
    }
    if !m.open_orders_expiry_add.is_empty() || !m.open_orders_expiry_del.is_empty() {
        let mut t = w.open_table(OPEN_ORDERS_BY_EXPIRY)?;
        for k in &m.open_orders_expiry_del {
            t.remove(*k)?;
        }
        for k in &m.open_orders_expiry_add {
            t.insert(*k, ())?;
        }
    }
    if !m.account_open_orders.is_empty() {
        let mut t = w.open_table(ACCOUNT_OPEN_ORDERS)?;
        for (k, v) in &m.account_open_orders {
            if *v == 0 {
                t.remove(k.as_str())?;
            } else {
                t.insert(k.as_str(), *v)?;
            }
        }
    }
    if !m.claims.is_empty() {
        let mut t = w.open_table(CLAIMS)?;
        for (k, v) in &m.claims {
            let b = serde_json::to_vec(v).map_err(|e| EngineError::Storage(e.to_string()))?;
            t.insert(*k, b.as_slice())?;
        }
    }
    if !m.active_claims_expiry_add.is_empty() || !m.active_claims_expiry_del.is_empty() {
        let mut t = w.open_table(ACTIVE_CLAIMS_BY_EXPIRY)?;
        for k in &m.active_claims_expiry_del {
            t.remove(*k)?;
        }
        for k in &m.active_claims_expiry_add {
            t.insert(*k, ())?;
        }
    }
    if !m.vaults.is_empty() {
        let mut t = w.open_table(VAULTS)?;
        for (k, v) in &m.vaults {
            let b = serde_json::to_vec(v).map_err(|e| EngineError::Storage(e.to_string()))?;
            t.insert(k.as_str(), b.as_slice())?;
        }
    }
    if !m.vault_account_links.is_empty() {
        let mut t = w.open_table(VAULT_BY_ACCOUNT)?;
        for (k, v) in &m.vault_account_links {
            t.insert(k.as_str(), v.as_str())?;
        }
    }
    if !m.withdrawals.is_empty() {
        let mut t = w.open_table(WITHDRAWALS)?;
        for (k, v) in &m.withdrawals {
            let b = serde_json::to_vec(v).map_err(|e| EngineError::Storage(e.to_string()))?;
            t.insert(*k, b.as_slice())?;
        }
    }
    if !m.indexers_set.is_empty() || !m.indexers_del.is_empty() {
        let mut t = w.open_table(INDEXERS)?;
        for k in &m.indexers_del {
            t.remove(k.as_str())?;
        }
        for (k, v) in &m.indexers_set {
            let b = serde_json::to_vec(v).map_err(|e| EngineError::Storage(e.to_string()))?;
            t.insert(k.as_str(), b.as_slice())?;
        }
    }
    if m.reward_state.is_some()
        || m.next_order_id.is_some()
        || m.next_claim_id.is_some()
        || m.next_burn_id.is_some()
        || m.next_unstake_id.is_some()
    {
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
        if let Some(v) = m.next_unstake_id {
            meta.insert("next_unstake_id", v.to_be_bytes().as_slice())?;
        }
    }

    let mut event_ids = Vec::new();
    if !m.events.is_empty() {
        let mut next_ev = read_meta_u64_w(w, "next_event_id")?;
        let mut ev_tbl = w.open_table(EVENTS)?;
        let mut ev_idx = w.open_table(EVENTS_BY_BLOCK)?;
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
            ev_idx.insert((block_num, next_ev), ())?;
            event_ids.push(next_ev);
            next_ev += 1;
        }
        let mut meta = w.open_table(META)?;
        meta.insert("next_event_id", next_ev.to_be_bytes().as_slice())?;
    }

    // Stream canonical mutation JSON directly into Blake3 (zero large Vec allocation!).
    serde_json::to_writer(Blake3Writer(hasher), m)
        .map_err(|e| EngineError::Storage(e.to_string()))?;

    Ok(event_ids)
}

fn hash_framed(h: &mut blake3::Hasher, data: &[u8]) {
    h.update(&(data.len() as u64).to_be_bytes());
    h.update(data);
}

fn compute_checkpoint_root(w: &WriteTransaction) -> Result<blake3::Hash, EngineError> {
    let mut h = blake3::Hasher::new();
    h.update(b"hivedex-checkpoint-v1");

    macro_rules! hash_str_bytes_table {
        ($tag:expr, $tbl:expr) => {{
            hash_framed(&mut h, $tag);
            let t = w.open_table($tbl)?;
            for entry in t.iter()? {
                let (k, v) = entry?;
                hash_framed(&mut h, k.value().as_bytes());
                hash_framed(&mut h, v.value());
            }
        }};
    }
    macro_rules! hash_str_u128_table {
        ($tag:expr, $tbl:expr) => {{
            hash_framed(&mut h, $tag);
            let t = w.open_table($tbl)?;
            for entry in t.iter()? {
                let (k, v) = entry?;
                hash_framed(&mut h, k.value().as_bytes());
                h.update(&v.value().to_be_bytes());
            }
        }};
    }
    macro_rules! hash_str_u64_table {
        ($tag:expr, $tbl:expr) => {{
            hash_framed(&mut h, $tag);
            let t = w.open_table($tbl)?;
            for entry in t.iter()? {
                let (k, v) = entry?;
                hash_framed(&mut h, k.value().as_bytes());
                h.update(&v.value().to_be_bytes());
            }
        }};
    }
    macro_rules! hash_u64_bytes_table {
        ($tag:expr, $tbl:expr) => {{
            hash_framed(&mut h, $tag);
            let t = w.open_table($tbl)?;
            for entry in t.iter()? {
                let (k, v) = entry?;
                h.update(&k.value().to_be_bytes());
                hash_framed(&mut h, v.value());
            }
        }};
    }

    hash_str_bytes_table!(b"TOKENS", TOKENS);
    hash_str_u64_table!(b"RESERVE_BURNS", RESERVE_BURNS);
    hash_str_bytes_table!(b"RESERVATIONS", RESERVATIONS);
    hash_str_u128_table!(b"BALANCES", BALANCES);
    hash_str_u128_table!(b"STAKED_BALANCES", STAKED_BALANCES);
    hash_str_u128_table!(b"DELEGATIONS", DELEGATIONS);
    hash_str_u128_table!(b"DELEGATED_OUT", DELEGATED_OUT);
    hash_str_u128_table!(b"DELEGATED_IN", DELEGATED_IN);
    hash_str_u128_table!(b"PENDING_UNSTAKE_TOTALS", PENDING_UNSTAKE_TOTALS);
    hash_u64_bytes_table!(b"UNSTAKES", UNSTAKES);
    hash_str_u64_table!(b"ACCOUNT_PENDING_UNSTAKES", ACCOUNT_PENDING_UNSTAKES);
    hash_str_bytes_table!(b"POOLS", POOLS);
    hash_str_u128_table!(b"LP_SHARES", LP_SHARES);
    hash_u64_bytes_table!(b"ORDERS", ORDERS);
    hash_u64_bytes_table!(b"CLAIMS", CLAIMS);
    hash_str_bytes_table!(b"VAULTS", VAULTS);
    hash_u64_bytes_table!(b"WITHDRAWALS", WITHDRAWALS);
    hash_str_u64_table!(b"WITNESS_LAST_BLOCK", WITNESS_LAST_BLOCK);
    hash_str_bytes_table!(b"INDEXERS", INDEXERS);

    // Include consensus META keys (reward_state + counters) in checkpoint commitment (L-3).
    {
        hash_framed(&mut h, b"META_CONSENSUS");
        let meta = w.open_table(META)?;
        for key in [
            "reward_state",
            "next_order_id",
            "next_claim_id",
            "next_burn_id",
            "next_unstake_id",
        ] {
            if let Some(v) = meta.get(key)? {
                hash_framed(&mut h, key.as_bytes());
                hash_framed(&mut h, v.value());
            }
        }
    }

    Ok(h.finalize())
}

// ---------------------------------------------------------------------------
// Internal redb & staged read helpers
// ---------------------------------------------------------------------------

fn staged_balance(
    w: &WriteTransaction,
    m: &OpMutations,
    account: &str,
    symbol: &str,
) -> Result<u128, EngineError> {
    let k = balance_key(account, symbol);
    if let Some(&v) = m.balances.get(&k) {
        return Ok(v);
    }
    read_balance_w(w, account, symbol)
}

fn staged_staked(
    w: &WriteTransaction,
    m: &OpMutations,
    account: &str,
    symbol: &str,
) -> Result<u128, EngineError> {
    let k = balance_key(account, symbol);
    if let Some(&v) = m.staked_balances.get(&k) {
        return Ok(v);
    }
    let t = w.open_table(STAKED_BALANCES)?;
    let res = t.get(k.as_str())?.map(|v| v.value()).unwrap_or(0);
    Ok(res)
}

fn staged_delegation(
    w: &WriteTransaction,
    m: &OpMutations,
    from: &str,
    to: &str,
    symbol: &str,
) -> Result<u128, EngineError> {
    let k = delegation_key(from, to, symbol);
    if let Some(&v) = m.delegations.get(&k) {
        return Ok(v);
    }
    let t = w.open_table(DELEGATIONS)?;
    let res = t.get(k.as_str())?.map(|v| v.value()).unwrap_or(0);
    Ok(res)
}

fn staged_delegated_out(
    w: &WriteTransaction,
    m: &OpMutations,
    account: &str,
    symbol: &str,
) -> Result<u128, EngineError> {
    let k = balance_key(account, symbol);
    if let Some(&v) = m.delegated_out.get(&k) {
        return Ok(v);
    }
    let t = w.open_table(DELEGATED_OUT)?;
    let res = t.get(k.as_str())?.map(|v| v.value()).unwrap_or(0);
    Ok(res)
}

fn staged_delegated_in(
    w: &WriteTransaction,
    m: &OpMutations,
    account: &str,
    symbol: &str,
) -> Result<u128, EngineError> {
    let k = balance_key(account, symbol);
    if let Some(&v) = m.delegated_in.get(&k) {
        return Ok(v);
    }
    let t = w.open_table(DELEGATED_IN)?;
    let res = t.get(k.as_str())?.map(|v| v.value()).unwrap_or(0);
    Ok(res)
}

fn staged_pending_unstake_total(
    w: &WriteTransaction,
    m: &OpMutations,
    account: &str,
    symbol: &str,
) -> Result<u128, EngineError> {
    let k = balance_key(account, symbol);
    if let Some(&v) = m.pending_unstake_totals.get(&k) {
        return Ok(v);
    }
    let t = w.open_table(PENDING_UNSTAKE_TOTALS)?;
    let res = t.get(k.as_str())?.map(|v| v.value()).unwrap_or(0);
    Ok(res)
}

fn staged_pending_unstake_count(
    w: &WriteTransaction,
    m: &OpMutations,
    account: &str,
    symbol: &str,
) -> Result<u64, EngineError> {
    let k = balance_key(account, symbol);
    if let Some(&v) = m.account_pending_unstakes.get(&k) {
        return Ok(v);
    }
    let t = w.open_table(ACCOUNT_PENDING_UNSTAKES)?;
    let res = t.get(k.as_str())?.map(|v| v.value()).unwrap_or(0);
    Ok(res)
}

fn sync_staker_index(
    w: &WriteTransaction,
    m: &mut OpMutations,
    symbol: &str,
    account: &str,
) -> Result<(), EngineError> {
    let st = staged_staked(w, m, account, symbol)?;
    let din = staged_delegated_in(w, m, account, symbol)?;
    let dout = staged_delegated_out(w, m, account, symbol)?;
    let pu = staged_pending_unstake_total(w, m, account, symbol)?;
    let key = (symbol.to_string(), account.to_string());
    if st > 0 || din > 0 || dout > 0 || pu > 0 {
        m.stakers_by_symbol_del.remove(&key);
        m.stakers_by_symbol_add.insert(key);
    } else {
        m.stakers_by_symbol_add.remove(&key);
        m.stakers_by_symbol_del.insert(key);
    }
    Ok(())
}

fn read_unstake_w(
    w: &WriteTransaction,
    unstake_id: u64,
) -> Result<Option<UnstakeRecord>, EngineError> {
    let t = w.open_table(UNSTAKES)?;
    let res = match t.get(unstake_id)? {
        Some(v) => Some(
            serde_json::from_slice(v.value()).map_err(|e| EngineError::Storage(e.to_string()))?,
        ),
        None => None,
    };
    Ok(res)
}

fn staged_open_order_count(
    w: &WriteTransaction,
    m: &OpMutations,
    account: &str,
) -> Result<u64, EngineError> {
    if let Some(&v) = m.account_open_orders.get(account) {
        return Ok(v);
    }
    let t = w.open_table(ACCOUNT_OPEN_ORDERS)?;
    let res = t.get(account)?.map(|v| v.value()).unwrap_or(0);
    Ok(res)
}

fn read_u64_meta(
    t: &impl ReadableTable<&'static str, &'static [u8]>,
    key: &str,
) -> Result<u64, EngineError> {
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

fn read_reserve_burn_w(w: &WriteTransaction, key: &str) -> Result<Option<u64>, EngineError> {
    let t = w.open_table(RESERVE_BURNS)?;
    let res = t.get(key)?.map(|v| v.value());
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
        ProtocolOp::TokenTransferIssuer { .. } => "token.transfer_issuer",
        ProtocolOp::TokenTransfer { .. } => "token.transfer",
        ProtocolOp::TokenBurn { .. } => "token.burn",
        ProtocolOp::TokenSetMeta { .. } => "token.set_meta",
        ProtocolOp::TokenStake { .. } => "token.stake",
        ProtocolOp::TokenUnstake { .. } => "token.unstake",
        ProtocolOp::TokenCancelUnstake { .. } => "token.cancel_unstake",
        ProtocolOp::TokenDelegate { .. } => "token.delegate",
        ProtocolOp::TokenUndelegate { .. } => "token.undelegate",
        ProtocolOp::PoolCreate { .. } => "pool.create",
        ProtocolOp::PoolAddLiquidity { .. } => "pool.add_liquidity",
        ProtocolOp::PoolRemoveLiquidity { .. } => "pool.remove_liquidity",
        ProtocolOp::PoolSwap { .. } => "pool.swap",
        ProtocolOp::OrderCreate { .. } => "order.create",
        ProtocolOp::OrderCancel { .. } => "order.cancel",
        ProtocolOp::NodeHeartbeat { .. } => "node.heartbeat",
    }
}
