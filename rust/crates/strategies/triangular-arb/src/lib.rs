//! Triangular DEX arbitrage as a pluggable engine [`Strategy`].
//!
//! Ports the old `strategy.rs` brain loop:
//! - `sync_state`: discover V2 pools, generate triangular paths, seed reserves.
//! - `process_event(Log)`: warm-update pool reserves from streamed `Sync` logs.
//! - `process_event(Block)`: evaluate paths touched since the last block, size
//!   each with the ternary optimizer, and emit the most profitable opportunity.
//!
//! The empty `if excess_profit > 0 {}` TODO from the original is now a real
//! path: a profitable opportunity produces an [`Action::SubmitBundle`]. Building
//! the signed flashloan calldata + REVM validation + multi-builder submission is
//! completed in Phase 3; here the bundle carries the sized opportunity and the
//! executor logs it.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use alloy_primitives::{Address, U256};
use amm_core::pool::PoolId;
use amm_core::{generate_triangular_paths, ArbPath, PoolStore};
use anyhow::Result;
use async_trait::async_trait;
use log::{info, warn};

use mev_engine::config::ChainConfig;
use mev_engine::decode::decode_v2_sync;
use mev_engine::discovery::load_v2_pools;
use mev_engine::messages::{Action, BundleAction, Event};
use mev_engine::multi::get_v2_reserves;
use mev_engine::types::Strategy;
use mev_engine::DynProvider;

/// Per-chain parameters for the triangular-arb strategy, built from a
/// `mev_engine::config::ChainConfig`.
#[derive(Debug, Clone)]
pub struct ArbConfig {
    pub base_token: Address,
    pub base_decimals: u8,
    /// V2 factories to discover pools from: `(address, start_block, native_fee)`.
    pub factories: Vec<(Address, u64, u32)>,
    pub multicall: Address,
    pub cache_path: PathBuf,
    /// Max trade size to search, in whole base tokens.
    pub max_amount_in_whole: u128,
    /// Minimum profit to act on, in base-token smallest units.
    pub min_profit_units: u128,
    /// Assumed gas units for the arb tx (for logging / Phase 3 gas accounting).
    pub gas_estimate: u128,
    pub blacklist: Vec<Address>,
}

impl ArbConfig {
    /// Derive the strategy config from a chain's config (V2 factories only).
    pub fn from_chain(chain: &ChainConfig) -> Self {
        ArbConfig {
            base_token: chain.base_token,
            base_decimals: chain.base_decimals,
            factories: chain
                .v2_factories()
                .iter()
                .map(|f| (f.address, f.start_block, f.fee))
                .collect(),
            multicall: chain.multicall,
            cache_path: PathBuf::from(&chain.cache_path),
            max_amount_in_whole: chain.max_amount_in_whole as u128,
            min_profit_units: chain.min_profit_units as u128,
            gas_estimate: chain.gas_estimate as u128,
            blacklist: chain.blacklist.clone(),
        }
    }
}

pub struct TriangularArb {
    provider: DynProvider,
    cfg: ArbConfig,
    store: PoolStore,
    paths: Vec<ArbPath>,
    /// pool index -> indices of paths that touch it (for touched-only eval).
    paths_by_pool: HashMap<u32, Vec<usize>>,
    /// Pool indices whose reserves changed since the last block evaluation.
    touched: HashSet<u32>,
}

impl TriangularArb {
    pub fn new(provider: DynProvider, cfg: ArbConfig) -> Self {
        Self {
            provider,
            cfg,
            store: PoolStore::new(),
            paths: Vec::new(),
            paths_by_pool: HashMap::new(),
            touched: HashSet::new(),
        }
    }

    /// Whether a path touches a blacklisted token in any hop.
    fn is_blacklisted(&self, path: &ArbPath) -> bool {
        path.hops.iter().any(|h| {
            let p = self.store.pool(h.pool_idx);
            self.cfg.blacklist.contains(&p.token0) || self.cfg.blacklist.contains(&p.token1)
        })
    }

    /// Evaluate every path touched since the last block; return the single most
    /// profitable opportunity as an action (or nothing).
    fn evaluate(&mut self, next_block: u64) -> Vec<Action> {
        if self.touched.is_empty() {
            return vec![];
        }

        // Collect candidate paths from touched pools (dedup).
        let mut candidate_paths: HashSet<usize> = HashSet::new();
        for pool_idx in self.touched.drain() {
            if let Some(paths) = self.paths_by_pool.get(&pool_idx) {
                candidate_paths.extend(paths.iter().copied());
            }
        }

        let unit = 10u128.pow(self.cfg.base_decimals as u32);
        let hi = self.cfg.max_amount_in_whole.saturating_mul(unit);

        let mut best: Option<(i128, usize, U256)> = None;
        for pi in candidate_paths {
            let path = &self.paths[pi];
            let (amount_in, profit) = path.optimize_amount_in(&self.store, 0, hi, None);
            if profit > 0
                && (profit as u128) >= self.cfg.min_profit_units
                && best.as_ref().map(|b| profit > b.0).unwrap_or(true)
            {
                best = Some((profit, pi, amount_in));
            }
        }

        match best {
            Some((profit, pi, amount_in)) => {
                let gas_cost = self.cfg.gas_estimate; // wei/gas accounting refined in Phase 3
                info!(
                    "arb opportunity: path #{pi} amount_in={amount_in} profit={profit} base-units (gas~{gas_cost}u)",
                );
                vec![Action::SubmitBundle(BundleAction {
                    signed_txs: vec![], // calldata + signing wired in Phase 3
                    target_block: next_block,
                    est_profit_wei: profit as u128,
                })]
            }
            None => vec![],
        }
    }
}

#[async_trait]
impl Strategy<Event, Action> for TriangularArb {
    async fn sync_state(&mut self) -> Result<()> {
        // 1. Discover pools (cached CSV or PairCreated scan across factories).
        let pools = load_v2_pools(
            &self.provider,
            self.cfg.multicall,
            &self.cfg.factories,
            &self.cfg.cache_path,
        )
        .await?;
        self.store = PoolStore::from_pools(pools);
        info!("initial pool count: {}", self.store.len());

        // 2. Generate triangular paths from the base token.
        let mut paths = generate_triangular_paths(&self.store, self.cfg.base_token);
        paths.retain(|p| !self.is_blacklisted(p));
        info!("generated {} triangular paths", paths.len());

        // 3. Build the pool->paths adjacency index for touched-only evaluation,
        //    and collect the set of pools we actually need reserves for.
        let mut paths_by_pool: HashMap<u32, Vec<usize>> = HashMap::new();
        let mut needed: HashSet<u32> = HashSet::new();
        for (pi, path) in paths.iter().enumerate() {
            for hop in &path.hops {
                paths_by_pool.entry(hop.pool_idx).or_default().push(pi);
                needed.insert(hop.pool_idx);
            }
        }
        self.paths = paths;
        self.paths_by_pool = paths_by_pool;

        // 4. Cold-seed reserves for the pools used by paths.
        let addrs: Vec<Address> = needed
            .iter()
            .filter_map(|&idx| match self.store.pool(idx).id {
                PoolId::Address(a) => Some(a),
                PoolId::Hash(_) => None,
            })
            .collect();
        let reserves = get_v2_reserves(&self.provider, self.cfg.multicall, &addrs).await?;
        let mut seeded = 0usize;
        for (addr, (r0, r1)) in reserves {
            if let Some(pool) = self.store.get_mut(&PoolId::Address(addr)) {
                pool.set_v2_reserves(r0, r1);
                seeded += 1;
            }
        }
        info!("seeded reserves for {seeded} pools");
        if self.paths.is_empty() {
            warn!("no triangular paths found — check factory/base token config");
        }
        Ok(())
    }

    async fn process_event(&mut self, event: Event) -> Vec<Action> {
        match event {
            Event::Log(log) => {
                if let Some((pool, r0, r1)) = decode_v2_sync(&log) {
                    if let Some(idx) = self.store.index_of(&PoolId::Address(pool)) {
                        self.store.pool_mut(idx).set_v2_reserves(r0, r1);
                        self.touched.insert(idx);
                    }
                }
                vec![]
            }
            Event::Block(block) => self.evaluate(block.number + 1),
        }
    }
}
