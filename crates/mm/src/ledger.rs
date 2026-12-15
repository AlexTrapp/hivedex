use std::path::Path;

use anyhow::{Context, Result};
use redb::{Database, ReadableTable, TableDefinition};
use serde::{Deserialize, Serialize};

const PAID_INTENTS: TableDefinition<u64, &str> = TableDefinition::new("paid_intents");
const DAILY_SPENT_HIVE: TableDefinition<&str, u128> = TableDefinition::new("daily_spent_hive");
const CURVE_STATE: TableDefinition<&str, u128> = TableDefinition::new("curve_state");
const LIMIT_BIDS: TableDefinition<u64, &str> = TableDefinition::new("limit_bids");
const META_U64: TableDefinition<&str, u64> = TableDefinition::new("meta_u64");
const USED_NONCES: TableDefinition<&str, u64> = TableDefinition::new("used_nonces");

const KEY_VIRTUAL_HIVE_RAW: &str = "virtual_hive_raw";
const KEY_VIRTUAL_TOKENS_RAW: &str = "virtual_tokens_raw";
const KEY_NEXT_BID_ID: &str = "next_bid_id";

/// A resting Limit Buy order owned by this `hivedex-mm` operator (persisted in `redb`).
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

/// Crash-safe embedded `redb` anti-double-pay ledger, Limit Buy book & persistent curve state.
pub struct MmLedger {
    db: Database,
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
            let _ = w.open_table(DAILY_SPENT_HIVE)?;
            let _ = w.open_table(CURVE_STATE)?;
            let _ = w.open_table(LIMIT_BIDS)?;
            let _ = w.open_table(META_U64)?;
            let _ = w.open_table(USED_NONCES)?;
        }
        w.commit()?;
        Ok(Self { db })
    }

    pub fn is_intent_paid(&self, intent_id: u64) -> Result<bool> {
        let r = self.db.begin_read()?;
        let t = r.open_table(PAID_INTENTS)?;
        Ok(t.get(intent_id)?.is_some())
    }

    pub fn daily_spent_hive(&self, utc_date: &str) -> Result<u128> {
        let r = self.db.begin_read()?;
        let t = r.open_table(DAILY_SPENT_HIVE)?;
        Ok(t.get(utc_date)?.map(|v| v.value()).unwrap_or(0))
    }

    /// Load persisted virtual curve reserves, or initialize them from `(default_hive_raw, default_tokens_raw)`.
    pub fn load_or_init_reserves(
        &self,
        default_hive_raw: u128,
        default_tokens_raw: u128,
    ) -> Result<(u128, u128)> {
        let r = self.db.begin_read()?;
        let t = r.open_table(CURVE_STATE)?;
        let h = t.get(KEY_VIRTUAL_HIVE_RAW)?.map(|v| v.value());
        let tok = t.get(KEY_VIRTUAL_TOKENS_RAW)?.map(|v| v.value());
        drop(t);
        drop(r);

        if let (Some(hv), Some(tv)) = (h, tok) {
            if hv > 0 && tv > 0 {
                return Ok((hv, tv));
            }
        }

        let w = self.db.begin_write()?;
        {
            let mut t = w.open_table(CURVE_STATE)?;
            t.insert(KEY_VIRTUAL_HIVE_RAW, default_hive_raw)?;
            t.insert(KEY_VIRTUAL_TOKENS_RAW, default_tokens_raw)?;
        }
        w.commit()?;
        Ok((default_hive_raw, default_tokens_raw))
    }

    /// Atomically record a curve-filled intent, increment daily HIVE spend, and update virtual curve reserves.
    pub fn record_intent_fill(
        &self,
        intent_id: u64,
        tx_id: &str,
        utc_date: &str,
        hive_spent_raw: u128,
        new_virtual_hive_raw: u128,
        new_virtual_tokens_raw: u128,
    ) -> Result<()> {
        let w = self.db.begin_write()?;
        {
            let mut paid = w.open_table(PAID_INTENTS)?;
            paid.insert(intent_id, tx_id)?;

            let mut daily = w.open_table(DAILY_SPENT_HIVE)?;
            let prev = daily.get(utc_date)?.map(|v| v.value()).unwrap_or(0);
            daily.insert(utc_date, prev.saturating_add(hive_spent_raw))?;

            let mut curve = w.open_table(CURVE_STATE)?;
            curve.insert(KEY_VIRTUAL_HIVE_RAW, new_virtual_hive_raw)?;
            curve.insert(KEY_VIRTUAL_TOKENS_RAW, new_virtual_tokens_raw)?;
        }
        w.commit()?;
        Ok(())
    }

    /// Atomically record a Limit-Bid-filled intent, increment daily HIVE spend, and decrement matched bids.
    pub fn record_limit_bid_intent_fill(
        &self,
        intent_id: u64,
        tx_id: &str,
        utc_date: &str,
        hive_spent_raw: u128,
        bid_consumptions: &[(u64, u128, u128)], // (bid_id, tokens_taken, hive_taken)
    ) -> Result<()> {
        let w = self.db.begin_write()?;
        {
            let mut paid = w.open_table(PAID_INTENTS)?;
            paid.insert(intent_id, tx_id)?;

            let mut daily = w.open_table(DAILY_SPENT_HIVE)?;
            let prev = daily.get(utc_date)?.map(|v| v.value()).unwrap_or(0);
            daily.insert(utc_date, prev.saturating_add(hive_spent_raw))?;

            let mut bids = w.open_table(LIMIT_BIDS)?;
            for &(bid_id, tok_taken, hive_taken) in bid_consumptions {
                let existing_json = bids.get(bid_id)?.map(|v| v.value().to_string());
                if let Some(raw_json) = existing_json {
                    if let Ok(mut rec) = serde_json::from_str::<LimitBidRecord>(&raw_json) {
                        rec.remaining_tokens_raw = rec.remaining_tokens_raw.saturating_sub(tok_taken);
                        rec.remaining_hive_raw = rec.remaining_hive_raw.saturating_sub(hive_taken);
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
        w.commit()?;
        Ok(())
    }

    /// Record an already-paid intent discovered in Hive L1 history (without moving curve reserves twice).
    pub fn mark_intent_paid_existing(&self, intent_id: u64, tx_id: &str) -> Result<()> {
        let w = self.db.begin_write()?;
        {
            let mut paid = w.open_table(PAID_INTENTS)?;
            paid.insert(intent_id, tx_id)?;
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
                // Prune expired nonces (> 600s old)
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

    /// Create and persist a new resting Limit Buy order.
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

    /// List all unexpired, open Limit Buy orders (optionally filtered by `token`).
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

    /// Delete (cancel) a resting Limit Buy order by `bid_id`. Returns `true` if existed.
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
    fn ledger_persists_fills_daily_spend_reserves_bids_and_nonces() {
        let dir = tempdir().unwrap();
        {
            let ledger = MmLedger::open(dir.path()).unwrap();
            assert!(!ledger.is_intent_paid(42).unwrap());
            let (h, t) = ledger.load_or_init_reserves(100_000, 100_000_000).unwrap();
            assert_eq!((h, t), (100_000, 100_000_000));

            ledger
                .record_intent_fill(42, "txabc", "2026-12-15", 5_000, 95_000, 105_263_157)
                .unwrap();
            assert!(ledger.is_intent_paid(42).unwrap());
            assert_eq!(ledger.daily_spent_hive("2026-12-15").unwrap(), 5_000);

            // Replay nonce protection
            assert!(ledger.check_and_record_nonce("n1", 1000).unwrap());
            assert!(!ledger.check_and_record_nonce("n1", 1005).unwrap());

            // Limit bid insert, partial fill, and cancel
            let b1 = ledger
                .insert_limit_bid("HONEYPOT".into(), 3, 1_000_000, 10_000, 1000, 2000)
                .unwrap();
            assert_eq!(b1.bid_id, 1);
            ledger
                .record_limit_bid_intent_fill(99, "tx99", "2026-12-15", 4_000, &[(1, 400_000, 4_000)])
                .unwrap();
            let open = ledger.list_open_limit_bids(Some("HONEYPOT"), 1500).unwrap();
            assert_eq!(open.len(), 1);
            assert_eq!(open[0].remaining_tokens_raw, 600_000);
            assert_eq!(open[0].remaining_hive_raw, 6_000);
        }

        // Reopen from disk to prove durability
        let ledger = MmLedger::open(dir.path()).unwrap();
        assert!(ledger.is_intent_paid(42).unwrap());
        assert!(ledger.is_intent_paid(99).unwrap());
        assert_eq!(ledger.daily_spent_hive("2026-12-15").unwrap(), 9_000);
        assert_eq!(ledger.list_open_limit_bids(Some("HONEYPOT"), 1500).unwrap().len(), 1);
        assert!(ledger.delete_limit_bid(1).unwrap());
        assert!(ledger.list_open_limit_bids(Some("HONEYPOT"), 1500).unwrap().is_empty());
    }
}
