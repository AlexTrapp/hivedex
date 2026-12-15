//! Pure `U256` fixed-point orderbook and intent arithmetic.
//! Zero floating point, zero panics.

use ruint::aliases::U256;

use crate::constants::{
    BPS_DENOM, CLAIM_BURN_BPS, DEFAULT_MIN_FILL_HIVE, FAIR_LAUNCH_MAX_PRICE_MULTIPLE,
    FAIR_LAUNCH_MAX_RUNG_HIVE_RAW, MAX_FAIR_LAUNCH_RUNGS, MIN_CLAIM_BURN_RAW,
    MIN_FAIR_LAUNCH_RUNGS,
};
use crate::ops::{CurveShape, FairLaunchConfig};
use crate::types::ProtocolError;

#[inline]
fn to_u256(v: u128) -> U256 {
    U256::from(v)
}

#[inline]
fn try_to_u128(v: U256) -> Result<u128, ProtocolError> {
    u128::try_from(v).map_err(|_| ProtocolError::Overflow)
}

/// Floor division `floor(num / den)`.
pub fn floor_div(num: U256, den: U256) -> Result<U256, ProtocolError> {
    if den.is_zero() {
        return Err(ProtocolError::DivisionByZero);
    }
    Ok(num / den)
}

/// Ceiling division `ceil(num / den)`.
pub fn ceil_div(num: U256, den: U256) -> Result<U256, ProtocolError> {
    if den.is_zero() {
        return Err(ProtocolError::DivisionByZero);
    }
    if num.is_zero() {
        return Ok(U256::ZERO);
    }
    let q = num / den;
    let r = num % den;
    if r.is_zero() {
        Ok(q)
    } else {
        q.checked_add(U256::from(1u8)).ok_or(ProtocolError::Overflow)
    }
}

pub fn compute_bps_floor(amount: u128, bps: u16) -> Result<u128, ProtocolError> {
    let num = to_u256(amount)
        .checked_mul(U256::from(bps))
        .ok_or(ProtocolError::Overflow)?;
    try_to_u128(floor_div(num, to_u256(BPS_DENOM))?)
}

pub fn compute_bps_ceil(amount: u128, bps: u16) -> Result<u128, ProtocolError> {
    let num = to_u256(amount)
        .checked_mul(U256::from(bps))
        .ok_or(ProtocolError::Overflow)?;
    try_to_u128(ceil_div(num, to_u256(BPS_DENOM))?)
}

/// Computes exact proportional L2 tokens reserved for a given L1 HIVE claim payment.
pub fn compute_order_token_amount(
    hive_amount: u128,
    order_sell_total: u128,
    order_want_hive: u128,
) -> Result<u128, ProtocolError> {
    if hive_amount == 0 || order_sell_total == 0 {
        return Err(ProtocolError::ZeroAmount);
    }
    if order_want_hive == 0 {
        return Err(ProtocolError::DivisionByZero);
    }
    let num = to_u256(hive_amount)
        .checked_mul(to_u256(order_sell_total))
        .ok_or(ProtocolError::Overflow)?;
    try_to_u128(floor_div(num, to_u256(order_want_hive))?)
}

/// Anti-griefing L1 claim-lock fee: `max(0.010 HIVE, ceil(hive_amount * 10 / 10_000))`.
pub fn required_claim_burn(hive_amount: u128) -> Result<u128, ProtocolError> {
    if hive_amount == 0 {
        return Err(ProtocolError::ZeroAmount);
    }
    let scaled = compute_bps_ceil(hive_amount, CLAIM_BURN_BPS)?;
    Ok(scaled.max(MIN_CLAIM_BURN_RAW))
}

/// Deterministically compute `(sell_tokens_raw, want_hive_raw)` for each Fair-Launch bonding curve rung.
/// Uses pure integer `U256` math (zero floating point) so all HiveDEX nodes reach identical consensus state.
pub fn compute_fair_launch_rungs(
    curve_supply: u128,
    cfg: &FairLaunchConfig,
) -> Result<Vec<(u128, u128)>, ProtocolError> {
    if !(MIN_FAIR_LAUNCH_RUNGS..=MAX_FAIR_LAUNCH_RUNGS).contains(&cfg.rungs) {
        return Err(ProtocolError::InvalidPayload(
            "fair_launch.rungs must be between 5 and 20",
        ));
    }
    let n_rungs = cfg.rungs as u128;
    if curve_supply < n_rungs {
        return Err(ProtocolError::InvalidPayload(
            "curve_supply must be at least equal to fair_launch.rungs",
        ));
    }
    if cfg.first_rung_hive < DEFAULT_MIN_FILL_HIVE {
        return Err(ProtocolError::InvalidPayload(
            "fair_launch.first_rung_hive must be >= 1.000 HIVE (1000 raw)",
        ));
    }
    if cfg.last_rung_hive < cfg.first_rung_hive {
        return Err(ProtocolError::InvalidPayload(
            "fair_launch.last_rung_hive must be >= first_rung_hive",
        ));
    }
    if cfg.last_rung_hive > FAIR_LAUNCH_MAX_RUNG_HIVE_RAW {
        return Err(ProtocolError::InvalidPayload(
            "fair_launch.last_rung_hive exceeds 10,000,000 HIVE per-rung ceiling",
        ));
    }
    let max_allowed_last = cfg
        .first_rung_hive
        .saturating_mul(FAIR_LAUNCH_MAX_PRICE_MULTIPLE);
    if cfg.last_rung_hive > max_allowed_last {
        return Err(ProtocolError::InvalidPayload(
            "fair_launch price multiple cannot exceed 1000x",
        ));
    }

    let base_tokens = curve_supply / n_rungs;
    let rem_tokens = curve_supply % n_rungs;
    let delta = cfg.last_rung_hive - cfg.first_rung_hive;
    let denom = n_rungs - 1; // >= 4 since rungs >= 5
    let denom_sq = denom * denom;

    let mut out = Vec::with_capacity(cfg.rungs as usize);
    for idx in 0..cfg.rungs {
        let i = idx as u128;
        let rung_tokens = if idx == cfg.rungs - 1 {
            base_tokens
                .checked_add(rem_tokens)
                .ok_or(ProtocolError::Overflow)?
        } else {
            base_tokens
        };

        let step = match cfg.curve_shape {
            CurveShape::Linear => {
                let num = to_u256(delta)
                    .checked_mul(to_u256(i))
                    .ok_or(ProtocolError::Overflow)?;
                try_to_u128(floor_div(num, to_u256(denom))?)?
            }
            CurveShape::Convex => {
                let num = to_u256(delta)
                    .checked_mul(to_u256(i * i))
                    .ok_or(ProtocolError::Overflow)?;
                try_to_u128(floor_div(num, to_u256(denom_sq))?)?
            }
        };

        let want_hive = cfg
            .first_rung_hive
            .checked_add(step)
            .ok_or(ProtocolError::Overflow)?;
        out.push((rung_tokens, want_hive));
    }

    Ok(out)
}
