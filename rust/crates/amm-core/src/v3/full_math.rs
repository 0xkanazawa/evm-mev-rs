//! 512-bit intermediate `mulDiv`, ported from Uniswap's `FullMath`. Uses
//! `alloy_primitives::U512` for the product so `a*b` can't overflow before the
//! divide.

use alloy_primitives::{U256, U512};

/// Widen `U256` to `U512`.
#[inline]
fn to_512(v: U256) -> U512 {
    let l = v.as_limbs();
    U512::from_limbs([l[0], l[1], l[2], l[3], 0, 0, 0, 0])
}

/// Narrow `U512` to `U256`, returning `None` if it doesn't fit. (ruint has no
/// cross-width `TryFrom`, so we check the high limbs by hand.)
#[inline]
fn to_256(v: U512) -> Option<U256> {
    let l = v.as_limbs();
    if l[4] != 0 || l[5] != 0 || l[6] != 0 || l[7] != 0 {
        return None;
    }
    Some(U256::from_limbs([l[0], l[1], l[2], l[3]]))
}

/// `floor(a * b / denominator)`. Returns `None` on zero denominator or if the
/// result exceeds `U256`.
#[inline]
pub fn mul_div(a: U256, b: U256, denominator: U256) -> Option<U256> {
    if denominator.is_zero() {
        return None;
    }
    let res = (to_512(a) * to_512(b)) / to_512(denominator);
    to_256(res)
}

/// `ceil(a * b / denominator)`.
#[inline]
pub fn mul_div_rounding_up(a: U256, b: U256, denominator: U256) -> Option<U256> {
    if denominator.is_zero() {
        return None;
    }
    let (q, r) = (to_512(a) * to_512(b)).div_rem(to_512(denominator));
    let mut res = to_256(q)?;
    if !r.is_zero() {
        res = res.checked_add(U256::from(1u64))?;
    }
    Some(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mul_div_basic() {
        assert_eq!(
            mul_div(U256::from(6u64), U256::from(7u64), U256::from(2u64)),
            Some(U256::from(21u64))
        );
        // floors
        assert_eq!(
            mul_div(U256::from(7u64), U256::from(1u64), U256::from(2u64)),
            Some(U256::from(3u64))
        );
        assert_eq!(mul_div(U256::from(1u64), U256::from(1u64), U256::ZERO), None);
    }

    #[test]
    fn mul_div_rounding_up_ceils() {
        assert_eq!(
            mul_div_rounding_up(U256::from(7u64), U256::from(1u64), U256::from(2u64)),
            Some(U256::from(4u64))
        );
        assert_eq!(
            mul_div_rounding_up(U256::from(6u64), U256::from(1u64), U256::from(2u64)),
            Some(U256::from(3u64))
        );
    }

    #[test]
    fn mul_div_no_overflow_large() {
        // (2^200 * 2^50) / 2^100 = 2^150, would overflow a 256-bit product path.
        let a = U256::from(1u64) << 200;
        let b = U256::from(1u64) << 50;
        let d = U256::from(1u64) << 100;
        assert_eq!(mul_div(a, b, d), Some(U256::from(1u64) << 150));
    }
}
