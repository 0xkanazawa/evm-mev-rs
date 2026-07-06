//! `computeSwapStep` and the exact-input swap loop that crosses initialized
//! ticks, ported from Uniswap V3 `SwapMath` + the core `swap` loop.

use std::collections::BTreeMap;

use alloy_primitives::{uint, U256};

use super::full_math::{mul_div, mul_div_rounding_up};
use super::sqrt_price_math::{get_amount0_delta, get_amount1_delta, next_sqrt_price_from_input};
use super::tick_math::{get_sqrt_ratio_at_tick, MAX_SQRT_RATIO, MIN_SQRT_RATIO};

const PIPS: U256 = uint!(1000000_U256);

/// `liquidity + delta` with sign, saturating (LiquidityMath.addDelta).
#[inline]
fn add_delta(liquidity: u128, delta: i128) -> u128 {
    if delta < 0 {
        liquidity.saturating_sub(delta.unsigned_abs())
    } else {
        liquidity.saturating_add(delta as u128)
    }
}

/// One swap step within `[sqrt_current, sqrt_target]`. Exact-input only.
/// Returns `(sqrt_next, amount_in, amount_out, fee_amount)`.
fn compute_swap_step(
    sqrt_current: U256,
    sqrt_target: U256,
    liquidity: u128,
    amount_remaining: U256,
    fee_pips: u32,
) -> (U256, U256, U256, U256) {
    let zero_for_one = sqrt_current >= sqrt_target;
    let fee_complement = PIPS - U256::from(fee_pips);
    let amount_remaining_less_fee =
        mul_div(amount_remaining, fee_complement, PIPS).unwrap_or(U256::ZERO);

    // Input needed to reach the target price.
    let amount_in_to_target = if zero_for_one {
        get_amount0_delta(sqrt_target, sqrt_current, liquidity, true)
    } else {
        get_amount1_delta(sqrt_current, sqrt_target, liquidity, true)
    }
    .unwrap_or(U256::ZERO);

    let sqrt_next = if amount_remaining_less_fee >= amount_in_to_target {
        sqrt_target
    } else {
        next_sqrt_price_from_input(sqrt_current, liquidity, amount_remaining_less_fee, zero_for_one)
    };

    let reached_target = sqrt_next == sqrt_target;

    let (amount_in, amount_out) = if zero_for_one {
        let ain = if reached_target {
            amount_in_to_target
        } else {
            get_amount0_delta(sqrt_next, sqrt_current, liquidity, true).unwrap_or(U256::ZERO)
        };
        let aout = get_amount1_delta(sqrt_next, sqrt_current, liquidity, false).unwrap_or(U256::ZERO);
        (ain, aout)
    } else {
        let ain = if reached_target {
            amount_in_to_target
        } else {
            get_amount1_delta(sqrt_current, sqrt_next, liquidity, true).unwrap_or(U256::ZERO)
        };
        let aout = get_amount0_delta(sqrt_current, sqrt_next, liquidity, false).unwrap_or(U256::ZERO);
        (ain, aout)
    };

    let fee_amount = if !reached_target {
        // The whole remaining input (minus what became amount_in) is the fee.
        amount_remaining.saturating_sub(amount_in)
    } else {
        mul_div_rounding_up(amount_in, U256::from(fee_pips), fee_complement).unwrap_or(U256::ZERO)
    };

    (sqrt_next, amount_in, amount_out, fee_amount)
}

/// Next initialized tick in the swap direction, from the resident tick map.
fn next_initialized_tick(
    ticks: &BTreeMap<i32, i128>,
    tick: i32,
    zero_for_one: bool,
) -> Option<i32> {
    if zero_for_one {
        // Largest initialized tick <= current.
        ticks.range(..=tick).next_back().map(|(&k, _)| k)
    } else {
        // Smallest initialized tick > current.
        ticks.range(tick.saturating_add(1)..).next().map(|(&k, _)| k)
    }
}

/// Exact-input V3 quote across tick-crossings. `ticks` maps each initialized
/// tick to its `liquidityNet`. Returns the output amount, or `None` if pricing
/// can't proceed (e.g. missing tick data before the input is consumed leaves a
/// best-effort partial — here we return what was accumulated).
#[allow(clippy::too_many_arguments)]
pub fn get_amount_out(
    sqrt_price_x96: U256,
    liquidity: u128,
    tick: i32,
    fee_pips: u32,
    ticks: &BTreeMap<i32, i128>,
    amount_in: U256,
    zero_for_one: bool,
) -> Option<U256> {
    if amount_in.is_zero() {
        return Some(U256::ZERO);
    }
    let sqrt_limit = if zero_for_one {
        MIN_SQRT_RATIO + U256::from(1u64)
    } else {
        MAX_SQRT_RATIO - U256::from(1u64)
    };

    let mut amount_remaining = amount_in;
    let mut amount_out = U256::ZERO;
    let mut sqrt_price = sqrt_price_x96;
    let mut liquidity = liquidity;
    let mut tick = tick;

    let mut guard = 0u32;
    while amount_remaining > U256::ZERO && sqrt_price != sqrt_limit {
        guard += 1;
        if guard > 10_000 {
            break;
        }

        let next_tick = match next_initialized_tick(ticks, tick, zero_for_one) {
            Some(t) => t,
            None => break, // ran out of tick data
        };
        let sqrt_next_tick = get_sqrt_ratio_at_tick(next_tick)?;
        let sqrt_target = if zero_for_one {
            sqrt_next_tick.max(sqrt_limit)
        } else {
            sqrt_next_tick.min(sqrt_limit)
        };

        let (next_price, ain, aout, fee) =
            compute_swap_step(sqrt_price, sqrt_target, liquidity, amount_remaining, fee_pips);
        sqrt_price = next_price;
        amount_remaining = amount_remaining.saturating_sub(ain.saturating_add(fee));
        amount_out = amount_out.saturating_add(aout);

        if sqrt_price == sqrt_next_tick {
            // Crossed the tick: adjust active liquidity by liquidityNet.
            if let Some(&lnet) = ticks.get(&next_tick) {
                let delta = if zero_for_one { -lnet } else { lnet };
                liquidity = add_delta(liquidity, delta);
            }
            tick = if zero_for_one { next_tick - 1 } else { next_tick };
        } else {
            // Partial fill inside the current range; input is consumed.
            break;
        }
    }

    Some(amount_out)
}
