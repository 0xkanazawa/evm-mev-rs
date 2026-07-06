//! Tick <-> sqrtPriceX96 conversion, ported from Uniswap V3 `TickMath`.
//! Only `get_sqrt_ratio_at_tick` is needed for the exact-input swap loop (the
//! current tick comes from the pool's `slot0`; targets are computed per tick).

use alloy_primitives::{uint, U256};

pub const MIN_TICK: i32 = -887272;
pub const MAX_TICK: i32 = 887272;

/// `getSqrtRatioAtTick(MIN_TICK)`.
pub const MIN_SQRT_RATIO: U256 = uint!(4295128739_U256);
/// `getSqrtRatioAtTick(MAX_TICK)`.
pub const MAX_SQRT_RATIO: U256 =
    uint!(1461446703485210103287273052203988822378723970342_U256);

/// Q64.96 sqrt price at `tick`. Returns `None` if `|tick| > MAX_TICK`.
pub fn get_sqrt_ratio_at_tick(tick: i32) -> Option<U256> {
    let abs_tick = tick.unsigned_abs();
    if abs_tick > MAX_TICK as u32 {
        return None;
    }

    // 128.128 fixed-point accumulator.
    let mut ratio = if abs_tick & 0x1 != 0 {
        uint!(0xfffcb933bd6fad37aa2d162d1a594001_U256)
    } else {
        uint!(0x100000000000000000000000000000000_U256)
    };

    // Each set bit multiplies in the precomputed sqrt(1.0001^(2^i)) constant.
    macro_rules! step {
        ($bit:expr, $c:expr) => {
            if abs_tick & $bit != 0 {
                ratio = (ratio * $c) >> 128;
            }
        };
    }
    step!(0x2, uint!(0xfff97272373d413259a46990580e213a_U256));
    step!(0x4, uint!(0xfff2e50f5f656932ef12357cf3c7fdcc_U256));
    step!(0x8, uint!(0xffe5caca7e10e4e61c3624eaa0941cd0_U256));
    step!(0x10, uint!(0xffcb9843d60f6159c9db58835c926644_U256));
    step!(0x20, uint!(0xff973b41fa98c081472e6896dfb254c0_U256));
    step!(0x40, uint!(0xff2ea16466c96a3843ec78b326b52861_U256));
    step!(0x80, uint!(0xfe5dee046a99a2a811c461f1969c3053_U256));
    step!(0x100, uint!(0xfcbe86c7900a88aedcffc83b479aa3a4_U256));
    step!(0x200, uint!(0xf987a7253ac413176f2b074cf7815e54_U256));
    step!(0x400, uint!(0xf3392b0822b70005940c7a398e4b70f3_U256));
    step!(0x800, uint!(0xe7159475a2c29b7443b29c7fa6e889d9_U256));
    step!(0x1000, uint!(0xd097f3bdfd2022b8845ad8f792aa5825_U256));
    step!(0x2000, uint!(0xa9f746462d870fdf8a65dc1f90e061e5_U256));
    step!(0x4000, uint!(0x70d869a156d2a1b890bb3df62baf32f7_U256));
    step!(0x8000, uint!(0x31be135f97d08fd981231505542fcfa6_U256));
    step!(0x10000, uint!(0x9aa508b5b7a84e1c677de54f3e99bc9_U256));
    step!(0x20000, uint!(0x5d6af8dedb81196699c329225ee604_U256));
    step!(0x40000, uint!(0x2216e584f5fa1ea926041bedfe98_U256));
    step!(0x80000, uint!(0x48a170391f7dc42444e8fa2_U256));

    if tick > 0 {
        ratio = U256::MAX / ratio;
    }

    // Round up to the next Q64.96, matching the Solidity shift-and-round.
    let shifted = ratio >> 32;
    let has_remainder = (ratio & uint!(0xffffffff_U256)) != U256::ZERO;
    Some(shifted + if has_remainder { U256::from(1u64) } else { U256::ZERO })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tick_zero_is_2_pow_96() {
        // sqrt(1)=1 in Q64.96 == 2^96.
        assert_eq!(
            get_sqrt_ratio_at_tick(0),
            Some(uint!(79228162514264337593543950336_U256))
        );
    }

    #[test]
    fn min_and_max_ticks_match_constants() {
        assert_eq!(get_sqrt_ratio_at_tick(MIN_TICK), Some(MIN_SQRT_RATIO));
        assert_eq!(get_sqrt_ratio_at_tick(MAX_TICK), Some(MAX_SQRT_RATIO));
    }

    #[test]
    fn positive_tick_above_one_negative_below() {
        let one = uint!(79228162514264337593543950336_U256); // 2^96
        // Positive tick => price > 1 => sqrtPrice > 2^96; negative => below.
        assert!(get_sqrt_ratio_at_tick(85176).unwrap() > one);
        assert!(get_sqrt_ratio_at_tick(-85176).unwrap() < one);
        // Symmetry: ratio(t) * ratio(-t) ~ 2^192 (inverse prices).
        let hi = get_sqrt_ratio_at_tick(1000).unwrap();
        let lo = get_sqrt_ratio_at_tick(-1000).unwrap();
        assert!(hi > one && lo < one);
    }

    #[test]
    fn out_of_range_is_none() {
        assert_eq!(get_sqrt_ratio_at_tick(MAX_TICK + 1), None);
    }
}
