use std::cmp::Ordering;

use hivedex_engine::state::{OrderRecord, TokenRecord};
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

/// Auto-liquidity configuration for Fair-Launch tokens whose curve HIVE routes to this MM account.
#[derive(Debug, Clone, Copy)]
pub struct FairLaunchStrategyParams {
    /// Share of raised curve HIVE recycled into mirrored Green Bids (e.g. `8500` = 85%; 15% permanent protocol margin).
    pub bid_ratio_bps: u16,
    /// Spread discount below each sold rung's curve price (e.g. `1000` = 10% below curve).
    pub bid_discount_bps: u16,
}

impl Default for FairLaunchStrategyParams {
    fn default() -> Self {
        Self {
            bid_ratio_bps: 8_500,
            bid_discount_bps: 1_000,
        }
    }
}

/// Hard solvency ceiling in raw HIVE for a Fair-Launch token:
/// `floor(hive_raised * bid_ratio_bps / 10_000) + floor(ask_hive_received * 95%)`.
/// Guarantees that even under a 100% bank-run selloff, the MM account remains strictly HIVE-positive.
pub fn compute_fair_launch_budget_raw(
    hive_raised_raw: u128,
    ask_hive_received_raw: u128,
    bid_ratio_bps: u16,
) -> u128 {
    let ratio = (bid_ratio_bps.clamp(1_000, 9_500)) as u128;
    let curve_part = hive_raised_raw.saturating_mul(ratio) / 10_000;
    let ask_part = ask_hive_received_raw.saturating_mul(9_500) / 10_000;
    curve_part.saturating_add(ask_part)
}

/// Build a mathematically solvent, bottom-up Curve-Mirrored Green Bid Ladder (plus repurchased-token
/// Ask Ladder) for an auto-discovered Fair-Launch token.
///
/// Bottom-up allocation guarantees path-consistency: when traders sell into top bids, `remaining_hive`
/// drops and top bids disappear naturally rather than refilling above the remaining HIVE reserve.
pub fn build_fair_launch_ladder(
    token: &TokenRecord,
    curve_orders: &[OrderRecord],
    st: &TokenMarketState,
    liquid_tokens_raw: u128,
    params: &FairLaunchStrategyParams,
    now_unix: u64,
) -> Option<(LadderPlan, u128)> {
    let fl = token.fair_launch.as_ref()?;
    if fl.hive_raised == 0 {
        return None;
    }

    let ratio_bps = params.bid_ratio_bps.clamp(1_000, 9_500);
    let base_discount_bps = params.bid_discount_bps.clamp(100, 3_000);
    let total_budget_raw =
        compute_fair_launch_budget_raw(fl.hive_raised, st.ask_hive_received_raw, ratio_bps);
    let remaining_hive_raw = total_budget_raw.saturating_sub(st.net_hive_spent_raw);

    let tok_scale = 10f64.powi(token.precision as i32);

    // Sort curve orders ascending by rung index (0 = cheapest, N-1 = highest)
    let mut sorted_rungs: Vec<&OrderRecord> = curve_orders
        .iter()
        .filter(|o| o.is_launch_curve && o.token == token.symbol)
        .collect();
    sorted_rungs.sort_by_key(|o| o.curve_rung.unwrap_or(u8::MAX));

    let velocity_sell_15m_hive_raw = rolling_sell_flow_hive(&st.recent_flows, now_unix, 900);
    let cb_limit = (total_budget_raw / 2).max(5_000); // 50% of token budget or 5.000 HIVE min
    let circuit_breaker_active = st.circuit_breaker_until_unix > now_unix
        || (total_budget_raw >= 10_000 && velocity_sell_15m_hive_raw >= cb_limit);

    let vel_ratio = if total_budget_raw > 0 {
        ((velocity_sell_15m_hive_raw as f64) / (total_budget_raw as f64)).min(1.0)
    } else {
        0.0
    };
    let effective_discount_bps = (base_discount_bps as f64 + vel_ratio * 500.0)
        .round()
        .clamp(base_discount_bps as f64, 3_500.0) as u16;

    // Inspect each rung bottom-up to gather sold amounts and prices
    struct SoldRungInfo {
        rung_idx: u8,
        curve_price_hive: f64,
        bid_cap_hive_raw: u128,
    }
    let mut sold_rungs = Vec::new();
    let mut highest_sold_price_hive = 0.0f64;
    let mut next_unsold_price_hive: Option<f64> = None;

    for ord in &sorted_rungs {
        if ord.sell_total == 0 {
            continue;
        }
        let rung_price = ((ord.want_hive as f64) / 1_000.0) / ((ord.sell_total as f64) / tok_scale);
        if !rung_price.is_finite() || rung_price <= 0.0 {
            continue;
        }
        let sold_tok = ord
            .sell_total
            .saturating_sub(ord.sell_available)
            .saturating_sub(ord.sell_claimed);
        if sold_tok == 0 {
            if next_unsold_price_hive.is_none() {
                next_unsold_price_hive = Some(rung_price);
            }
            continue;
        }
        highest_sold_price_hive = rung_price;
        if ord.sell_available > 0 && next_unsold_price_hive.is_none() {
            next_unsold_price_hive = Some(rung_price);
        }
        let raised_u256 = (U256::from(sold_tok) * U256::from(ord.want_hive)) / U256::from(ord.sell_total);
        let raised_r = u128::try_from(raised_u256).unwrap_or(0);
        let cap_r = raised_r.saturating_mul(ratio_bps as u128) / 10_000;
        if cap_r >= MIN_INTENT_HIVE_RAW {
            sold_rungs.push(SoldRungInfo {
                rung_idx: ord.curve_rung.unwrap_or(0),
                curve_price_hive: rung_price,
                bid_cap_hive_raw: cap_r,
            });
        }
    }

    let fair_price = if highest_sold_price_hive > 0.0 {
        highest_sold_price_hive
    } else {
        st.fair_price_hive.max(1e-9)
    };

    // Bottom-up allocation from rung 0 -> top sold rung (path-consistent anti-drain!)
    let mut bid_rungs = Vec::new();
    let mut top_bid_price = 0.0f64;
    if !circuit_breaker_active && remaining_hive_raw >= MIN_INTENT_HIVE_RAW {
        let mut avail_hive = remaining_hive_raw;
        for info in &sold_rungs {
            if avail_hive < MIN_INTENT_HIVE_RAW {
                break;
            }
            let alloc_hive = avail_hive.min(info.bid_cap_hive_raw);
            if alloc_hive < MIN_INTENT_HIVE_RAW {
                continue;
            }
            let bid_price =
                info.curve_price_hive * (1.0 - (effective_discount_bps as f64) / 10_000.0);
            if bid_price <= 0.0 || !bid_price.is_finite() {
                continue;
            }
            let rung_tokens_raw = (((alloc_hive as f64 / 1_000.0) / bid_price) * tok_scale).ceil() as u128;
            if rung_tokens_raw == 0 {
                continue;
            }
            avail_hive = avail_hive.saturating_sub(alloc_hive);
            top_bid_price = bid_price;
            bid_rungs.push(LimitBidRecord {
                bid_id: STRATEGY_BID_ID_BASE + (info.rung_idx as u64),
                token: token.symbol.clone(),
                token_precision: token.precision,
                total_tokens_raw: rung_tokens_raw,
                remaining_tokens_raw: rung_tokens_raw,
                total_hive_raw: alloc_hive,
                remaining_hive_raw: alloc_hive,
                created_at_unix: now_unix,
                expires_at_unix: now_unix + 300,
            });
        }
        // Display highest price bid first
        bid_rungs.reverse();
    }

    // Build gentle Ask Ladder for any tokens repurchased via bids (recycles HIVE back into bids!)
    let mut ask_rungs = Vec::new();
    if liquid_tokens_raw > 0 && fair_price > 0.0 {
        let ask_anchor = if top_bid_price > 0.0 {
            (top_bid_price * 1.05).max(fair_price * 0.96)
        } else {
            fair_price * 0.98
        };
        let ask_ceiling = next_unsold_price_hive
            .map(|p| (p * 0.995).max(ask_anchor * 1.02))
            .unwrap_or(ask_anchor * 1.20);
        let levels = 5usize;
        let weights = progressive_rung_weights(levels, 0.8);
        let mut allocated_tok: u128 = 0;

        for (i, &w) in weights.iter().enumerate() {
            let avail_tok = liquid_tokens_raw.saturating_sub(allocated_tok);
            if avail_tok == 0 {
                break;
            }
            let t = if levels > 1 {
                (i as f64) / ((levels - 1) as f64)
            } else {
                0.0
            };
            let ask_price = ask_anchor + (ask_ceiling - ask_anchor) * t;
            if !ask_price.is_finite() || ask_price <= 0.0 {
                continue;
            }
            let min_tok_for_1_hive =
                (((DEFAULT_MIN_FILL_HIVE as f64) / 1_000.0) / ask_price * tok_scale).ceil() as u128;
            let raw_tok = (((liquid_tokens_raw as f64) * w).floor() as u128).max(min_tok_for_1_hive);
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
                offset_bps: (((ask_price / fair_price - 1.0).max(0.0)) * 10_000.0).round() as u16,
                price_hive: ask_price,
                sell_tokens_raw: rung_tok,
                want_hive_raw,
            });
        }
    }

    let tok_val_hive = ((liquid_tokens_raw as f64) / tok_scale) * fair_price;
    let rem_hive_f = (remaining_hive_raw as f64) / 1_000.0;
    let inv_ratio = if tok_val_hive + rem_hive_f > 0.0 {
        (tok_val_hive / (tok_val_hive + rem_hive_f)).clamp(0.0, 1.0)
    } else {
        0.0
    };

    Some((
        LadderPlan {
            fair_price_hive: fair_price,
            reservation_price_hive: if top_bid_price > 0.0 {
                top_bid_price
            } else {
                fair_price
            },
            inventory_ratio: inv_ratio,
            skew_bps: 0.0,
            realized_vol_bps: 0.0,
            velocity_sell_15m_hive_raw,
            effective_min_spread_bps: effective_discount_bps,
            circuit_breaker_active,
            bid_rungs,
            ask_rungs,
        },
        total_budget_raw,
    ))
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
            symbol: "JIMMY".into(),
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
            ask_hive_received_raw: 0,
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
            ask_hive_received_raw: 0,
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
            ask_hive_received_raw: 0,
            circuit_breaker_until_unix: 0,
            recent_flows: vec![],
        };
        let plan = build_market_ladder(&cfg, &st, 3, 10_000_000, &[0.01], 1000);
        // Sweep 1,500 TOK across the top rungs
        let m = quote_combined_bids("mm1", "JIMMY", 1_500_000, &plan.bid_rungs, 50_000, 100)
            .expect("ladder covers 1500 TOK");
        assert!(m.used_strategy_ladder);
        assert_eq!(m.quote.source, "ladder_mm");
        let out: u128 = m.quote.hive_out_raw.parse().unwrap();
        assert!(out > 13_000 && out < 15_000); // ~14.x HIVE after rung spreads
    }

    #[test]
    fn fair_launch_bottom_up_bids_are_path_consistent_and_strictly_solvent() {
        use hivedex_engine::state::{FairLaunchState, OrderStatus};
        use hivedex_protocol::{CurveShape, TokenMetadata};

        // 3 sold rungs: 100 HIVE @ 0.01, 150 HIVE @ 0.015, 200 HIVE @ 0.02 (total raised = 450 HIVE)
        let tok = TokenRecord {
            symbol: "JIMMY".into(),
            issuer: "alice".into(),
            precision: 3,
            max_supply: 50_000_000,
            supply: 50_000_000,
            mintable: false,
            unstake_cooldown_blocks: 0,
            created_block: 100,
            last_meta_block: 100,
            metadata: TokenMetadata::default(),
            fair_launch: Some(FairLaunchState {
                proceeds_to: "hive-swap.com".into(),
                rungs: 5,
                curve_shape: CurveShape::Linear,
                first_rung_hive: 100_000,
                last_rung_hive: 300_000,
                creator_alloc: 0,
                curve_supply: 50_000_000,
                curve_sold: 30_000_000,
                total_target_hive: 1_000_000,
                hive_raised: 450_000,
                first_order_id: 1,
                last_order_id: 5,
            }),
        };
        let mk_ord = |oid: u64, rung: u8, want_hive: u128, sold: bool| OrderRecord {
            order_id: oid,
            seller: "hive-swap.com".into(),
            token: "JIMMY".into(),
            sell_total: 10_000_000, // 10,000 TOK per rung
            sell_available: if sold { 0 } else { 10_000_000 },
            sell_claimed: 0,
            want_hive,
            min_fill_hive: 1_000,
            created_block: 100,
            expiry_block: 0,
            status: if sold { OrderStatus::Filled } else { OrderStatus::Open },
            is_launch_curve: true,
            curve_rung: Some(rung),
        };
        let orders = vec![
            mk_ord(1, 0, 100_000, true),
            mk_ord(2, 1, 150_000, true),
            mk_ord(3, 2, 200_000, true),
            mk_ord(4, 3, 250_000, false),
            mk_ord(5, 4, 300_000, false),
        ];

        let params = FairLaunchStrategyParams {
            bid_ratio_bps: 8_500,    // 85% -> 382.500 HIVE hard solvency ceiling
            bid_discount_bps: 1_000, // 10% below each sold rung
        };
        let st_fresh = TokenMarketState {
            fair_price_hive: 0.02,
            net_hive_spent_raw: 0,
            ask_hive_received_raw: 0,
            circuit_breaker_until_unix: 0,
            recent_flows: vec![],
        };
        let (plan0, budget0) =
            build_fair_launch_ladder(&tok, &orders, &st_fresh, 0, &params, 1000).unwrap();
        assert_eq!(budget0, 382_500); // 85% of 450 HIVE
        assert_eq!(plan0.bid_rungs.len(), 3);
        // Total HIVE across all bids NEVER exceeds 85% of raised HIVE (strictly solvent in 100% bank run!)
        let total_bid_hive: u128 = plan0.bid_rungs.iter().map(|b| b.remaining_hive_raw).sum();
        assert_eq!(total_bid_hive, 382_500);
        assert!(total_bid_hive < 450_000);
        // Top bid is 90% of rung 2 (0.02 * 0.90 = 0.018)
        assert!((limit_bid_unit_price_hive(&plan0.bid_rungs[0]) - 0.018).abs() < 1e-4);

        // Simulate whale dumping 170.000 HIVE into rung 2's bid!
        // Remaining reserve = 382.5 - 170 = 212.5 HIVE => bottom-up allocation MUST drop rung 2 bid completely
        // and leave only rung 1 (0.0135) and rung 0 (0.009)!
        let st_after_dump = TokenMarketState {
            fair_price_hive: 0.018,
            net_hive_spent_raw: 170_000,
            ask_hive_received_raw: 0,
            circuit_breaker_until_unix: 0,
            recent_flows: vec![],
        };
        let (plan1, _) =
            build_fair_launch_ladder(&tok, &orders, &st_after_dump, 9_444_444, &params, 1000)
                .unwrap();
        assert_eq!(plan1.bid_rungs.len(), 2);
        assert!((limit_bid_unit_price_hive(&plan1.bid_rungs[0]) - 0.0135).abs() < 1e-4);
        assert!((limit_bid_unit_price_hive(&plan1.bid_rungs[1]) - 0.009).abs() < 1e-4);
        let rem_bid_hive: u128 = plan1.bid_rungs.iter().map(|b| b.remaining_hive_raw).sum();
        assert_eq!(rem_bid_hive, 212_500);
        // Repurchased tokens automatically populate a recycling Ask ladder!
        assert!(!plan1.ask_rungs.is_empty());
    }
}
