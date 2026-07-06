//! Triangular arbitrage-path generation over the token adjacency graph.
//!
//! Replaces the old `generate_triangular_paths` O(n³) triple loop (three nested
//! `0..pools.len()` scans with per-iteration `.unique()` allocations) with an
//! index-driven walk: for each pool touching the base token, follow only the
//! pools that actually share the next token. Complexity drops to roughly
//! `O(E · d²)` where `d` is the average token degree.
//!
//! Correctness note: this also fixes the original `zero_for_one_3` bug (it was
//! `a || b`, always true) — hop directions here are derived from the actual
//! token flow, so every hop's `token_in` is correct.

use alloy_primitives::Address;
use smallvec::smallvec;

use crate::path::{ArbPath, Hop};
use crate::store::PoolStore;

/// Generate every 3-hop cycle `base -> A -> B -> base` across three *distinct*
/// pools. Directions are inferred from token flow.
pub fn generate_triangular_paths(store: &PoolStore, base: Address) -> Vec<ArbPath> {
    let mut paths = Vec::new();

    for &p1 in store.pools_with_token(base) {
        let pool1 = store.pool(p1);
        let a = match pool1.other_token(base) {
            Some(t) if t != base => t,
            _ => continue,
        };

        for &p2 in store.pools_with_token(a) {
            if p2 == p1 {
                continue;
            }
            let pool2 = store.pool(p2);
            let b = match pool2.other_token(a) {
                Some(t) => t,
                None => continue,
            };
            // A pool back to `base` here would be a 2-hop cycle, not triangular.
            if b == base {
                continue;
            }

            for &p3 in store.pools_with_token(b) {
                if p3 == p1 || p3 == p2 {
                    continue;
                }
                let pool3 = store.pool(p3);
                // Third hop must close the cycle back to the base token.
                if pool3.other_token(b) != Some(base) {
                    continue;
                }

                paths.push(ArbPath {
                    hops: smallvec![
                        Hop { pool_idx: p1, token_in: base },
                        Hop { pool_idx: p2, token_in: a },
                        Hop { pool_idx: p3, token_in: b },
                    ],
                });
            }
        }
    }

    paths
}
