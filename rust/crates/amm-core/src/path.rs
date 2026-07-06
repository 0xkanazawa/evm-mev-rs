//! Arbitrage paths: an ordered set of hops over pools, plus offline simulation
//! and trade-size optimization. Replaces `paths.rs::ArbPath` +
//! `simulate_v2_path` + `optimize_amount_in`, generalized across pool variants.

use alloy_primitives::{Address, U256};
use smallvec::SmallVec;

use crate::optimize;
use crate::pool::AmmPool;
use crate::store::PoolStore;

/// One leg of an arbitrage cycle: which pool to trade and which token goes in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hop {
    pub pool_idx: u32,
    pub token_in: Address,
}

/// An arbitrage cycle. Hops reference pools in a [`PoolStore`] by index, so a
/// path is tiny (no owned pools) and cheap to clone/store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArbPath {
    pub hops: SmallVec<[Hop; 4]>,
}

impl ArbPath {
    pub fn nhop(&self) -> usize {
        self.hops.len()
    }

    /// True if any hop trades `pool_idx`.
    pub fn has_pool(&self, pool_idx: u32) -> bool {
        self.hops.iter().any(|h| h.pool_idx == pool_idx)
    }

    /// The token fed into the first hop (the cycle's base token).
    pub fn base_token(&self) -> Option<Address> {
        self.hops.first().map(|h| h.token_in)
    }

    /// Simulate the whole cycle offline for `amount_in` of the base token.
    /// Returns the final output amount, or `None` if any hop can't be priced.
    #[inline]
    pub fn simulate(&self, store: &PoolStore, amount_in: U256) -> Option<U256> {
        let mut amount = amount_in;
        for hop in &self.hops {
            let pool = store.pool(hop.pool_idx);
            amount = pool.get_amount_out(amount, hop.token_in)?;
        }
        Some(amount)
    }

    /// Profit (`out - in`) for a given base-token input, as `i128`. Public for
    /// tests/tools that need to inspect the curve; the hot loop uses
    /// [`ArbPath::optimize_amount_in`].
    #[inline]
    pub fn profit_at(&self, store: &PoolStore, amount_in: u128) -> i128 {
        self.profit(store, amount_in)
    }

    /// Profit (`out - in`) for a given base-token input, as `i128`.
    #[inline]
    fn profit(&self, store: &PoolStore, amount_in: u128) -> i128 {
        match self.simulate(store, U256::from(amount_in)) {
            Some(out) => out.saturating_to::<u128>() as i128 - amount_in as i128,
            None => i128::MIN, // unpriceable -> never selected
        }
    }

    /// Find the profit-maximizing input in `[lo, hi]` (base-token smallest
    /// units). Uses ternary search on the unimodal profit curve; set `grid_step`
    /// to `Some(step)` to force the dense grid fallback (hooked V4 paths).
    /// Returns `(optimal_amount_in, profit)`.
    pub fn optimize_amount_in(
        &self,
        store: &PoolStore,
        lo: u128,
        hi: u128,
        grid_step: Option<u128>,
    ) -> (U256, i128) {
        let (amt, profit) = match grid_step {
            Some(step) => optimize::grid_max(lo, hi, step, |a| self.profit(store, a)),
            None => optimize::ternary_max(lo, hi, 90, |a| self.profit(store, a)),
        };
        (U256::from(amt), profit)
    }
}
