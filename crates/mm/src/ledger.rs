use std::path::Path;

use anyhow::{Context, Result};
use redb::{Database, ReadableTable, TableDefinition};

const PAID_INTENTS: TableDefinition<u64, &str> = TableDefinition::new("paid_intents");
const DAILY_SPENT_HIVE: TableDefinition<&str, u128> = TableDefinition::new("daily_spent_hive");
const CURVE_STATE: TableDefinition<&str, u128> = TableDefinition::new("curve_state");

const KEY_VIRTUAL_HIVE_RAW: &str = "virtual_hive_raw";
const KEY_VIRTUAL_TOKENS_RAW: &str = "virtual_tokens_raw";

/// Crash-safe embedded `redb` anti-double-pay ledger & persistent virtual curve state.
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

    /// Atomically record a filled intent, increment daily HIVE spend, and update virtual curve reserves.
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn ledger_persists_fills_daily_spend_and_reserves() {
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
        }

        // Reopen from disk to prove durability
        let ledger = MmLedger::open(dir.path()).unwrap();
        assert!(ledger.is_intent_paid(42).unwrap());
        assert_eq!(ledger.daily_spent_hive("2026-12-15").unwrap(), 5_000);
        assert_eq!(
            ledger.load_or_init_reserves(1, 1).unwrap(),
            (95_000, 105_263_157)
        );
    }
}
