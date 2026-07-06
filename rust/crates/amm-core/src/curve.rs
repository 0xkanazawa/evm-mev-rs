//! Curve StableSwap offline pricing (`get_dy`) for **2-coin plain pools**.
//!
//! Ports the on-chain StableSwap invariant math (`get_D` / `get_y`, both solved
//! by Newton iteration) so a Curve hop can be priced without an RPC round-trip,
//! exactly like the V2/V3 math. Scope is deliberately narrow — plain ERC20
//! 2-coin pools — which is what fits the engine's `token0`/`token1` pool model
//! and covers the bulk of arb-relevant Curve stable pairs. Lending/meta pools
//! (dynamic rates) and 3+ coin pools are out of scope.
//!
//! The modern `A_PRECISION = 100` formulation is used with `amp = A() * 100`.
//! This reduces *exactly* to the pre-`A_PRECISION` formula for old pools (where
//! `A()` returns the raw coefficient), so the same code prices both eras — see
//! the algebra note on [`get_d`].

use alloy_primitives::U256;

/// Curve fee denominator (`FEE_DENOMINATOR`), fee is `fee / 1e10`.
pub const FEE_DENOMINATOR: u64 = 10_000_000_000;
/// Amplification precision used by modern StableSwap pools.
const A_PRECISION: u64 = 100;
/// Newton-iteration cap, matching the on-chain `for i in range(255)`.
const MAX_ITER: usize = 255;

/// Absolute difference of two `U256`s (they are unordered a priori).
#[inline]
fn abs_diff(a: U256, b: U256) -> U256 {
    if a > b {
        a - b
    } else {
        b - a
    }
}

/// Solve the StableSwap invariant `D` for balances `xp` (already scaled to a
/// common 1e18 precision) and precise amplification `amp = A * A_PRECISION`.
///
/// Algebra note: with `amp = A_human * 100` the update
/// `D = (Ann·S/Ap + D_P·n)·D / ((Ann-Ap)·D/Ap + (n+1)·D_P)` reduces to the
/// classic `D = (A·n·S + D_P·n)·D / ((A·n-1)·D + (n+1)·D_P)`, so old pools
/// (raw `A()`, no `A_PRECISION`) and new pools price identically here.
pub fn get_d(xp: &[U256], amp: U256) -> U256 {
    let n = xp.len() as u64;
    let s: U256 = xp.iter().copied().fold(U256::ZERO, |acc, x| acc + x);
    if s.is_zero() {
        return U256::ZERO;
    }
    let ap = U256::from(A_PRECISION);
    let ann = amp * U256::from(n);
    let mut d = s;
    for _ in 0..MAX_ITER {
        let mut d_p = d;
        for &x in xp {
            // x is a live balance; guard against a zeroed coin.
            if x.is_zero() {
                return U256::ZERO;
            }
            d_p = d_p * d / (x * U256::from(n));
        }
        let d_prev = d;
        let num = (ann * s / ap + d_p * U256::from(n)) * d;
        let den = (ann - ap) * d / ap + U256::from(n + 1) * d_p;
        if den.is_zero() {
            return U256::ZERO;
        }
        d = num / den;
        if abs_diff(d, d_prev) <= U256::from(1) {
            return d;
        }
    }
    d
}

/// Solve for the new balance `y = xp[j]` given input coin `i` set to `x`, all
/// other balances fixed, at invariant `d`. Newton iteration on the quadratic.
pub fn get_y(i: usize, j: usize, x: U256, xp: &[U256], amp: U256, d: U256) -> U256 {
    let n = xp.len();
    let ap = U256::from(A_PRECISION);
    let ann = amp * U256::from(n as u64);

    let mut c = d;
    let mut s = U256::ZERO;
    for (k, &xk) in xp.iter().enumerate() {
        let _x = if k == i {
            x
        } else if k != j {
            xk
        } else {
            continue;
        };
        if _x.is_zero() {
            return U256::ZERO;
        }
        s += _x;
        c = c * d / (_x * U256::from(n as u64));
    }
    // c = c * D * A_PRECISION / (Ann * n)
    c = c * d * ap / (ann * U256::from(n as u64));
    // b = S + D * A_PRECISION / Ann
    let b = s + d * ap / ann;

    let mut y = d;
    for _ in 0..MAX_ITER {
        let y_prev = y;
        let num = y * y + c;
        // 2y + b - D stays positive at the solution; saturate defensively.
        let den = (U256::from(2) * y + b).saturating_sub(d);
        if den.is_zero() {
            return U256::ZERO;
        }
        y = num / den;
        if abs_diff(y, y_prev) <= U256::from(1) {
            return y;
        }
    }
    y
}

/// Output amount for swapping `dx` of coin `i` for coin `j` on a 2-coin plain
/// StableSwap pool. `balances` are raw token balances; `precision_mul[k] =
/// 10^(18 - decimals_k)` normalizes them to 1e18; `amp = A() * 100`; `fee` is
/// the pool fee (over `FEE_DENOMINATOR`). Returns `None` on degenerate state.
pub fn get_dy(
    i: usize,
    j: usize,
    dx: U256,
    balances: &[U256],
    precision_mul: &[U256],
    amp: U256,
    fee: U256,
) -> Option<U256> {
    if i >= balances.len() || j >= balances.len() || i == j {
        return None;
    }
    // Scale balances to a common 1e18 precision.
    let xp: Vec<U256> = balances
        .iter()
        .zip(precision_mul.iter())
        .map(|(&b, &m)| b * m)
        .collect();

    let d = get_d(&xp, amp);
    if d.is_zero() {
        return None;
    }
    let x = xp[i] + dx * precision_mul[i];
    let y = get_y(i, j, x, &xp, amp, d);
    // dy (in 1e18 precision), with the on-chain `- 1` rounding.
    let dy = xp[j].checked_sub(y)?.checked_sub(U256::from(1))?;
    let fee_amt = dy * fee / U256::from(FEE_DENOMINATOR);
    Some((dy - fee_amt) / precision_mul[j])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A deep, perfectly balanced 2-coin 18-decimal pool: a small swap returns
    /// almost `dx`, lightly reduced by the pool fee and negligible slippage.
    #[test]
    fn balanced_pool_small_swap_is_near_par() {
        let bal = U256::from(1_000_000u64) * U256::from(10u64).pow(U256::from(18)); // 1M each
        let balances = [bal, bal];
        let pm = [U256::from(1), U256::from(1)]; // 18 decimals -> mul 1
        let amp = U256::from(100 * 100); // A=100, precise
        let fee = U256::from(4_000_000u64); // 0.04% (4e6 / 1e10)

        let dx = U256::from(1000u64) * U256::from(10u64).pow(U256::from(18)); // 1000 in
        let dy = get_dy(0, 1, dx, &balances, &pm, amp, fee).unwrap();

        // Within ~0.1% below dx (fee 0.04% + tiny slippage), never above.
        let lo = dx * U256::from(999) / U256::from(1000);
        assert!(dy < dx, "dy {dy} should be below dx {dx}");
        assert!(dy > lo, "dy {dy} unexpectedly low vs {lo}");
    }

    /// Different decimals (e.g. USDC 6 vs DAI 18) are normalized by
    /// `precision_mul`, so a par-value swap crosses decimal scales correctly.
    #[test]
    fn mixed_decimals_normalize() {
        // coin0 = 6-decimal (like USDC), coin1 = 18-decimal (like DAI), equal value.
        let bal6 = U256::from(1_000_000u64) * U256::from(10u64).pow(U256::from(6));
        let bal18 = U256::from(1_000_000u64) * U256::from(10u64).pow(U256::from(18));
        let balances = [bal6, bal18];
        let pm = [U256::from(10u64).pow(U256::from(12)), U256::from(1)]; // 10^(18-6), 10^0
        let amp = U256::from(200 * 100);
        let fee = U256::from(1_000_000u64); // 0.01%

        // 1000 USDC (6dp) in -> ~1000 DAI (18dp) out.
        let dx = U256::from(1000u64) * U256::from(10u64).pow(U256::from(6));
        let dy = get_dy(0, 1, dx, &balances, &pm, amp, fee).unwrap();
        let expect = U256::from(1000u64) * U256::from(10u64).pow(U256::from(18));
        let lo = expect * U256::from(999) / U256::from(1000);
        assert!(dy > lo && dy < expect, "dy {dy} not near {expect}");
    }
}
