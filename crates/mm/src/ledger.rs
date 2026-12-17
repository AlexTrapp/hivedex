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

    /// Pre-commit an intent as pending BEFORE broadcasting native L1 HIVE (prevents double-pay on timeout/crash).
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

    /// Pre-commit a buyback claim as pending BEFORE broadcasting native L1 HIVE.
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

    pub fn record_buyback_spend(&self, utc_date: &str, hive_raw: u128) -> Result<()> {
        let key = format!("buyback:{utc_date}");
        let w = self.db.begin_write()?;
        {
            let mut daily = w.open_table(DAILY_SPENT_HIVE)?;
            let prev = daily.get(key.as_str())?.map(|v| v.value()).unwrap_or(0);
            daily.insert(key.as_str(), prev.saturating_add(hive_raw))?;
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

    /// Record an already-paid intent discovered in Hive L1 history.
    pub fn mark_intent_paid_existing(&self, intent_id: u64, tx_id: &str) -> Result<()> {
        let w = self.db.begin_write()?;
        {
            let mut paid = w.open_table(PAID_INTENTS)?;
            paid.insert(intent_id, tx_id)?;
        }
        w.commit()?;
        Ok(())
    }

    /// Clear a pre-committed `pending:*` intent marker after a definitive pre-send/rejected error.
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

    pub fn mark_buyback_claim_paid(&self, claim_id: u64, tx_id: &str) -> Result<()> {
        let w = self.db.begin_write()?;
        {
            let mut t = w.open_table(PAID_BUYBACK_CLAIMS)?;
            t.insert(claim_id, tx_id)?;
        }
        w.commit()?;
        Ok(())
    }

    /// Clear a pre-committed `pending:*` buyback claim marker after a definitive pre-send/rejected error.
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

    pub fn set_last_buyback_unix(&self, ts: u64) -> Result<()> {
        let w = self.db.begin_write()?;
        {
            let mut t = w.open_table(META_U64)?;
            t.insert(KEY_LAST_BUYBACK_UNIX, ts)?;
        }
        w.commit()?;
        Ok(())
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
