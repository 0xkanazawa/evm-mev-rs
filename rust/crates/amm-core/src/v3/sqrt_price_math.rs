//! Q64.96 price/amount math, ported from Uniswap V3 `SqrtPriceMath`. Only the
//! add/exact-input paths are implemented (the swap loop is exact-input only).

use super::full_math::{mul_div, mul_div_rounding_up};
use alloy_primitives::{uint, U256};

/// 2^96.
const Q96: U256 = uint!(79228162514264337593543950336_U256);

#[inline]
fn div_rounding_up(a: U256, b: U256) -> U256 {
    a.div_ceil(b)
}

/// `getAmount0Delta`: token0 between two prices for a liquidity amount.
pub fn get_amount0_delta(
    sqrt_ratio_a: U256,
    sqrt_ratio_b: U256,
    liquidity: u128,
    round_up: bool,
) -> Option<U256> {
    let (a, b) = if sqrt_ratio_a > sqrt_ratio_b {
        (sqrt_ratio_b, sqrt_ratio_a)
    } else {
        (sqrt_ratio_a, sqrt_ratio_b)
    };
    if a.is_zero() {
        return None;
    }
    let numerator1 = U256::from(liquidity) << 96usize;
    let numerator2 = b - a;
    if round_up {
        let inner = mul_div_rounding_up(numerator1, numerator2, b)?;
        Some(div_rounding_up(inner, a))
    } else {
        Some(mul_div(numerator1, numerator2, b)? / a)
    }
}

/// `getAmount1Delta`: token1 between two prices for a liquidity amount.
pub fn get_amount1_delta(
    sqrt_ratio_a: U256,
    sqrt_ratio_b: U256,
    liquidity: u128,
    round_up: bool,
) -> Option<U256> {
    let (a, b) = if sqrt_ratio_a > sqrt_ratio_b {
        (sqrt_ratio_b, sqrt_ratio_a)
    } else {
        (sqrt_ratio_a, sqrt_ratio_b)
    };
    let l = U256::from(liquidity);
    if round_up {
        mul_div_rounding_up(l, b - a, Q96)
    } else {
        mul_div(l, b - a, Q96)
    }
}

/// `getNextSqrtPriceFromAmount0RoundingUp` for `add = true` (exact input).
fn next_sqrt_price_from_amount0(sqrt_p: U256, liquidity: u128, amount: U256) -> U256 {
    if amount.is_zero() {
        return sqrt_p;
    }
    let numerator1 = U256::from(liquidity) << 96usize;
    if let Some(product) = amount.checked_mul(sqrt_p) {
        if let Some(denominator) = numerator1.checked_add(product) {
            if denominator >= numerator1 {
                // guaranteed to fit and round up
                if let Some(v) = mul_div_rounding_up(numerator1, sqrt_p, denominator) {
                    return v;
                }
            }
        }
    }
    // Fallback avoids the multiplication overflow.
    div_rounding_up(numerator1, (numerator1 / sqrt_p) + amount)
}

/// `getNextSqrtPriceFromAmount1RoundingDown` for `add = true` (exact input).
fn next_sqrt_price_from_amount1(sqrt_p: U256, liquidity: u128, amount: U256) -> U256 {
    let quotient = mul_div(amount, Q96, U256::from(liquidity)).unwrap_or(U256::ZERO);
    sqrt_p + quotient
}

/// `getNextSqrtPriceFromInput`.
pub fn next_sqrt_price_from_input(
    sqrt_p: U256,
    liquidity: u128,
    amount_in: U256,
    zero_for_one: bool,
) -> U256 {
    if zero_for_one {
        next_sqrt_price_from_amount0(sqrt_p, liquidity, amount_in)
    } else {
        next_sqrt_price_from_amount1(sqrt_p, liquidity, amount_in)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::v3::tick_math::get_sqrt_ratio_at_tick;

    #[test]
    fn amount1_delta_full_range_unit_liquidity() {
        // Between tick 0 (2^96) and tick 1, amount1 delta for liquidity 1e18 > 0.
        let a = get_sqrt_ratio_at_tick(0).unwrap();
        let b = get_sqrt_ratio_at_tick(60).unwrap();
        let d = get_amount1_delta(a, b, 1_000_000_000_000_000_000u128, false).unwrap();
        assert!(d > U256::ZERO);
    }

    #[test]
    fn next_price_moves_down_for_zero_for_one() {
        let p = get_sqrt_ratio_at_tick(0).unwrap();
        let next = next_sqrt_price_from_input(p, 1_000_000_000_000_000_000u128, U256::from(1_000u64), true);
        assert!(next < p, "zeroForOne should lower the price");
    }

    #[test]
    fn next_price_moves_up_for_one_for_zero() {
        let p = get_sqrt_ratio_at_tick(0).unwrap();
        let next = next_sqrt_price_from_input(p, 1_000_000_000_000_000_000u128, U256::from(1_000u64), false);
        assert!(next > p, "oneForZero should raise the price");
    }
}
