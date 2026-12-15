use std::cmp::Ordering;

use hivedex_protocol::constants::{DEFAULT_MIN_FILL_HIVE, MIN_INTENT_HIVE_RAW};
use ruint::aliases::U256;
use serde::Serialize;

use crate::hive_tx::format_hive_l1;
use crate::ledger::LimitBidRecord;

/// Exact `U256` constant-product virtual curve strategy (zero floating-point settlement math).
#[derive(Debug, Clone)]
pub struct VirtualCurve {
    pub virtual_hive_raw: u128,
    pub virtual_tokens_raw: u128,
    pub spread_bps: u16,
    pub max_single_buy_hive_raw: u128,
    pub token_precision: u8,
}

#[derive(Debug, Clone, Serialize)]
pub struct SolverQuoteResponse {
    pub solver: String,
    pub token: String,
    pub sell_amount: String,
    pub hive_out_raw: String,
    pub hive_out: String,
    pub price_hive: f64,
    pub spread_bps: u16,
    pub ttl_blocks: u64,
    pub source: String,
}

/// Result of matching a user's `sell_amount_raw` against the operator's resting Limit Buy bids.
#[derive(Debug, Clone)]
pub struct LimitBidMatch {
    pub quote: SolverQuoteResponse,
    /// Per-bid fills: `(bid_id, tokens_taken_raw, hive_paid_raw)`.
    pub consumptions: Vec<(u64, u128, u128)>,
}

/// Compare two Limit Buy bids by exact HIVE-per-token unit price descending (best bid for seller first).
fn cmp_bid_price_desc(a: &LimitBidRecord, b: &LimitBidRecord) -> Ordering {
    let lhs = U256::from(a.total_hive_raw) * U256::from(b.total_tokens_raw);
    let rhs = U256::from(b.total_hive_raw) * U256::from(a.total_tokens_raw);
    rhs.cmp(&lhs).then_with(|| a.bid_id.cmp(&b.bid_id))
}

/// Exact `U256` matching of `sell_amount_raw` across open Limit Buy bids (highest price first).
/// Returns `None` if open bids cannot cover 100% of `sell_amount_raw` or output is outside bounds.
pub fn quote_limit_bids(
    solver: &str,
    token: &str,
    sell_amount_raw: u128,
    open_bids: &[LimitBidRecord],
    max_single_buy_hive_raw: u128,
) -> Option<LimitBidMatch> {
    if sell_amount_raw == 0 || open_bids.is_empty() {
        return None;
    }
    let mut sorted: Vec<&LimitBidRecord> = open_bids
        .iter()
        .filter(|b| b.token == token && b.remaining_tokens_raw > 0 && b.remaining_hive_raw >= MIN_INTENT_HIVE_RAW)
        .collect();
    if sorted.is_empty() {
        return None;
    }
    sorted.sort_by(|a, b| cmp_bid_price_desc(a, b));

    let token_precision = sorted[0].token_precision;
    let mut left = sell_amount_raw;
    let mut total_hive_out: u128 = 0;
    let mut consumptions = Vec::new();

    for bid in sorted {
        if left == 0 {
            break;
        }
        let take_tokens = left.min(bid.remaining_tokens_raw);
        if take_tokens == 0 || bid.total_tokens_raw == 0 {
            continue;
        }
        let hive_u256 = (U256::from(take_tokens) * U256::from(bid.total_hive_raw))
            / U256::from(bid.total_tokens_raw);
        let hive_for_take = u128::try_from(hive_u256).ok()?.min(bid.remaining_hive_raw);
        if hive_for_take == 0 {
            continue;
        }
        left -= take_tokens;
        total_hive_out = total_hive_out.checked_add(hive_for_take)?;
        consumptions.push((bid.bid_id, take_tokens, hive_for_take));
    }

    if left > 0 || total_hive_out < MIN_INTENT_HIVE_RAW {
        return None;
    }
    if max_single_buy_hive_raw > 0 && total_hive_out > max_single_buy_hive_raw {
        return None;
    }

    let scale = 10f64.powi(token_precision as i32);
    let sell_whole = (sell_amount_raw as f64) / scale;
    let hive_whole = (total_hive_out as f64) / 1_000.0;
    let price_hive = if sell_whole > 0.0 {
        hive_whole / sell_whole
    } else {
        0.0
    };

    Some(LimitBidMatch {
        quote: SolverQuoteResponse {
            solver: solver.to_string(),
            token: token.to_string(),
            sell_amount: sell_amount_raw.to_string(),
            hive_out_raw: total_hive_out.to_string(),
            hive_out: format_hive_l1(total_hive_out)
                .trim_end_matches(" HIVE")
                .to_string(),
            price_hive,
            spread_bps: 0,
            ttl_blocks: 20,
            source: "limit_bid".to_string(),
        },
        consumptions,
    })
}

/// Display unit price in HIVE per 1 whole token for a Limit Buy bid.
pub fn limit_bid_unit_price_hive(bid: &LimitBidRecord) -> f64 {
    if bid.total_tokens_raw == 0 {
        return 0.0;
    }
    let tok_whole = (bid.total_tokens_raw as f64) / 10f64.powi(bid.token_precision as i32);
    let hive_whole = (bid.total_hive_raw as f64) / 1_000.0;
    if tok_whole > 0.0 {
        hive_whole / tok_whole
    } else {
        0.0
    }
}

impl VirtualCurve {
    /// Quote native L1 HIVE output (raw milli-HIVE, rounded down) when a user sells `sell_amount_raw` tokens.
    pub fn quote_sell_tokens_for_hive(
        &self,
        solver: &str,
        token: &str,
        sell_amount_raw: u128,
    ) -> Option<SolverQuoteResponse> {
        if sell_amount_raw == 0 || self.virtual_hive_raw == 0 || self.virtual_tokens_raw == 0 {
            return None;
        }
        let keep_bps = 10_000u128.checked_sub(self.spread_bps as u128)?;
        let effective_in = (U256::from(sell_amount_raw) * U256::from(keep_bps)) / U256::from(10_000u64);
        if effective_in.is_zero() {
            return None;
        }

        let num = U256::from(self.virtual_hive_raw) * effective_in;
        let den = U256::from(self.virtual_tokens_raw) + effective_in;
        let out_u256 = num / den;
        let hive_out_raw = u128::try_from(out_u256).ok()?;

        if hive_out_raw < MIN_INTENT_HIVE_RAW {
            return None;
        }
        if self.max_single_buy_hive_raw > 0 && hive_out_raw > self.max_single_buy_hive_raw {
            return None;
        }

        let scale = 10f64.powi(self.token_precision as i32);
        let sell_whole = (sell_amount_raw as f64) / scale;
        let hive_whole = (hive_out_raw as f64) / 1_000.0;
        let price_hive = if sell_whole > 0.0 {
            hive_whole / sell_whole
        } else {
            0.0
        };

        Some(SolverQuoteResponse {
            solver: solver.to_string(),
            token: token.to_string(),
            sell_amount: sell_amount_raw.to_string(),
            hive_out_raw: hive_out_raw.to_string(),
            hive_out: format_hive_l1(hive_out_raw)
                .trim_end_matches(" HIVE")
                .to_string(),
            price_hive,
            spread_bps: self.spread_bps,
            ttl_blocks: 20,
            source: "curve".to_string(),
        })
    }

    /// Compute ask `want_hive_raw` (rounded up, at least `DEFAULT_MIN_FILL_HIVE`) for a standing sell order.
    pub fn ask_hive_for_sell_order(&self, sell_tokens_raw: u128) -> Option<u128> {
        if sell_tokens_raw == 0 || self.virtual_hive_raw == 0 || self.virtual_tokens_raw == 0 {
            return None;
        }
        let mult_bps = 10_000u128 + (self.spread_bps as u128);
        let num = U256::from(sell_tokens_raw) * U256::from(self.virtual_hive_raw) * U256::from(mult_bps);
        let den = U256::from(self.virtual_tokens_raw) * U256::from(10_000u64);
        let want_u256 = (num + den - U256::from(1u64)) / den;
        let want_raw = u128::try_from(want_u256).ok()?;
        Some(want_raw.max(DEFAULT_MIN_FILL_HIVE))
    }

    /// Mid price in HIVE per 1 whole token (display only).
    pub fn mid_price_hive(&self) -> f64 {
        if self.virtual_tokens_raw == 0 {
            return 0.0;
        }
        let tok_whole = (self.virtual_tokens_raw as f64) / 10f64.powi(self.token_precision as i32);
        let hive_whole = (self.virtual_hive_raw as f64) / 1_000.0;
        if tok_whole > 0.0 {
            hive_whole / tok_whole
        } else {
            0.0
        }
    }

    /// Advance virtual reserves after buying `tokens_received_raw` and paying `hive_paid_raw`.
    pub fn apply_buy_fill(&mut self, tokens_received_raw: u128, hive_paid_raw: u128) {
        self.virtual_tokens_raw = self.virtual_tokens_raw.saturating_add(tokens_received_raw);
        self.virtual_hive_raw = self.virtual_hive_raw.saturating_sub(hive_paid_raw).max(1_000);
    }
}

/// Parse a decimal string (e.g. `"50.000"` or `"100000"`) into exact raw integer base units for `precision`.
pub fn parse_decimal_to_raw(s: &str, precision: u8) -> Result<u128, String> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Err("empty decimal string".into());
    }
    let (whole, frac) = match trimmed.split_once('.') {
        Some((w, f)) => (w, f),
        None => (trimmed, ""),
    };
    if whole.is_empty()
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || !frac.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(format!("invalid decimal amount: {trimmed}"));
    }
    if frac.len() > precision as usize {
        return Err(format!(
            "amount {trimmed} exceeds token precision {precision}"
        ));
    }
    let mut digits = String::with_capacity(whole.len() + precision as usize);
    digits.push_str(whole);
    digits.push_str(frac);
    for _ in 0..(precision as usize - frac.len()) {
        digits.push('0');
    }
    digits
        .parse::<u128>()
        .map_err(|_| format!("amount overflows u128: {trimmed}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_u256_quote_and_ask_math() {
        let mut curve = VirtualCurve {
            virtual_hive_raw: 100_000,
            virtual_tokens_raw: 100_000_000,
            spread_bps: 100,
            max_single_buy_hive_raw: 50_000,
            token_precision: 3,
        };

        let q = curve
            .quote_sell_tokens_for_hive("mm1", "HONEYPOT", 1_000_000)
            .expect("quote in bounds");
        assert_eq!(q.hive_out_raw, "980");
        assert_eq!(q.hive_out, "0.980");
        assert_eq!(q.source, "curve");

        assert_eq!(curve.ask_hive_for_sell_order(5_000_000), Some(5_050));
        assert!(curve
            .quote_sell_tokens_for_hive("mm1", "HONEYPOT", 200_000_000)
            .is_none());

        let mid_before = curve.mid_price_hive();
        curve.apply_buy_fill(1_000_000, 980);
        assert!(curve.mid_price_hive() < mid_before);
    }

    #[test]
    fn limit_bid_matching_picks_highest_price_first() {
        let bids = vec![
            LimitBidRecord {
                bid_id: 1,
                token: "HONEYPOT".into(),
                token_precision: 3,
                total_tokens_raw: 1_000_000, // 1,000 TOK @ 0.010 HIVE = 10 HIVE
                remaining_tokens_raw: 1_000_000,
                total_hive_raw: 10_000,
                remaining_hive_raw: 10_000,
                created_at_unix: 100,
                expires_at_unix: 9999,
            },
            LimitBidRecord {
                bid_id: 2,
                token: "HONEYPOT".into(),
                token_precision: 3,
                total_tokens_raw: 500_000, // 500 TOK @ 0.020 HIVE = 10 HIVE (higher bid!)
                remaining_tokens_raw: 500_000,
                total_hive_raw: 10_000,
                remaining_hive_raw: 10_000,
                created_at_unix: 101,
                expires_at_unix: 9999,
            },
        ];

        // Selling 700 TOK => 500 from bid #2 (10.000 HIVE) + 200 from bid #1 (2.000 HIVE) = 12.000 HIVE
        let m = quote_limit_bids("mm1", "HONEYPOT", 700_000, &bids, 50_000).unwrap();
        assert_eq!(m.quote.hive_out_raw, "12000");
        assert_eq!(m.quote.source, "limit_bid");
        assert_eq!(m.consumptions, vec![(2, 500_000, 10_000), (1, 200_000, 2_000)]);

        // Selling more than total resting bids => None
        assert!(quote_limit_bids("mm1", "HONEYPOT", 2_000_000, &bids, 50_000).is_none());
    }

    #[test]
    fn parse_decimal_precision() {
        assert_eq!(parse_decimal_to_raw("50.000", 3).unwrap(), 50_000);
        assert_eq!(parse_decimal_to_raw("100", 3).unwrap(), 100_000);
        assert_eq!(parse_decimal_to_raw("0.1", 3).unwrap(), 100);
        assert!(parse_decimal_to_raw("0.1234", 3).is_err());
    }
}
