//! Pure `U256` fixed-point AMM and orderbook arithmetic.
//! Zero floating point, zero panics, strictly rounding in favor of pool invariants.

use ruint::aliases::U256;

use crate::constants::{BPS_DENOM, CLAIM_BURN_BPS, MINIMUM_LIQUIDITY, MIN_CLAIM_BURN_RAW};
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

/// Exact integer square root `floor(sqrt(n))` using Newton's method on `U256`.
pub fn isqrt_u256(n: U256) -> U256 {
    if n <= U256::from(1u8) {
        return n;
    }
    // Initial overestimate: 2^ceil(bit_len / 2)
    let bits = n.bit_len();
    let mut x = U256::from(1u8) << bits.div_ceil(2);
    loop {
        let next = (x + (n / x)) >> 1;
        if next >= x {
            return x;
        }
        x = next;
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

/// Initial LP shares minted on `pool.create`: returns `(creator_shares, locked_shares)`.
pub fn compute_initial_lp(amount_a: u128, amount_b: u128) -> Result<(u128, u128), ProtocolError> {
    if amount_a == 0 || amount_b == 0 {
        return Err(ProtocolError::ZeroAmount);
    }
    let prod = to_u256(amount_a)
        .checked_mul(to_u256(amount_b))
        .ok_or(ProtocolError::Overflow)?;
    let root = try_to_u128(isqrt_u256(prod))?;
    if root <= MINIMUM_LIQUIDITY {
        return Err(ProtocolError::InsufficientLiquidity);
    }
    Ok((root - MINIMUM_LIQUIDITY, MINIMUM_LIQUIDITY))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AddLiquidityResult {
    pub used_a: u128,
    pub used_b: u128,
    pub lp_minted: u128,
}

/// Computes optimal `(used_a, used_b, lp_minted)` matching existing pool reserves.
pub fn compute_add_liquidity(
    reserve_a: u128,
    reserve_b: u128,
    total_lp: u128,
    amount_a_desired: u128,
    amount_b_desired: u128,
    min_a: u128,
    min_b: u128,
) -> Result<AddLiquidityResult, ProtocolError> {
    if reserve_a == 0 || reserve_b == 0 || total_lp == 0 {
        return Err(ProtocolError::InsufficientLiquidity);
    }
    if amount_a_desired == 0 || amount_b_desired == 0 {
        return Err(ProtocolError::ZeroAmount);
    }

    // Compare b_optimal in U256 before narrowing to u128 so skewed pools never spuriously overflow.
    let b_optimal_u256 = floor_div(
        to_u256(amount_a_desired) * to_u256(reserve_b),
        to_u256(reserve_a),
    )?;

    let (used_a, used_b) = if b_optimal_u256 <= to_u256(amount_b_desired) && !b_optimal_u256.is_zero() {
        (amount_a_desired, try_to_u128(b_optimal_u256)?)
    } else {
        let a_optimal_u256 = floor_div(
            to_u256(amount_b_desired) * to_u256(reserve_a),
            to_u256(reserve_b),
        )?;
        if a_optimal_u256 > to_u256(amount_a_desired) || a_optimal_u256.is_zero() {
            return Err(ProtocolError::InsufficientLiquidity);
        }
        (try_to_u128(a_optimal_u256)?, amount_b_desired)
    };

    if used_a < min_a || used_b < min_b {
        return Err(ProtocolError::InsufficientOutput);
    }

    let shares_a = floor_div(to_u256(used_a) * to_u256(total_lp), to_u256(reserve_a))?;
    let shares_b = floor_div(to_u256(used_b) * to_u256(total_lp), to_u256(reserve_b))?;
    let lp_minted = try_to_u128(shares_a.min(shares_b))?;
    if lp_minted == 0 {
        return Err(ProtocolError::InsufficientLiquidity);
    }

    Ok(AddLiquidityResult {
        used_a,
        used_b,
        lp_minted,
    })
}

/// Computes `(out_a, out_b)` when burning `lp_shares`.
pub fn compute_remove_liquidity(
    reserve_a: u128,
    reserve_b: u128,
    total_lp: u128,
    lp_shares: u128,
    min_a: u128,
    min_b: u128,
) -> Result<(u128, u128), ProtocolError> {
    if lp_shares == 0 {
        return Err(ProtocolError::ZeroAmount);
    }
    if lp_shares > total_lp || total_lp == 0 {
        return Err(ProtocolError::InsufficientLiquidity);
    }
    let out_a = try_to_u128(floor_div(
        to_u256(lp_shares) * to_u256(reserve_a),
        to_u256(total_lp),
    )?)?;
    let out_b = try_to_u128(floor_div(
        to_u256(lp_shares) * to_u256(reserve_b),
        to_u256(total_lp),
    )?)?;
    if out_a < min_a || out_b < min_b {
        return Err(ProtocolError::InsufficientOutput);
    }
    Ok((out_a, out_b))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwapHopResult {
    pub amount_out: u128,
    pub total_fee: u128,
    pub referrer_fee: u128,
    pub lp_fee: u128,
    pub new_reserve_in: u128,
    pub new_reserve_out: u128,
}

/// Exact single-hop constant-product swap with 50/50 LP/referrer fee split.
///
/// - `take_referrer_split`: true on hop 0 when `fee_to` is valid and `!= sender`.
/// - When `take_referrer_split` is false, 100% of `total_fee` remains in pool reserves for LPs.
pub fn compute_swap_hop(
    reserve_in: u128,
    reserve_out: u128,
    amount_in: u128,
    total_fee_bps: u16,
    take_referrer_split: bool,
) -> Result<SwapHopResult, ProtocolError> {
    if amount_in == 0 {
        return Err(ProtocolError::ZeroAmount);
    }
    if reserve_in == 0 || reserve_out == 0 {
        return Err(ProtocolError::InsufficientLiquidity);
    }

    let total_fee = compute_bps_ceil(amount_in, total_fee_bps)?;
    if total_fee >= amount_in {
        return Err(ProtocolError::InsufficientOutput);
    }
    let referrer_fee = if take_referrer_split {
        total_fee / 2
    } else {
        0
    };
    let lp_fee = total_fee - referrer_fee;

    let amount_quoted = amount_in - total_fee;
    let num = to_u256(reserve_out)
        .checked_mul(to_u256(amount_quoted))
        .ok_or(ProtocolError::Overflow)?;
    let den = to_u256(reserve_in)
        .checked_add(to_u256(amount_quoted))
        .ok_or(ProtocolError::Overflow)?;
    let amount_out = try_to_u128(floor_div(num, den)?)?;
    if amount_out == 0 || amount_out >= reserve_out {
        return Err(ProtocolError::InsufficientOutput);
    }

    // Reserve receives `amount_in - referrer_fee` (which equals `amount_quoted + lp_fee`).
    let new_reserve_in = reserve_in
        .checked_add(amount_in - referrer_fee)
        .ok_or(ProtocolError::Overflow)?;
    let new_reserve_out = reserve_out - amount_out;

    Ok(SwapHopResult {
        amount_out,
        total_fee,
        referrer_fee,
        lp_fee,
        new_reserve_in,
        new_reserve_out,
    })
}

/// Computes exact proportional L2 tokens reserved for a given L1 claim payment.
pub fn compute_order_token_amount(
    l1_amount: u128,
    order_sell_total: u128,
    order_want_total: u128,
) -> Result<u128, ProtocolError> {
    if l1_amount == 0 || order_sell_total == 0 {
        return Err(ProtocolError::ZeroAmount);
    }
    if order_want_total == 0 {
        return Err(ProtocolError::DivisionByZero);
    }
    let num = to_u256(l1_amount)
        .checked_mul(to_u256(order_sell_total))
        .ok_or(ProtocolError::Overflow)?;
    let tokens = try_to_u128(floor_div(num, to_u256(order_want_total))?)?;
    if tokens == 0 {
        return Err(ProtocolError::InsufficientOutput);
    }
    Ok(tokens)
}

/// Anti-griefing claim burn: `max(MIN_CLAIM_BURN_RAW, ceil(l1_amount * CLAIM_BURN_BPS / 10_000))`.
pub fn compute_required_claim_burn(l1_amount: u128) -> Result<u128, ProtocolError> {
    let scaled = compute_bps_ceil(l1_amount, CLAIM_BURN_BPS)?;
    Ok(scaled.max(MIN_CLAIM_BURN_RAW))
}
