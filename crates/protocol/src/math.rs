//! Pure `U256` fixed-point orderbook and intent arithmetic.
//! Zero floating point, zero panics.

use ruint::aliases::U256;

use crate::constants::{BPS_DENOM, CLAIM_BURN_BPS, MIN_CLAIM_BURN_RAW};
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
