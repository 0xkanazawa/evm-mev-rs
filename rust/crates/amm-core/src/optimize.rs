//! Trade-size optimization.
//!
//! The profit-vs-input curve for a fixed arbitrage cycle is unimodal (concave):
//! profit rises with size until price impact overtakes the edge, then falls.
//! Ternary search finds the peak in `O(log range)` evaluations instead of the
//! old linear grid scan (`optimize_amount_in`'s `step_by`), which either missed
//! the optimum between steps or paid for hundreds of `simulate_path` calls.

/// Integer ternary search over `[lo, hi]` maximizing `f`. `f` returns the profit
/// (as `i128`) for a given input amount. Returns `(best_amount, best_profit)`.
///
/// `iters` bounds the number of narrowing rounds; ~90 is enough to converge a
/// full `u128` range, far fewer for realistic bounds.
pub fn ternary_max<F>(mut lo: u128, mut hi: u128, iters: u32, mut f: F) -> (u128, i128)
where
    F: FnMut(u128) -> i128,
{
    let mut best_amt = lo;
    let mut best_profit = f(lo);

    let consider = |amt: u128, best_amt: &mut u128, best_profit: &mut i128, f: &mut F| {
        let p = f(amt);
        if p > *best_profit {
            *best_profit = p;
            *best_amt = amt;
        }
    };

    let mut rounds = 0;
    while hi.saturating_sub(lo) > 2 && rounds < iters {
        let third = (hi - lo) / 3;
        let m1 = lo + third;
        let m2 = hi - third;
        let f1 = f(m1);
        let f2 = f(m2);
        consider(m1, &mut best_amt, &mut best_profit, &mut f);
        consider(m2, &mut best_amt, &mut best_profit, &mut f);
        if f1 < f2 {
            lo = m1 + 1;
        } else {
            hi = m2.saturating_sub(1);
        }
        rounds += 1;
    }

    // Sweep the small remaining window exactly.
    let mut amt = lo;
    while amt <= hi {
        consider(amt, &mut best_amt, &mut best_profit, &mut f);
        amt += 1;
    }

    (best_amt, best_profit)
}

/// Dense grid fallback for non-unimodal curves (e.g. hooked V4 paths). Mirrors
/// the original `step_by` scan; used when ternary's unimodality assumption may
/// not hold.
pub fn grid_max<F>(lo: u128, hi: u128, step: u128, mut f: F) -> (u128, i128)
where
    F: FnMut(u128) -> i128,
{
    let step = step.max(1);
    let mut best_amt = lo;
    let mut best_profit = f(lo);
    let mut amt = lo;
    while amt <= hi {
        let p = f(amt);
        if p > best_profit {
            best_profit = p;
            best_amt = amt;
        }
        amt = amt.saturating_add(step);
    }
    (best_amt, best_profit)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Concave parabola peaking at 400: f(x) = -(x-400)^2 + 1_000_000.
    fn parabola(x: u128) -> i128 {
        let x = x as i128;
        -(x - 400) * (x - 400) + 1_000_000
    }

    #[test]
    fn ternary_finds_peak_like_grid() {
        let (t_amt, t_profit) = ternary_max(0, 1000, 90, parabola);
        let (g_amt, g_profit) = grid_max(0, 1000, 1, parabola);
        assert_eq!(t_amt, g_amt);
        assert_eq!(t_profit, g_profit);
        assert_eq!(t_amt, 400);
    }
}
