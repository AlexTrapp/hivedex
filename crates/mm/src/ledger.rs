use std::path::Path;

use anyhow::{Context, Result};
use redb::{Database, ReadableTable, TableDefinition};
use serde::{Deserialize, Serialize};

const PAID_INTENTS: TableDefinition<u64, &str> = TableDefinition::new("paid_intents");
const PAID_BUYBACK_CLAIMS: TableDefinition<u64, &str> = TableDefinition::new("paid_buyback_claims");
const DAILY_SPENT_HIVE: TableDefinition<&str, u128> = TableDefinition::new("daily_spent_hive");
const TOKEN_DAILY_SPENT_HIVE: TableDefinition<&str, u128> =
    TableDefinition::new("token_daily_spent_hive");
const TOKEN_STATE: TableDefinition<&str, &str> = TableDefinition::new("token_state");
const LIMIT_BIDS: TableDefinition<u64, &str> = TableDefinition::new("limit_bids");
const META_U64: TableDefinition<&str, u64> = TableDefinition::new("meta_u64");
const USED_NONCES: TableDefinition<&str, u64> = TableDefinition::new("used_nonces");
const FUNDED_TRANSFERS: TableDefinition<&str, u128> = TableDefinition::new("funded_transfers");
const PROCESSED_ASK_FILLS: TableDefinition<u64, u128> = TableDefinition::new("processed_ask_fills");
const REFUNDED_FILLS: TableDefinition<u64, &str> = TableDefinition::new("refunded_fills");

const KEY_NEXT_BID_ID: &str = "next_bid_id";
const KEY_LAST_BUYBACK_UNIX: &str = "last_buyback_unix";
const KEY_LAST_DIST_BLOCK: &str = "last_dist_ok_block";

/// A resting Limit Buy order (either operator Keychain-signed or strategy-generated).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LimitBidRecord {
    pub bid_id: u64,
    pub token: String,
    pub token_precision: u8,
    pub total_tokens_raw: u128,
    pub remaining_tokens_raw: u128,
    pub total_hive_raw: u128,
    pub remaining_hive_raw: u128,
    pub created_at_unix: u64,
    pub expires_at_unix: u64,
}

/// Rolling flow event for velocity / circuit-breaker tracking (persisted per token).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlowSample {
    pub ts_unix: u64,
    /// `true` = user sold tokens to our bot (we spent HIVE); `false` = user bought from our ask ladder.
    pub is_sell_into_bot: bool,
    pub hive_raw: u128,
}

/// Isolated per-token state persisted in `redb`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenMarketState {
    /// Current fair mid price in HIVE per whole token.
    pub fair_price_hive: f64,
    /// Cumulative HIVE spent buying this token (net of ask-ladder replenishments).
    pub net_hive_spent_raw: u128,
    /// Cumulative extra HIVE deposited to this market via `mm:fund:<SYMBOL>` transfers.
    #[serde(default)]
    pub extra_hive_budget_raw: u128,
    /// Timestamp until which buys are paused if the 15-min velocity circuit breaker tripped.
    pub circuit_breaker_until_unix: u64,
    /// Rolling recent fills (pruned to last 1 hour).
    #[serde(default)]
    pub recent_flows: Vec<FlowSample>,
    /// Rolling 7-day `(ts_unix, total_delegated_vests)` snapshots to block 1-block flash HP delegation spikes.
    #[serde(default)]
    pub hp_vests_samples: Vec<(u64, u128)>,
}

/// Crash-safe embedded `redb` anti-double-pay ledger, Limit Buy book & isolated per-token MM state.
pub struct MmLedger {
    db: Database,
}

/// Parameters for atomically recording a settled sell intent fill in `redb`.
pub struct IntentFillCommit<'a> {
    pub intent_id: u64,
    pub tx_id: &'a str,
    pub token: &'a str,
    pub utc_date: &'a str,
    pub hive_spent_raw: u128,
    pub custom_bid_consumptions: &'a [(u64, u128, u128)],
    pub updated_token_state: Option<&'a TokenMarketState>,
}

/// Snapshot captured during `begin_intent_fill_pending` so a definitive pre-send/rejected L1
/// broadcast can atomically restore exact pre-broadcast state without losing or double-counting spend.
#[derive(Debug, Clone)]
pub struct IntentFillRollbackSnapshot {
    pub intent_id: u64,
    pub token: String,
    pub utc_date: String,
    pub hive_spent_raw: u128,
    pub prev_limit_bids: Vec<(u64, Option<String>)>,
    pub prev_token_state: Option<Option<String>>,
}

impl MmLedger {
    pub fn open(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("failed to create MM state dir {}", dir.display()))?;
        let db_path = dir.join("hivedex_mm.redb");
        let db = Database::create(&db_path)
            .with_context(|| format!("failed to open MM ledger {}", db_path.display()))?;
        let w = db.begin_write()?;
        {
            let _ = w.open_table(PAID_INTENTS)?;
            let _ = w.open_table(PAID_BUYBACK_CLAIMS)?;
            let _ = w.open_table(DAILY_SPENT_HIVE)?;
            let _ = w.open_table(TOKEN_DAILY_SPENT_HIVE)?;
            let _ = w.open_table(TOKEN_STATE)?;
            let _ = w.open_table(LIMIT_BIDS)?;
            let _ = w.open_table(META_U64)?;
            let _ = w.open_table(USED_NONCES)?;
            let _ = w.open_table(FUNDED_TRANSFERS)?;
            let _ = w.open_table(PROCESSED_ASK_FILLS)?;
            let _ = w.open_table(REFUNDED_FILLS)?;
        }
        w.commit()?;
        Ok(Self { db })
    }

    pub fn is_intent_paid(&self, intent_id: u64) -> Result<bool> {
        let r = self.db.begin_read()?;
        let t = r.open_table(PAID_INTENTS)?;
        Ok(t.get(intent_id)?.is_some())
    }

    pub fn is_fill_refunded(&self, event_id: u64) -> Result<bool> {
        let r = self.db.begin_read()?;
        let t = r.open_table(REFUNDED_FILLS)?;
        Ok(t.get(event_id)?.is_some())
    }

    /// Pre-commit an unmatched fill refund as pending BEFORE broadcasting L1 HIVE (prevents double-refund on crash).
    pub fn mark_fill_refund_pending(&self, event_id: u64, now_unix: u64) -> Result<()> {
        let w = self.db.begin_write()?;
        {
            let mut t = w.open_table(REFUNDED_FILLS)?;
            let val = format!("pending:{now_unix}");
            t.insert(event_id, val.as_str())?;
        }
        w.commit()?;
        Ok(())
    }

    pub fn mark_fill_refund_sent(&self, event_id: u64, tx_id: &str) -> Result<()> {
        let w = self.db.begin_write()?;
        {
            let mut t = w.open_table(REFUNDED_FILLS)?;
            t.insert(event_id, tx_id)?;
        }
        w.commit()?;
        Ok(())
    }

    /// Clear a pre-committed `pending:*` refund marker after a definitive pre-send/rejected error.
    /// Never removes a confirmed transaction ID.
    pub fn clear_fill_refund_pending(&self, event_id: u64) -> Result<()> {
        let w = self.db.begin_write()?;
        {
            let mut t = w.open_table(REFUNDED_FILLS)?;
            let is_pending = t
                .get(event_id)?
                .is_some_and(|v| v.value().starts_with("pending:"));
            if is_pending {
                t.remove(event_id)?;
            }
        }
        w.commit()?;
        Ok(())
    }

    /// Pre-commit an intent as pending BEFORE broadcasting native L1 HIVE (test helper; production
    /// callers use `begin_intent_fill_pending` so caps/budget/bids commit atomically).
    #[cfg(test)]
    pub fn mark_intent_pending(&self, intent_id: u64, now_unix: u64) -> Result<()> {
        let w = self.db.begin_write()?;
        {
            let mut t = w.open_table(PAID_INTENTS)?;
            let val = format!("pending:{now_unix}");
            t.insert(intent_id, val.as_str())?;
        }
        w.commit()?;
        Ok(())
    }

    /// Pre-commit a buyback claim as pending BEFORE broadcasting native L1 HIVE (test helper).
    #[cfg(test)]
    pub fn mark_buyback_claim_pending(&self, claim_id: u64, now_unix: u64) -> Result<()> {
        let w = self.db.begin_write()?;
        {
            let mut t = w.open_table(PAID_BUYBACK_CLAIMS)?;
            let val = format!("pending:{now_unix}");
            t.insert(claim_id, val.as_str())?;
        }
        w.commit()?;
        Ok(())
    }

    pub fn last_distribution_block(&self) -> Result<u64> {
        let r = self.db.begin_read()?;
        let t = r.open_table(META_U64)?;
        Ok(t.get(KEY_LAST_DIST_BLOCK)?.map(|v| v.value()).unwrap_or(0))
    }

    pub fn set_last_distribution_block(&self, block_num: u64) -> Result<()> {
        let w = self.db.begin_write()?;
        {
            let mut t = w.open_table(META_U64)?;
            t.insert(KEY_LAST_DIST_BLOCK, block_num)?;
        }
        w.commit()?;
        Ok(())
    }

    pub fn last_ask_reconcile_block(&self, token: &str) -> Result<u64> {
        let r = self.db.begin_read()?;
        let t = r.open_table(META_U64)?;
        let key = format!("last_ask_reconcile:{token}");
        Ok(t.get(key.as_str())?.map(|v| v.value()).unwrap_or(0))
    }

    pub fn set_last_ask_reconcile_block(&self, token: &str, block_num: u64) -> Result<()> {
        let w = self.db.begin_write()?;
        {
            let mut t = w.open_table(META_U64)?;
            let key = format!("last_ask_reconcile:{token}");
            t.insert(key.as_str(), block_num)?;
        }
        w.commit()?;
        Ok(())
    }

    pub fn daily_spent_hive(&self, utc_date: &str) -> Result<u128> {
        let r = self.db.begin_read()?;
        let t = r.open_table(DAILY_SPENT_HIVE)?;
        Ok(t.get(utc_date)?.map(|v| v.value()).unwrap_or(0))
    }

    /// HIVE committed to TWAP buyback claims (claim amount + lock fee) on `utc_date`.
    /// Kept under a `buyback:` key so it never mixes with the MM intent-fill daily total.
    pub fn buyback_daily_spent_hive(&self, utc_date: &str) -> Result<u128> {
        self.daily_spent_hive(&format!("buyback:{utc_date}"))
    }

    /// Atomically pre-commit the buyback cooldown timestamp AND daily HIVE commitment BEFORE
    /// broadcasting `hivedex:claim:...` so a crash or `BroadcastOutcomeUnknown` never loses spend.
    pub fn begin_buyback_claim_open_pending(
        &self,
        utc_date: &str,
        now_unix: u64,
        commit_hive_raw: u128,
    ) -> Result<()> {
        let key = format!("buyback:{utc_date}");
        let w = self.db.begin_write()?;
        {
            let mut meta = w.open_table(META_U64)?;
            meta.insert(KEY_LAST_BUYBACK_UNIX, now_unix)?;
            let mut daily = w.open_table(DAILY_SPENT_HIVE)?;
            let prev = daily.get(key.as_str())?.map(|v| v.value()).unwrap_or(0);
            daily.insert(key.as_str(), prev.saturating_add(commit_hive_raw))?;
        }
        w.commit()?;
        Ok(())
    }

    /// Roll back a pre-committed buyback daily spend ONLY after a definitive non-send rejection
    /// (keeps `last_buyback_unix` intact so failed claims are not retried every 3s).
    pub fn rollback_buyback_spend(&self, utc_date: &str, commit_hive_raw: u128) -> Result<()> {
        let key = format!("buyback:{utc_date}");
        let w = self.db.begin_write()?;
        {
            let mut daily = w.open_table(DAILY_SPENT_HIVE)?;
            let prev = daily.get(key.as_str())?.map(|v| v.value()).unwrap_or(0);
            daily.insert(key.as_str(), prev.saturating_sub(commit_hive_raw))?;
        }
        w.commit()?;
        Ok(())
    }

    pub fn token_daily_spent_hive(&self, token: &str, utc_date: &str) -> Result<u128> {
        let key = format!("{token}:{utc_date}");
        let r = self.db.begin_read()?;
        let t = r.open_table(TOKEN_DAILY_SPENT_HIVE)?;
        Ok(t.get(key.as_str())?.map(|v| v.value()).unwrap_or(0))
    }

    /// Load isolated per-token state, initializing with `initial_price_hive` on first sight.
    pub fn load_or_init_token_state(
        &self,
        token: &str,
        initial_price_hive: f64,
    ) -> Result<TokenMarketState> {
        let r = self.db.begin_read()?;
        let t = r.open_table(TOKEN_STATE)?;
        if let Some(v) = t.get(token)? {
            if let Ok(st) = serde_json::from_str::<TokenMarketState>(v.value()) {
                if st.fair_price_hive > 0.0 {
                    return Ok(st);
                }
            }
        }
        drop(t);
        drop(r);

        let fresh = TokenMarketState {
            fair_price_hive: initial_price_hive,
            net_hive_spent_raw: 0,
            extra_hive_budget_raw: 0,
            circuit_breaker_until_unix: 0,
            recent_flows: Vec::new(),
            hp_vests_samples: Vec::new(),
        };
        self.save_token_state(token, &fresh)?;
        Ok(fresh)
    }

    pub fn save_token_state(&self, token: &str, st: &TokenMarketState) -> Result<()> {
        let encoded = serde_json::to_string(st)?;
        let w = self.db.begin_write()?;
        {
            let mut t = w.open_table(TOKEN_STATE)?;
            t.insert(token, encoded.as_str())?;
        }
        w.commit()?;
        Ok(())
    }

    /// Atomically credit an incoming `mm:fund:<TOKEN>` HIVE deposit exactly once (idempotent on `dedupe_key`).
    /// Returns `Some(new_extra_hive_budget_raw)` when newly credited, or `None` if already processed.
    pub fn credit_market_funding(
        &self,
        dedupe_key: &str,
        token: &str,
        hive_raw: u128,
        fallback_initial_price: f64,
    ) -> Result<Option<u128>> {
        if hive_raw == 0 {
            return Ok(None);
        }
        let w = self.db.begin_write()?;
        let new_extra = {
            let mut funded = w.open_table(FUNDED_TRANSFERS)?;
            if funded.get(dedupe_key)?.is_some() {
                return Ok(None);
            }
            funded.insert(dedupe_key, hive_raw)?;

            let mut ts = w.open_table(TOKEN_STATE)?;
            let existing = ts
                .get(token)?
                .and_then(|v| serde_json::from_str::<TokenMarketState>(v.value()).ok())
                .filter(|s| s.fair_price_hive > 0.0);
            let mut st = existing.unwrap_or(TokenMarketState {
                fair_price_hive: fallback_initial_price.max(1e-9),
                net_hive_spent_raw: 0,
                extra_hive_budget_raw: 0,
                circuit_breaker_until_unix: 0,
                recent_flows: Vec::new(),
                hp_vests_samples: Vec::new(),
            });
            st.extra_hive_budget_raw = st.extra_hive_budget_raw.saturating_add(hive_raw);
            let encoded = serde_json::to_string(&st)?;
            ts.insert(token, encoded.as_str())?;
            st.extra_hive_budget_raw
        };
        w.commit()?;
        Ok(Some(new_extra))
    }

    /// Atomically replenish `net_hive_spent_raw` from an ask-ladder sale (`order.filled` event_id).
    /// Returns `true` if newly applied, `false` if already processed.
    pub fn credit_ask_fill_proceeds(
        &self,
        event_id: u64,
        token: &str,
        hive_raw: u128,
        fallback_initial_price: f64,
    ) -> Result<bool> {
        if hive_raw == 0 {
            return Ok(false);
        }
        let w = self.db.begin_write()?;
        {
            let mut fills = w.open_table(PROCESSED_ASK_FILLS)?;
            if fills.get(event_id)?.is_some() {
                return Ok(false);
            }
            fills.insert(event_id, hive_raw)?;

            let mut ts = w.open_table(TOKEN_STATE)?;
            let existing = ts
                .get(token)?
                .and_then(|v| serde_json::from_str::<TokenMarketState>(v.value()).ok())
                .filter(|s| s.fair_price_hive > 0.0);
            let mut st = existing.unwrap_or(TokenMarketState {
                fair_price_hive: fallback_initial_price.max(1e-9),
                net_hive_spent_raw: 0,
                extra_hive_budget_raw: 0,
                circuit_breaker_until_unix: 0,
                recent_flows: Vec::new(),
                hp_vests_samples: Vec::new(),
            });
            st.net_hive_spent_raw = st.net_hive_spent_raw.saturating_sub(hive_raw);
            let encoded = serde_json::to_string(&st)?;
            ts.insert(token, encoded.as_str())?;
        }
        w.commit()?;
        Ok(true)
    }

    /// Atomically pre-commit a pending intent fill (`pending:<now>`) TOGETHER with global & per-token
    /// daily spend, custom Limit Bid consumptions, and updated per-token budget/flow/circuit-breaker
    /// state BEFORE broadcasting native L1 HIVE. Returns a snapshot for exact rollback on definitive
    /// non-send rejection (never rolled back on `BroadcastOutcomeUnknown` or crash).
    pub fn begin_intent_fill_pending(
        &self,
        commit: &IntentFillCommit<'_>,
    ) -> Result<IntentFillRollbackSnapshot> {
        anyhow::ensure!(
            commit.tx_id.starts_with("pending:"),
            "begin_intent_fill_pending requires a pending:* marker"
        );
        let tok_day_key = format!("{}:{}", commit.token, commit.utc_date);
        let mut prev_limit_bids = Vec::with_capacity(commit.custom_bid_consumptions.len());
        let mut prev_token_state = None;

        let w = self.db.begin_write()?;
        {
            let mut paid = w.open_table(PAID_INTENTS)?;
            paid.insert(commit.intent_id, commit.tx_id)?;

            let mut daily = w.open_table(DAILY_SPENT_HIVE)?;
            let prev = daily.get(commit.utc_date)?.map(|v| v.value()).unwrap_or(0);
            daily.insert(commit.utc_date, prev.saturating_add(commit.hive_spent_raw))?;

            let mut tok_daily = w.open_table(TOKEN_DAILY_SPENT_HIVE)?;
            let prev_tok = tok_daily
                .get(tok_day_key.as_str())?
                .map(|v| v.value())
                .unwrap_or(0);
            tok_daily.insert(
                tok_day_key.as_str(),
                prev_tok.saturating_add(commit.hive_spent_raw),
            )?;

            if !commit.custom_bid_consumptions.is_empty() {
                let mut bids = w.open_table(LIMIT_BIDS)?;
                for &(bid_id, tok_taken, hive_taken) in commit.custom_bid_consumptions {
                    let existing_json = bids.get(bid_id)?.map(|v| v.value().to_string());
                    prev_limit_bids.push((bid_id, existing_json.clone()));
                    if let Some(raw_json) = existing_json {
                        if let Ok(mut rec) = serde_json::from_str::<LimitBidRecord>(&raw_json) {
                            rec.remaining_tokens_raw =
                                rec.remaining_tokens_raw.saturating_sub(tok_taken);
                            rec.remaining_hive_raw =
                                rec.remaining_hive_raw.saturating_sub(hive_taken);
                            if rec.remaining_tokens_raw == 0 || rec.remaining_hive_raw < 100 {
                                bids.remove(bid_id)?;
                            } else {
                                let updated = serde_json::to_string(&rec)?;
                                bids.insert(bid_id, updated.as_str())?;
                            }
                        }
                    }
                }
            }

            if let Some(st) = commit.updated_token_state {
                let mut ts = w.open_table(TOKEN_STATE)?;
                let existing_ts = ts.get(commit.token)?.map(|v| v.value().to_string());
                prev_token_state = Some(existing_ts);
                let encoded = serde_json::to_string(st)?;
                ts.insert(commit.token, encoded.as_str())?;
            }
        }
        w.commit()?;

        Ok(IntentFillRollbackSnapshot {
            intent_id: commit.intent_id,
            token: commit.token.to_string(),
            utc_date: commit.utc_date.to_string(),
            hive_spent_raw: commit.hive_spent_raw,
            prev_limit_bids,
            prev_token_state,
        })
    }

    /// Upgrade a pre-committed `pending:*` intent fill record to its confirmed L1 `tx_id` without
    /// double-counting spend/budget/bid mutations.
    pub fn finalize_intent_fill(&self, intent_id: u64, tx_id: &str) -> Result<()> {
        let w = self.db.begin_write()?;
        {
            let mut paid = w.open_table(PAID_INTENTS)?;
            paid.insert(intent_id, tx_id)?;
        }
        w.commit()?;
        Ok(())
    }

    /// Atomically roll back a pre-committed `pending:*` intent fill (marker, global/per-token daily
    /// spend, custom Limit Bids, and per-token state) ONLY on definitive pre-send/rejected errors.
    /// Refuses to roll back an already-finalized transaction ID.
    pub fn rollback_intent_fill_pending(
        &self,
        snap: &IntentFillRollbackSnapshot,
    ) -> Result<bool> {
        let tok_day_key = format!("{}:{}", snap.token, snap.utc_date);
        let w = self.db.begin_write()?;
        let rolled_back = {
            let mut paid = w.open_table(PAID_INTENTS)?;
            let is_pending = paid
                .get(snap.intent_id)?
                .is_some_and(|v| v.value().starts_with("pending:"));
            if !is_pending {
                false
            } else {
                paid.remove(snap.intent_id)?;

                let mut daily = w.open_table(DAILY_SPENT_HIVE)?;
                let prev = daily.get(snap.utc_date.as_str())?.map(|v| v.value()).unwrap_or(0);
                daily.insert(snap.utc_date.as_str(), prev.saturating_sub(snap.hive_spent_raw))?;

                let mut tok_daily = w.open_table(TOKEN_DAILY_SPENT_HIVE)?;
                let prev_tok = tok_daily
                    .get(tok_day_key.as_str())?
                    .map(|v| v.value())
                    .unwrap_or(0);
                tok_daily.insert(
                    tok_day_key.as_str(),
                    prev_tok.saturating_sub(snap.hive_spent_raw),
                )?;

                if !snap.prev_limit_bids.is_empty() {
                    let mut bids = w.open_table(LIMIT_BIDS)?;
                    for (bid_id, prev_opt) in snap.prev_limit_bids.iter().rev() {
                        match prev_opt {
                            Some(raw) => {
                                bids.insert(*bid_id, raw.as_str())?;
                            }
                            None => {
                                bids.remove(*bid_id)?;
                            }
                        }
                    }
                }

                if let Some(prev_ts_opt) = &snap.prev_token_state {
                    let mut ts = w.open_table(TOKEN_STATE)?;
                    match prev_ts_opt {
                        Some(raw) => {
                            ts.insert(snap.token.as_str(), raw.as_str())?;
                        }
                        None => {
                            ts.remove(snap.token.as_str())?;
                        }
                    }
                }
                true
            }
        };
        w.commit()?;
        Ok(rolled_back)
    }

    /// Atomically record an intent fill (global + per-token daily spend, custom bid consumptions, and updated token state).
    pub fn record_intent_fill_atomic(&self, commit: &IntentFillCommit<'_>) -> Result<()> {
        let tok_day_key = format!("{}:{}", commit.token, commit.utc_date);
        let w = self.db.begin_write()?;
        {
            let mut paid = w.open_table(PAID_INTENTS)?;
            paid.insert(commit.intent_id, commit.tx_id)?;

            let mut daily = w.open_table(DAILY_SPENT_HIVE)?;
            let prev = daily.get(commit.utc_date)?.map(|v| v.value()).unwrap_or(0);
            daily.insert(commit.utc_date, prev.saturating_add(commit.hive_spent_raw))?;

            let mut tok_daily = w.open_table(TOKEN_DAILY_SPENT_HIVE)?;
            let prev_tok = tok_daily
                .get(tok_day_key.as_str())?
                .map(|v| v.value())
                .unwrap_or(0);
            tok_daily.insert(
                tok_day_key.as_str(),
                prev_tok.saturating_add(commit.hive_spent_raw),
            )?;

            if !commit.custom_bid_consumptions.is_empty() {
                let mut bids = w.open_table(LIMIT_BIDS)?;
                for &(bid_id, tok_taken, hive_taken) in commit.custom_bid_consumptions {
                    let existing_json = bids.get(bid_id)?.map(|v| v.value().to_string());
                    if let Some(raw_json) = existing_json {
                        if let Ok(mut rec) = serde_json::from_str::<LimitBidRecord>(&raw_json) {
                            rec.remaining_tokens_raw =
                                rec.remaining_tokens_raw.saturating_sub(tok_taken);
                            rec.remaining_hive_raw =
                                rec.remaining_hive_raw.saturating_sub(hive_taken);
                            if rec.remaining_tokens_raw == 0 || rec.remaining_hive_raw < 100 {
                                bids.remove(bid_id)?;
                            } else {
                                let updated = serde_json::to_string(&rec)?;
                                bids.insert(bid_id, updated.as_str())?;
                            }
                        }
                    }
                }
            }

            if let Some(st) = commit.updated_token_state {
                let encoded = serde_json::to_string(st)?;
                let mut ts = w.open_table(TOKEN_STATE)?;
                ts.insert(commit.token, encoded.as_str())?;
            }
        }
        w.commit()?;
        Ok(())
    }

    /// Record an already-paid intent discovered in Hive L1 history (test helper; production callers
    /// use `record_intent_fill_atomic` so daily caps, budget/flow/CB, and custom bids are accounted).
    #[cfg(test)]
    pub fn mark_intent_paid_existing(&self, intent_id: u64, tx_id: &str) -> Result<()> {
        let w = self.db.begin_write()?;
        {
            let mut paid = w.open_table(PAID_INTENTS)?;
            paid.insert(intent_id, tx_id)?;
        }
        w.commit()?;
        Ok(())
    }

    /// Clear a pre-committed `pending:*` intent marker after a definitive pre-send/rejected error (test helper).
    #[cfg(test)]
    pub fn clear_intent_pending(&self, intent_id: u64) -> Result<()> {
        let w = self.db.begin_write()?;
        {
            let mut paid = w.open_table(PAID_INTENTS)?;
            let is_pending = paid
                .get(intent_id)?
                .is_some_and(|v| v.value().starts_with("pending:"));
            if is_pending {
                paid.remove(intent_id)?;
            }
        }
        w.commit()?;
        Ok(())
    }

    pub fn is_buyback_claim_paid(&self, claim_id: u64) -> Result<bool> {
        let r = self.db.begin_read()?;
        let t = r.open_table(PAID_BUYBACK_CLAIMS)?;
        Ok(t.get(claim_id)?.is_some())
    }

    /// Pre-commit a buyback claim payment as `pending:*` AND ensure today's buyback daily spend
    /// reflects at least `expected_hive_raw` (no-op when Step D already committed `commit_hive`).
    /// Returns the extra delta added to `buyback:{utc_date}` so definitive non-send rollback is exact.
    pub fn mark_buyback_claim_pending_with_spend_floor(
        &self,
        claim_id: u64,
        utc_date: &str,
        now_unix: u64,
        expected_hive_raw: u128,
    ) -> Result<u128> {
        let key = format!("buyback:{utc_date}");
        let w = self.db.begin_write()?;
        let added_delta = {
            let mut t = w.open_table(PAID_BUYBACK_CLAIMS)?;
            let val = format!("pending:{now_unix}");
            t.insert(claim_id, val.as_str())?;

            let mut daily = w.open_table(DAILY_SPENT_HIVE)?;
            let prev = daily.get(key.as_str())?.map(|v| v.value()).unwrap_or(0);
            if prev < expected_hive_raw {
                daily.insert(key.as_str(), expected_hive_raw)?;
                expected_hive_raw - prev
            } else {
                0
            }
        };
        w.commit()?;
        Ok(added_delta)
    }

    /// Atomically roll back a pre-committed `pending:*` buyback claim marker (and any floor delta
    /// added during pre-commit) ONLY after a definitive non-send rejection.
    pub fn rollback_buyback_claim_pending(
        &self,
        claim_id: u64,
        utc_date: &str,
        added_spend_raw: u128,
    ) -> Result<bool> {
        let key = format!("buyback:{utc_date}");
        let w = self.db.begin_write()?;
        let rolled_back = {
            let mut t = w.open_table(PAID_BUYBACK_CLAIMS)?;
            let is_pending = t
                .get(claim_id)?
                .is_some_and(|v| v.value().starts_with("pending:"));
            if !is_pending {
                false
            } else {
                t.remove(claim_id)?;
                if added_spend_raw > 0 {
                    let mut daily = w.open_table(DAILY_SPENT_HIVE)?;
                    let prev = daily.get(key.as_str())?.map(|v| v.value()).unwrap_or(0);
                    daily.insert(key.as_str(), prev.saturating_sub(added_spend_raw))?;
                }
                true
            }
        };
        w.commit()?;
        Ok(rolled_back)
    }

    /// Atomically record an already-paid buyback claim discovered on Hive L1 history and ensure
    /// today's buyback daily spend is at least `expected_hive_raw`.
    pub fn mark_buyback_claim_paid_existing(
        &self,
        claim_id: u64,
        tx_id: &str,
        utc_date: &str,
        expected_hive_raw: u128,
    ) -> Result<()> {
        let key = format!("buyback:{utc_date}");
        let w = self.db.begin_write()?;
        {
            let mut t = w.open_table(PAID_BUYBACK_CLAIMS)?;
            t.insert(claim_id, tx_id)?;

            let mut daily = w.open_table(DAILY_SPENT_HIVE)?;
            let prev = daily.get(key.as_str())?.map(|v| v.value()).unwrap_or(0);
            if prev < expected_hive_raw {
                daily.insert(key.as_str(), expected_hive_raw)?;
            }
        }
        w.commit()?;
        Ok(())
    }

    pub fn mark_buyback_claim_paid(&self, claim_id: u64, tx_id: &str) -> Result<()> {
        let w = self.db.begin_write()?;
        {
            let mut t = w.open_table(PAID_BUYBACK_CLAIMS)?;
            t.insert(claim_id, tx_id)?;
        }
        w.commit()?;
        Ok(())
    }

    /// Clear a pre-committed `pending:*` buyback claim marker after a definitive pre-send/rejected error (test helper).
    #[cfg(test)]
    pub fn clear_buyback_claim_pending(&self, claim_id: u64) -> Result<()> {
        let w = self.db.begin_write()?;
        {
            let mut t = w.open_table(PAID_BUYBACK_CLAIMS)?;
            let is_pending = t
                .get(claim_id)?
                .is_some_and(|v| v.value().starts_with("pending:"));
            if is_pending {
                t.remove(claim_id)?;
            }
        }
        w.commit()?;
        Ok(())
    }

    pub fn last_buyback_unix(&self) -> Result<u64> {
        let r = self.db.begin_read()?;
        let t = r.open_table(META_U64)?;
        Ok(t.get(KEY_LAST_BUYBACK_UNIX)?.map(|v| v.value()).unwrap_or(0))
    }

    /// Replay-protection nonce check (rejects reused nonces and prunes nonces older than 10 min).
    pub fn check_and_record_nonce(&self, nonce: &str, now_unix: u64) -> Result<bool> {
        let w = self.db.begin_write()?;
        let accepted = {
            let mut nonces = w.open_table(USED_NONCES)?;
            if nonces.get(nonce)?.is_some() {
                false
            } else {
                let cutoff = now_unix.saturating_sub(600);
                let mut stale = Vec::new();
                for item in nonces.iter()? {
                    let (k, v) = item?;
                    if v.value() < cutoff {
                        stale.push(k.value().to_string());
                    }
                }
                for k in stale {
                    nonces.remove(k.as_str())?;
                }
                nonces.insert(nonce, now_unix)?;
                true
            }
        };
        w.commit()?;
        Ok(accepted)
    }

    pub fn insert_limit_bid(
        &self,
        token: String,
        token_precision: u8,
        total_tokens_raw: u128,
        total_hive_raw: u128,
        created_at_unix: u64,
        expires_at_unix: u64,
    ) -> Result<LimitBidRecord> {
        let w = self.db.begin_write()?;
        let rec = {
            let mut meta = w.open_table(META_U64)?;
            let next_id = meta.get(KEY_NEXT_BID_ID)?.map(|v| v.value()).unwrap_or(1);
            meta.insert(KEY_NEXT_BID_ID, next_id + 1)?;

            let rec = LimitBidRecord {
                bid_id: next_id,
                token,
                token_precision,
                total_tokens_raw,
                remaining_tokens_raw: total_tokens_raw,
                total_hive_raw,
                remaining_hive_raw: total_hive_raw,
                created_at_unix,
                expires_at_unix,
            };
            let encoded = serde_json::to_string(&rec)?;
            let mut bids = w.open_table(LIMIT_BIDS)?;
            bids.insert(next_id, encoded.as_str())?;
            rec
        };
        w.commit()?;
        Ok(rec)
    }

    pub fn list_open_limit_bids(
        &self,
        token_filter: Option<&str>,
        now_unix: u64,
    ) -> Result<Vec<LimitBidRecord>> {
        let r = self.db.begin_read()?;
        let t = r.open_table(LIMIT_BIDS)?;
        let mut out = Vec::new();
        for item in t.iter()? {
            let (_, val) = item?;
            if let Ok(rec) = serde_json::from_str::<LimitBidRecord>(val.value()) {
                if rec.expires_at_unix > now_unix
                    && rec.remaining_tokens_raw > 0
                    && rec.remaining_hive_raw >= 100
                    && token_filter.map_or(true, |sym| rec.token == sym)
                {
                    out.push(rec);
                }
            }
        }
        Ok(out)
    }

    pub fn delete_limit_bid(&self, bid_id: u64) -> Result<bool> {
        let w = self.db.begin_write()?;
        let existed = {
            let mut bids = w.open_table(LIMIT_BIDS)?;
            let found = bids.remove(bid_id)?.is_some();
            found
        };
        w.commit()?;
        Ok(existed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn ledger_isolates_per_token_state_and_persists_bids() {
        let dir = tempdir().unwrap();
        {
            let ledger = MmLedger::open(dir.path()).unwrap();
            let mut st_a = ledger.load_or_init_token_state("TOKA", 0.01).unwrap();
            let st_b = ledger.load_or_init_token_state("TOKB", 0.5).unwrap();
            assert_eq!(st_a.net_hive_spent_raw, 0);
            assert_eq!(st_b.net_hive_spent_raw, 0);

            st_a.net_hive_spent_raw = 5_000;
            ledger
                .record_intent_fill_atomic(&IntentFillCommit {
                    intent_id: 10,
                    tx_id: "tx10",
                    token: "TOKA",
                    utc_date: "2026-12-15",
                    hive_spent_raw: 5_000,
                    custom_bid_consumptions: &[],
                    updated_token_state: Some(&st_a),
                })
                .unwrap();

            assert!(ledger.is_intent_paid(10).unwrap());
            assert_eq!(ledger.token_daily_spent_hive("TOKA", "2026-12-15").unwrap(), 5_000);
            assert_eq!(ledger.token_daily_spent_hive("TOKB", "2026-12-15").unwrap(), 0);
            assert!(ledger.check_and_record_nonce("n1", 1000).unwrap());
            assert!(!ledger.check_and_record_nonce("n1", 1005).unwrap());
        }

        let ledger = MmLedger::open(dir.path()).unwrap();
        assert_eq!(ledger.load_or_init_token_state("TOKA", 1.0).unwrap().net_hive_spent_raw, 5_000);
        assert_eq!(ledger.load_or_init_token_state("TOKB", 1.0).unwrap().net_hive_spent_raw, 0);

        // Funding deposits are strictly idempotent and isolated per token.
        assert_eq!(
            ledger.credit_market_funding("tx1:0", "TOKA", 25_000, 1.0).unwrap(),
            Some(25_000)
        );
        assert_eq!(
            ledger.credit_market_funding("tx1:0", "TOKA", 25_000, 1.0).unwrap(),
            None
        );
        assert_eq!(
            ledger.load_or_init_token_state("TOKA", 1.0).unwrap().extra_hive_budget_raw,
            25_000
        );
        assert_eq!(
            ledger.load_or_init_token_state("TOKB", 1.0).unwrap().extra_hive_budget_raw,
            0
        );

        // Ask-ladder sales replenish net_hive_spent_raw exactly once per event_id.
        assert!(ledger.credit_ask_fill_proceeds(99, "TOKA", 2_000, 1.0).unwrap());
        assert!(!ledger.credit_ask_fill_proceeds(99, "TOKA", 2_000, 1.0).unwrap());
        assert_eq!(ledger.load_or_init_token_state("TOKA", 1.0).unwrap().net_hive_spent_raw, 3_000);
    }
}
