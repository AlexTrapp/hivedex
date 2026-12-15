use std::cmp::Ordering;

use hivedex_protocol::constants::{DEFAULT_MIN_FILL_HIVE, MIN_INTENT_HIVE_RAW};
use ruint::aliases::U256;
use serde::Serialize;

use crate::config::ResolvedMarketConfig;
use crate::hive_tx::format_hive_l1;
use crate::ledger::{FlowSample, LimitBidRecord, TokenMarketState};

/// Synthetic bid ID base for auto-generated 10-level strategy bids (keeps custom Keychain bids < 10_000_000).
pub const STRATEGY_BID_ID_BASE: u64 = 10_000_000;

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

/// Target on-chain Ask rung to maintain on the HiveDEX Order Book.
#[derive(Debug, Clone, PartialEq)]
pub struct TargetAskRung {
    pub level: usize,
    pub offset_bps: u16,
    pub price_hive: f64,
    pub sell_tokens_raw: u128,
    pub want_hive_raw: u128,
}

/// Complete computed snapshot of a token's 10-level Bid & Ask ladders.
#[derive(Debug, Clone)]
pub struct LadderPlan {
    pub fair_price_hive: f64,
    pub reservation_price_hive: f64,
    pub inventory_ratio: f64,
    pub skew_bps: f64,
    pub realized_vol_bps: f64,
    pub velocity_sell_15m_hive_raw: u128,
    pub effective_min_spread_bps: u16,
    pub circuit_breaker_active: bool,
    pub bid_rungs: Vec<LimitBidRecord>,
    pub ask_rungs: Vec<TargetAskRung>,
}

/// Result of matching a user's `sell_amount_raw` across custom Keychain Limit Buys + strategy Bid Ladder.
#[derive(Debug, Clone)]
pub struct BidBookMatch {
    pub quote: SolverQuoteResponse,
    /// Custom Keychain bids consumed: `(bid_id, tokens_taken_raw, hive_paid_raw)` (excludes synthetic strategy rungs).
    pub custom_consumptions: Vec<(u64, u128, u128)>,
    /// Whether any synthetic strategy bid rung participated in this fill.
    pub used_strategy_ladder: bool,
}

/// Compute realized return volatility (in bps) from recent 5m candle closes.
pub fn compute_realized_vol_bps(candle_closes: &[f64]) -> f64 {
    if candle_closes.len() < 2 {
        return 0.0;
    }
    let mut returns = Vec::with_capacity(candle_closes.len() - 1);
    for w in candle_closes.windows(2) {
        if w[0] > 0.0 && w[1] > 0.0 {
            let r = (w[1] - w[0]) / w[0];
            returns.push(r);
        }
    }
    if returns.is_empty() {
        return 0.0;
    }
    let mean = returns.iter().sum::<f64>() / (returns.len() as f64);
    let var = returns
        .iter()
        .map(|r| (r - mean).powi(2))
        .sum::<f64>()
        / (returns.len() as f64);
    (var.sqrt() * 10_000.0).min(5_000.0)
}

/// Sum rolling net sell flow into the bot over the last `window_secs`.
pub fn rolling_sell_flow_hive(flows: &[FlowSample], now_unix: u64, window_secs: u64) -> u128 {
    let cutoff = now_unix.saturating_sub(window_secs);
    let mut sell_sum: u128 = 0;
    let mut buy_sum: u128 = 0;
    for f in flows {
        if f.ts_unix >= cutoff {
            if f.is_sell_into_bot {
                sell_sum = sell_sum.saturating_add(f.hive_raw);
            } else {
                buy_sum = buy_sum.saturating_add(f.hive_raw);
            }
        }
    }
    sell_sum.saturating_sub(buy_sum)
}

/// Generate geometrically spaced rung offsets from `min_spread_bps` to `max_range_bps` across `levels` rungs.
pub fn geometric_rung_offsets_bps(
    levels: usize,
    min_spread_bps: u16,
    max_range_bps: u16,
) -> Vec<u16> {
    let n = levels.clamp(1, 20);
    let lo = (min_spread_bps as f64).max(25.0);
    let hi = (max_range_bps as f64).max(lo + 50.0);
    if n == 1 {
        return vec![lo.round() as u16];
    }
    let ratio = hi / lo;
    (0..n)
        .map(|i| {
            let t = (i as f64) / ((n - 1) as f64);
            let bps = (lo * ratio.powf(t)).round();
            (bps as u16).clamp(min_spread_bps, max_range_bps)
        })
        .collect()
}

/// Progressive liquidity depth weights across `levels` rungs (sum = 1.0; deeper size further from mid).
pub fn progressive_rung_weights(levels: usize, power: f64) -> Vec<f64> {
    let n = levels.clamp(1, 20);
    let p = power.clamp(0.5, 4.0);
    let raw: Vec<f64> = (1..=n).map(|i| (i as f64).powf(p)).collect();
    let total: f64 = raw.iter().sum();
    raw.into_iter().map(|w| w / total).collect()
}

/// Build the full 10-level Avellaneda-Stoikov + Velocity/Volatility Bid & Ask Ladder for one token.
pub fn build_market_ladder(
    cfg: &ResolvedMarketConfig,
    st: &TokenMarketState,
    token_precision: u8,
    liquid_tokens_raw: u128,
    candle_closes: &[f64],
    now_unix: u64,
) -> LadderPlan {
    let fair = st.fair_price_hive.max(1e-9);
    let remaining_hive_budget_raw = cfg.hive_budget_raw.saturating_sub(st.net_hive_spent_raw);
    let remaining_hive = (remaining_hive_budget_raw as f64) / 1_000.0;

    let token_budget_raw = parse_decimal_to_raw(&cfg.token_budget_str, token_precision).unwrap_or(0);
    let active_tokens_raw = if token_budget_raw > 0 {
        liquid_tokens_raw.min(token_budget_raw)
    } else {
        liquid_tokens_raw
    };
    let tok_scale = 10f64.powi(token_precision as i32);
    let token_val_hive = ((active_tokens_raw as f64) / tok_scale) * fair;
    let total_val = token_val_hive + remaining_hive;

    // 1. Avellaneda-Stoikov Inventory Skew
    let inventory_ratio = if total_val > 0.0 {
        (token_val_hive / total_val).clamp(0.0, 1.0)
    } else {
        0.5
    };
    // Token-heavy (ratio > 0.5) => negative skew (lower bids & asks to shed inventory)
    // Token-light (ratio < 0.5) => positive skew (raise bids & asks to attract inventory)
    let skew_bps = (0.5 - inventory_ratio) * 2.0 * (cfg.inventory_skew_bps as f64);
    let reservation_price_hive = (fair * (1.0 + skew_bps / 10_000.0)).max(1e-9);

    // 2. Realized Volatility & Rolling Velocity Dynamic Spread
    let realized_vol_bps = compute_realized_vol_bps(candle_closes);
    let velocity_sell_15m_hive_raw =
        rolling_sell_flow_hive(&st.recent_flows, now_unix, cfg.velocity_window_secs);
    let vol_widen_bps = realized_vol_bps * 0.5;
    let vel_ratio = if cfg.hive_budget_raw > 0 {
        ((velocity_sell_15m_hive_raw as f64) / (cfg.hive_budget_raw as f64)).min(1.5)
    } else {
        0.0
    };
    let vel_widen_bps = vel_ratio * 600.0;
    let effective_min_spread_bps = ((cfg.min_spread_bps as f64) + vol_widen_bps + vel_widen_bps)
        .round()
        .clamp(cfg.min_spread_bps as f64, cfg.max_spread_bps as f64)
        as u16;

    let circuit_breaker_active = st.circuit_breaker_until_unix > now_unix
        || (cfg.circuit_breaker_15m_hive_raw > 0
            && velocity_sell_15m_hive_raw >= cfg.circuit_breaker_15m_hive_raw);

    let offsets =
        geometric_rung_offsets_bps(cfg.ladder_levels, effective_min_spread_bps, cfg.max_range_bps);
    let weights = progressive_rung_weights(cfg.ladder_levels, cfg.size_curve_power);

    // 3. Build 10-Level Bid Ladder (Green Bids)
    let mut bid_rungs = Vec::new();
    if cfg.post_bid_ladder && !circuit_breaker_active && remaining_hive_budget_raw >= MIN_INTENT_HIVE_RAW {
        let mut allocated_hive: u128 = 0;
        for (i, (&off_bps, &w)) in offsets.iter().zip(weights.iter()).enumerate() {
            if off_bps >= 9_500 {
                continue;
            }
            let bid_price = reservation_price_hive * (1.0 - (off_bps as f64) / 10_000.0);
            if bid_price <= 0.0 || !bid_price.is_finite() {
                continue;
            }
            let avail_hive = remaining_hive_budget_raw.saturating_sub(allocated_hive);
            if avail_hive < MIN_INTENT_HIVE_RAW {
                break;
            }
            let raw_hive = (((remaining_hive_budget_raw as f64) * w).floor() as u128).max(MIN_INTENT_HIVE_RAW);
            let rung_hive = raw_hive
                .min(avail_hive)
                .min(if cfg.max_single_buy_hive_raw > 0 {
                    cfg.max_single_buy_hive_raw
                } else {
                    u128::MAX
                });
            if rung_hive < MIN_INTENT_HIVE_RAW {
                continue;
            }
            let rung_tokens_whole = ((rung_hive as f64) / 1_000.0) / bid_price;
            let rung_tokens_raw = (rung_tokens_whole * tok_scale).ceil() as u128;
            if rung_tokens_raw == 0 {
                continue;
            }
            allocated_hive = allocated_hive.saturating_add(rung_hive);
            bid_rungs.push(LimitBidRecord {
                bid_id: STRATEGY_BID_ID_BASE + (i as u64),
                token: cfg.symbol.clone(),
                token_precision,
                total_tokens_raw: rung_tokens_raw,
                remaining_tokens_raw: rung_tokens_raw,
                total_hive_raw: rung_hive,
                remaining_hive_raw: rung_hive,
                created_at_unix: now_unix,
                expires_at_unix: now_unix + 300,
            });
        }
    }

    // 4. Build 10-Level Ask Ladder (Red On-Chain Sell Orders)
    let mut ask_rungs = Vec::new();
    if cfg.post_ask_ladder && active_tokens_raw > 0 {
        let mut allocated_tok: u128 = 0;
        for (i, (&off_bps, &w)) in offsets.iter().zip(weights.iter()).enumerate() {
            let ask_price = reservation_price_hive * (1.0 + (off_bps as f64) / 10_000.0);
            if ask_price <= 0.0 || !ask_price.is_finite() {
                continue;
            }
            let avail_tok = active_tokens_raw.saturating_sub(allocated_tok);
            if avail_tok == 0 {
                break;
            }
            let min_tok_for_1_hive =
                (((DEFAULT_MIN_FILL_HIVE as f64) / 1_000.0) / ask_price * tok_scale).ceil() as u128;
            let raw_tok = (((active_tokens_raw as f64) * w).floor() as u128).max(min_tok_for_1_hive);
            let rung_tok = raw_tok.min(avail_tok);
            if rung_tok == 0 {
                continue;
            }
            let want_hive_raw = (((rung_tok as f64) / tok_scale) * ask_price * 1_000.0).ceil() as u128;
            if want_hive_raw < DEFAULT_MIN_FILL_HIVE {
                continue;
            }
            allocated_tok = allocated_tok.saturating_add(rung_tok);
            ask_rungs.push(TargetAskRung {
                level: i,
                offset_bps: off_bps,
                price_hive: ask_price,
                sell_tokens_raw: rung_tok,
                want_hive_raw,
            });
        }
    }

    LadderPlan {
        fair_price_hive: fair,
        reservation_price_hive,
        inventory_ratio,
        skew_bps,
        realized_vol_bps,
        velocity_sell_15m_hive_raw,
        effective_min_spread_bps,
        circuit_breaker_active,
        bid_rungs,
        ask_rungs,
    }
}

/// Compare two Limit Buy bids by exact HIVE-per-token unit price descending (best bid for seller first).
fn cmp_bid_price_desc(a: &LimitBidRecord, b: &LimitBidRecord) -> Ordering {
    let lhs = U256::from(a.total_hive_raw) * U256::from(b.total_tokens_raw);
    let rhs = U256::from(b.total_hive_raw) * U256::from(a.total_tokens_raw);
    rhs.cmp(&lhs).then_with(|| a.bid_id.cmp(&b.bid_id))
}

/// Exact `U256` sweep of `sell_amount_raw` across ALL open bids (custom Keychain Limit Buys + 10-level strategy bids).
pub fn quote_combined_bids(
    solver: &str,
    token: &str,
    sell_amount_raw: u128,
    combined_bids: &[LimitBidRecord],
    max_single_buy_hive_raw: u128,
    effective_spread_bps: u16,
) -> Option<BidBookMatch> {
    if sell_amount_raw == 0 || combined_bids.is_empty() {
        return None;
    }
    let mut sorted: Vec<&LimitBidRecord> = combined_bids
        .iter()
        .filter(|b| {
            b.token == token
                && b.remaining_tokens_raw > 0
                && b.remaining_hive_raw >= MIN_INTENT_HIVE_RAW
        })
        .collect();
    if sorted.is_empty() {
        return None;
    }
    sorted.sort_by(|a, b| cmp_bid_price_desc(a, b));

    let token_precision = sorted[0].token_precision;
    let mut left = sell_amount_raw;
    let mut total_hive_out: u128 = 0;
    let mut custom_consumptions = Vec::new();
    let mut used_strategy_ladder = false;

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
        if bid.bid_id >= STRATEGY_BID_ID_BASE {
            used_strategy_ladder = true;
        } else {
            custom_consumptions.push((bid.bid_id, take_tokens, hive_for_take));
        }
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

    let source = match (!custom_consumptions.is_empty(), used_strategy_ladder) {
        (true, false) => "limit_bid",
        (false, true) => "ladder_mm",
        _ => "hybrid",
    };

    Some(BidBookMatch {
        quote: SolverQuoteResponse {
            solver: solver.to_string(),
            token: token.to_string(),
            sell_amount: sell_amount_raw.to_string(),
            hive_out_raw: total_hive_out.to_string(),
            hive_out: format_hive_l1(total_hive_out)
                .trim_end_matches(" HIVE")
                .to_string(),
            price_hive,
            spread_bps: effective_spread_bps,
            ttl_blocks: 20,
            source: source.to_string(),
        },
        custom_consumptions,
        used_strategy_ladder,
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
    use crate::config::{MarketFileConfig, StrategyDefaults};

    fn test_cfg() -> ResolvedMarketConfig {
        let entry = MarketFileConfig {
            symbol: "HONEYPOT".into(),
            enabled: true,
            initial_price_hive: 0.01,
            hive_budget: "100.000".into(),
            token_budget: "10000".into(),
            ladder_levels: Some(10),
            min_spread_bps: Some(100),
            max_range_bps: Some(2000),
            max_spread_bps: Some(1000),
            size_curve_power: Some(0.8),
            inventory_skew_bps: Some(400),
            reprice_drift_bps: Some(150),
            circuit_breaker_15m_hive: Some("50.000".into()),
            max_single_buy_hive: Some("50.000".into()),
            daily_buy_cap_hive: Some("250.000".into()),
            post_ask_ladder: true,
            post_bid_ladder: true,
        };
        ResolvedMarketConfig::from_file_entry(&entry, &StrategyDefaults::default()).unwrap()
    }

    #[test]
    fn ten_level_geometric_ladder_spans_min_spread_to_max_range() {
        let offs = geometric_rung_offsets_bps(10, 100, 2000);
        assert_eq!(offs.len(), 10);
        assert_eq!(offs[0], 100);
        assert_eq!(offs[9], 2000);
        // Strictly increasing spacing across all 10 rungs
        for w in offs.windows(2) {
            assert!(w[1] > w[0]);
        }

        let weights = progressive_rung_weights(10, 1.5);
        assert_eq!(weights.len(), 10);
        let sum: f64 = weights.iter().sum();
        assert!((sum - 1.0).abs() < 1e-9);
        assert!(weights[9] > weights[0] * 5.0);
    }

    #[test]
    fn inventory_skew_and_velocity_widen_spread_and_trip_circuit_breaker() {
        let cfg = test_cfg();
        let balanced = TokenMarketState {
            fair_price_hive: 0.01,
            net_hive_spent_raw: 0,
            circuit_breaker_until_unix: 0,
            recent_flows: vec![],
        };
        // Balanced: 10,000 TOK (= 100 HIVE) + 100 HIVE budget => inventory_ratio = 0.50, 0 skew
        let plan_calm = build_market_ladder(&cfg, &balanced, 3, 10_000_000, &[0.01, 0.01], 1000);
        assert_eq!(plan_calm.bid_rungs.len(), 10);
        assert_eq!(plan_calm.ask_rungs.len(), 10);
        assert!((plan_calm.skew_bps).abs() < 1e-6);
        assert_eq!(plan_calm.effective_min_spread_bps, 100);
        assert!(!plan_calm.circuit_breaker_active);

        // Heavy inventory (spent 60 HIVE => 40 HIVE left vs 100 HIVE tokens) + volatile candles + sell velocity
        let stressed = TokenMarketState {
            fair_price_hive: 0.01,
            net_hive_spent_raw: 60_000,
            circuit_breaker_until_unix: 0,
            recent_flows: vec![FlowSample {
                ts_unix: 950,
                is_sell_into_bot: true,
                hive_raw: 25_000,
            }],
        };
        let plan_stressed =
            build_market_ladder(&cfg, &stressed, 3, 10_000_000, &[0.01, 0.009, 0.0085, 0.0095], 1000);
        // Skew must push reservation price DOWN when token-heavy
        assert!(plan_stressed.reservation_price_hive < plan_calm.reservation_price_hive);
        // Dynamic spread must widen well above 100 bps under vol + velocity
        assert!(plan_stressed.effective_min_spread_bps > 200);
        assert!(!plan_stressed.circuit_breaker_active);

        // Exceed 50 HIVE 15m circuit breaker => bid rungs must pause immediately!
        let dumped = TokenMarketState {
            recent_flows: vec![FlowSample {
                ts_unix: 990,
                is_sell_into_bot: true,
                hive_raw: 55_000,
            }],
            ..stressed
        };
        let plan_dumped = build_market_ladder(&cfg, &dumped, 3, 10_000_000, &[0.01], 1000);
        assert!(plan_dumped.circuit_breaker_active);
        assert!(plan_dumped.bid_rungs.is_empty());
        // Ask ladder still stays active so buyers can replenish our HIVE!
        assert!(!plan_dumped.ask_rungs.is_empty());
    }

    #[test]
    fn combined_bid_sweep_walks_ten_rungs_in_exact_u256() {
        let cfg = test_cfg();
        let st = TokenMarketState {
            fair_price_hive: 0.01,
            net_hive_spent_raw: 0,
            circuit_breaker_until_unix: 0,
            recent_flows: vec![],
        };
        let plan = build_market_ladder(&cfg, &st, 3, 10_000_000, &[0.01], 1000);
        // Sweep 1,500 TOK across the top rungs
        let m = quote_combined_bids("mm1", "HONEYPOT", 1_500_000, &plan.bid_rungs, 50_000, 100)
            .expect("ladder covers 1500 TOK");
        assert!(m.used_strategy_ladder);
        assert_eq!(m.quote.source, "ladder_mm");
        let out: u128 = m.quote.hive_out_raw.parse().unwrap();
        assert!(out > 13_000 && out < 15_000); // ~14.x HIVE after rung spreads
    }
}
