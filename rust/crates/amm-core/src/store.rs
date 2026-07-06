//! Shared pool storage + the token→pools adjacency index used by path
//! generation and simulation.
//!
//! Pools are held once in a flat `Vec`; paths and the hot loop reference them by
//! `u32` index (cache-friendly, no per-path cloning — the old `paths.rs` cloned
//! each `Pool` into every generated path).

use alloy_primitives::Address;
use std::collections::HashMap;

use crate::pool::{Pool, PoolId};

/// Owns every known pool and the indices needed to look them up by id or by the
/// tokens they trade.
#[derive(Debug, Default, Clone)]
pub struct PoolStore {
    pools: Vec<Pool>,
    by_id: HashMap<PoolId, usize>,
    /// token address -> indices of pools that trade it.
    by_token: HashMap<Address, Vec<u32>>,
}

impl PoolStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_pools(pools: Vec<Pool>) -> Self {
        let mut store = PoolStore::new();
        for pool in pools {
            store.insert(pool);
        }
        store
    }

    pub fn len(&self) -> usize {
        self.pools.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pools.is_empty()
    }

    pub fn pools(&self) -> &[Pool] {
        &self.pools
    }

    /// Insert (or replace) a pool, keeping both indices consistent. Returns the
    /// pool's slot index.
    pub fn insert(&mut self, pool: Pool) -> u32 {
        if let Some(&idx) = self.by_id.get(&pool.id) {
            self.pools[idx] = pool;
            return idx as u32;
        }
        let idx = self.pools.len();
        self.by_token.entry(pool.token0).or_default().push(idx as u32);
        self.by_token.entry(pool.token1).or_default().push(idx as u32);
        self.by_id.insert(pool.id, idx);
        self.pools.push(pool);
        idx as u32
    }

    #[inline]
    pub fn pool(&self, idx: u32) -> &Pool {
        &self.pools[idx as usize]
    }

    #[inline]
    pub fn pool_mut(&mut self, idx: u32) -> &mut Pool {
        &mut self.pools[idx as usize]
    }

    #[inline]
    pub fn index_of(&self, id: &PoolId) -> Option<u32> {
        self.by_id.get(id).map(|&i| i as u32)
    }

    pub fn get(&self, id: &PoolId) -> Option<&Pool> {
        self.by_id.get(id).map(|&i| &self.pools[i])
    }

    pub fn get_mut(&mut self, id: &PoolId) -> Option<&mut Pool> {
        match self.by_id.get(id) {
            Some(&i) => Some(&mut self.pools[i]),
            None => None,
        }
    }

    /// Indices of all pools that trade `token`.
    #[inline]
    pub fn pools_with_token(&self, token: Address) -> &[u32] {
        self.by_token.get(&token).map(|v| v.as_slice()).unwrap_or(&[])
    }
}
