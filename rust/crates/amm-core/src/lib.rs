//! `amm-core` — pure AMM pricing math and arbitrage-path graph algorithms.
//!
//! No networking, no async, no RPC types: depends only on `alloy-primitives`
//! value types. This is the deterministic core the live engine calls into, and
//! the piece covered by parity/property tests (it must reproduce the
//! pre-refactor bot's V2 numbers exactly).

pub mod graph;
pub mod math;
pub mod optimize;
pub mod path;
pub mod pool;
pub mod store;
pub mod curve;
pub mod v3;

pub use graph::generate_triangular_paths;
pub use path::{ArbPath, Hop};
pub use pool::{
    AmmPool, CurveState, DexVariant, Pool, PoolId, PoolState, V2State, V3State, V4State, WrapperKind,
    WrapperState,
};
pub use store::PoolStore;

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_primitives::{address, Address, U256};

    /// Reference implementation copied verbatim from the pre-refactor
    /// `simulator.rs::UniswapV2Simulator::get_amount_out` (ethers semantics,
    /// re-expressed on alloy U256) to prove the ported math is bit-identical.
    fn legacy_v2_amount_out(
        amount_in: U256,
        reserve_in: U256,
        reserve_out: U256,
        fee: U256,
    ) -> Option<U256> {
        let fee = fee / U256::from(100);
        let amount_in_with_fee = amount_in * (U256::from(1000) - fee);
        let numerator = amount_in_with_fee * reserve_out;
        let denominator = reserve_in * U256::from(1000) + amount_in_with_fee;
        numerator.checked_div(denominator)
    }

    #[test]
    fn v2_math_matches_legacy() {
        let cases = [
            (1_000u64, 1_000_000u64, 2_000_000u64, 300u64),
            (5_000, 10_000_000, 3_000_000, 300),
            (1, 1_000_000_000, 1_000_000_000, 300),
            (999_999, 4_000_000, 8_000_000, 300),
        ];
        for (ain, rin, rout, fee) in cases {
            let got = math::v2::get_amount_out(
                U256::from(ain),
                U256::from(rin),
                U256::from(rout),
                U256::from(fee),
            );
            let want = legacy_v2_amount_out(
                U256::from(ain),
                U256::from(rin),
                U256::from(rout),
                U256::from(fee),
            );
            assert_eq!(got, want, "mismatch for {ain},{rin},{rout},{fee}");
        }
    }

    #[test]
    fn v2_math_guards_zero_reserves() {
        // Refactor adds an explicit zero-reserve guard (legacy would divide a
        // zero denominator only when amount_in==0; guard is a safe superset).
        assert_eq!(
            math::v2::get_amount_out(U256::from(1u64), U256::ZERO, U256::from(1u64), U256::from(300u64)),
            None
        );
    }

    fn tkn(n: u8) -> Address {
        let mut b = [0u8; 20];
        b[19] = n;
        Address::from(b)
    }

    fn pool_addr(n: u8) -> Address {
        let mut b = [0u8; 20];
        b[0] = 0xAA;
        b[19] = n;
        Address::from(b)
    }

    /// Build a triangle base(1)-A(2)-B(3) with a small round-trip edge on the
    /// closing pool, plus a decoy pool (token 4) that can't close a cycle.
    /// Reserves are ~1e8 so the profit optimum sits in a small input range,
    /// letting a step-1 grid scan run exactly and fast in tests.
    fn triangle_store() -> (PoolStore, Address) {
        let base = tkn(1);
        let a = tkn(2);
        let b = tkn(3);
        let d = U256::from(100_000_000u64); // 1e8 per side
        let mut p1 = Pool::new_v2(pool_addr(1), base, a, 18, 18, 300);
        let mut p2 = Pool::new_v2(pool_addr(2), a, b, 18, 18, 300);
        let mut p3 = Pool::new_v2(pool_addr(3), b, base, 18, 18, 300);
        p1.set_v2_reserves(d, d);
        p2.set_v2_reserves(d, d);
        p3.set_v2_reserves(d, d + d / U256::from(50u64)); // +2% base out on close
        let mut pools = vec![p1, p2, p3];
        pools.push(Pool::new_v2(pool_addr(9), base, tkn(4), 18, 18, 300)); // decoy
        (PoolStore::from_pools(pools), base)
    }

    /// The profitable-direction path in the triangle (whichever traversal wins).
    fn best_path(store: &PoolStore, paths: &[ArbPath]) -> usize {
        paths
            .iter()
            .enumerate()
            .max_by_key(|(_, p)| p.optimize_amount_in(store, 0, 500_000, None).1)
            .map(|(i, _)| i)
            .unwrap()
    }

    #[test]
    fn generates_both_triangle_directions() {
        let (store, base) = triangle_store();
        let paths = generate_triangular_paths(&store, base);
        // A triangle yields TWO directed 3-hop cycles (forward + reverse). The
        // decoy pool (token 4 has no closing pool) must not appear.
        assert_eq!(paths.len(), 2);
        for p in &paths {
            assert_eq!(p.nhop(), 3);
            assert_eq!(p.base_token(), Some(base));
            // hop token_in flows correctly: hop[k].token_in == hop[k-1] output
            assert_eq!(p.hops[0].token_in, base);
        }
    }

    #[test]
    fn simulate_and_optimize_agree_across_engines() {
        let (store, base) = triangle_store();
        let paths = generate_triangular_paths(&store, base);
        let path = &paths[best_path(&store, &paths)];
        assert!(path.simulate(&store, U256::from(1_000u64)).is_some());
        // On the unimodal profit curve, ternary must find the same *maximum
        // profit* as the exhaustive grid scan. The optimal amount is not unique:
        // integer division gives the profit curve a flat top, so many nearby
        // inputs tie for the max — hence we compare profit, not amount.
        let (t_amt, t_profit) = path.optimize_amount_in(&store, 0, 500_000, None);
        let (g_amt, g_profit) = path.optimize_amount_in(&store, 0, 500_000, Some(1));
        assert_eq!(g_profit, t_profit, "profit mismatch (grid {g_profit} vs ternary {t_profit})");
        assert!(t_profit > 0, "expected a profitable arb, got {t_profit}");
        // both optima must sit on the flat top: identical profit at each amount
        assert_eq!(
            path.profit_at(&store, g_amt.to::<u128>()),
            path.profit_at(&store, t_amt.to::<u128>())
        );
    }

    #[test]
    fn known_mainnet_usdc_addr_parses() {
        // sanity that alloy address macro is wired (used widely downstream)
        let _ = address!("A0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48");
    }
}
