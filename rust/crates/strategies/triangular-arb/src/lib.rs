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
use amm_core::math::v2::reserves_to_price;
use amm_core::pool::{DexVariant, Pool, PoolId, PoolState, WrapperKind};
use amm_core::{generate_triangular_paths, ArbPath, PoolStore};
use anyhow::Result;
use async_trait::async_trait;
use log::{info, warn};

use mev_engine::bundler::{ArbOpportunity, Flashloan, PathParam};
use mev_engine::config::ChainConfig;
use mev_engine::curve_fetch::{fetch_curve_balances, fetch_curve_pools};
use mev_engine::decode::{decode_curve_exchange, decode_v2_sync, decode_v3_swap};
use mev_engine::discovery::{load_pools, Factory};
use mev_engine::messages::{Action, Event};
use mev_engine::multi::get_v2_reserves;
use mev_engine::types::Strategy;
use mev_engine::v3_fetch::fetch_v3_states;
use mev_engine::wrapper_fetch::fetch_wrappers;
use mev_engine::DynProvider;

/// Max concurrent V3 state fetches during the cold seed.
const V3_SEED_CONCURRENCY: usize = 10;

/// Per-chain parameters for the triangular-arb strategy, built from a
/// `mev_engine::config::ChainConfig`.
#[derive(Debug, Clone)]
pub struct ArbConfig {
    pub base_token: Address,
    pub base_decimals: u8,
    /// V2 + V3 factories to discover pools from.
    pub factories: Vec<Factory>,
    pub multicall: Address,
    /// V3 TickLens deployment for seeding V3 tick state.
    pub tick_lens: Address,
    /// TickLens bitmap-word radius fetched around each V3 pool at seed time.
    pub v3_word_radius: i16,
    /// Curve StableSwap 2-coin plain-pool addresses to include as trading venues.
    pub curve_pools: Vec<Address>,
    /// Wrapper/vault conversions to include as synthetic hops: `(address, kind)`.
    pub wrappers: Vec<(Address, WrapperKind)>,
    /// Blocks between periodic wrapper-rate + rebasing-pool re-seeds (0 = off).
    pub refresh_blocks: u64,
    /// Tokens that rebase; pools holding one are periodically re-synced.
    pub rebasing_tokens: Vec<Address>,
    pub cache_path: PathBuf,
    /// Max trade size to search, in whole base tokens.
    pub max_amount_in_whole: u128,
    /// Minimum profit to act on, in base-token smallest units.
    pub min_profit_units: u128,
    /// Assumed gas units for the arb tx.
    pub gas_estimate: u64,
    pub blacklist: Vec<Address>,

    // --- Execution (Phase 3). ---
    /// Deployed arb-bot address; `None` => detection-only mode.
    pub bot_address: Option<Address>,
    /// V2 router (for V2 hops); `None` => V2 paths not executable.
    pub v2_router: Option<Address>,
    /// V3 SwapRouter (for V3 hops); `None` => V3 paths not executable.
    pub v3_router: Option<Address>,
    /// WETH address for profit→wei conversion (profit-aware bidding).
    pub weth: Option<Address>,
    pub flashloan: Flashloan,
    /// Balancer vault / UniV2 pair to borrow from (zero if flashloan == None).
    pub loan_from: Address,
}

impl ArbConfig {
    /// Derive the strategy config from a chain's config (V2 factories only).
    pub fn from_chain(chain: &ChainConfig) -> Self {
        let flashloan = match chain.flashloan_source.as_str() {
            "balancer" => Flashloan::Balancer,
            "univ2" => Flashloan::UniswapV2,
            "univ3" => Flashloan::UniswapV3,
            _ => Flashloan::None,
        };
        ArbConfig {
            base_token: chain.base_token,
            base_decimals: chain.base_decimals,
            factories: chain.discovery_factories(),
            multicall: chain.multicall,
            tick_lens: chain.tick_lens_or_default(),
            v3_word_radius: chain.v3_word_radius as i16,
            curve_pools: chain.curve_pools.clone(),
            wrappers: chain.wrapper_specs(),
            refresh_blocks: chain.refresh_blocks,
            rebasing_tokens: chain.rebasing_tokens.clone(),
            cache_path: PathBuf::from(&chain.cache_path),
            max_amount_in_whole: chain.max_amount_in_whole as u128,
            min_profit_units: chain.min_profit_units as u128,
            gas_estimate: chain.gas_estimate,
            blacklist: chain.blacklist.clone(),
            bot_address: chain.bot_address,
            v2_router: chain.v2_router(),
            v3_router: chain.v3_router(),
            weth: chain.weth,
            flashloan,
            loan_from: chain.flashloan_pool.unwrap_or(Address::ZERO),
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
    /// Block of the last periodic refresh (wrapper rates + rebasing pools).
    last_refresh: u64,
    /// Path-participating V2 pools holding a rebasing token (re-synced on tick).
    rebasing_v2: Vec<Address>,
    /// Path-participating Curve pools holding a rebasing token.
    rebasing_curve: Vec<Address>,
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
            last_refresh: 0,
            rebasing_v2: Vec::new(),
            rebasing_curve: Vec::new(),
        }
    }

    /// Periodic maintenance run every `refresh_blocks`: re-seed wrapper rates
    /// (slow drift, no event) and re-sync rebasing-pool state (rebases emit no
    /// log). Touched pools are re-evaluated on this block.
    async fn refresh_dynamic_state(&mut self) {
        // Wrapper rates.
        if !self.cfg.wrappers.is_empty() {
            let wraps = fetch_wrappers(&self.provider, &self.cfg.wrappers, V3_SEED_CONCURRENCY).await;
            for wp in &wraps {
                if let Some(idx) = self.store.index_of(&PoolId::Address(wp.share)) {
                    if self.store.pool_mut(idx).set_wrapper_rate(wp.state.rate) {
                        self.touched.insert(idx);
                    }
                }
            }
        }
        // Rebasing V2 reserves (one multicall).
        if !self.rebasing_v2.is_empty() {
            if let Ok(reserves) =
                get_v2_reserves(&self.provider, self.cfg.multicall, &self.rebasing_v2).await
            {
                for (addr, (r0, r1)) in reserves {
                    if let Some(idx) = self.store.index_of(&PoolId::Address(addr)) {
                        self.store.pool_mut(idx).set_v2_reserves(r0, r1);
                        self.touched.insert(idx);
                    }
                }
            }
        }
        // Rebasing Curve balances.
        let curve = self.rebasing_curve.clone();
        for addr in curve {
            if let Ok(bal) = fetch_curve_balances(&self.provider, addr).await {
                if let Some(idx) = self.store.index_of(&PoolId::Address(addr)) {
                    self.store.pool_mut(idx).set_curve_balances(bal);
                    self.touched.insert(idx);
                }
            }
        }
    }

    /// Whether a path touches a blacklisted token in any hop.
    fn is_blacklisted(&self, path: &ArbPath) -> bool {
        path.hops.iter().any(|h| {
            let p = self.store.pool(h.pool_idx);
            self.cfg.blacklist.contains(&p.token0) || self.cfg.blacklist.contains(&p.token1)
        })
    }

    /// Convert a profit in base-token smallest units to wei, using an in-store
    /// base/WETH V2 pool for pricing. Returns 0 when it can't be priced (the
    /// executor then falls back to a flat priority-fee tip).
    fn profit_to_wei(&self, profit_units: u128) -> u128 {
        let weth = match self.cfg.weth {
            Some(w) => w,
            None => return 0,
        };
        for &idx in self.store.pools_with_token(self.cfg.base_token) {
            let pool = self.store.pool(idx);
            if !pool.has_token(weth) {
                continue;
            }
            if let PoolState::V2(s) = &pool.state {
                let base_is_token0 = pool.token0 == self.cfg.base_token;
                let weth_per_base = reserves_to_price(
                    s.reserve0,
                    s.reserve1,
                    pool.decimals0,
                    pool.decimals1,
                    base_is_token0,
                );
                if weth_per_base <= 0.0 {
                    return 0;
                }
                let profit_base_whole =
                    profit_units as f64 / 10f64.powi(self.cfg.base_decimals as i32);
                let profit_wei = profit_base_whole * weth_per_base * 1e18;
                return if profit_wei > 0.0 { profit_wei as u128 } else { 0 };
            }
        }
        0
    }

    /// Build the on-chain hop params for a path, picking the router by each
    /// hop's pool variant. Returns `None` if a required router is unconfigured.
    fn path_params(&self, path: &ArbPath) -> Option<Vec<PathParam>> {
        path.hops
            .iter()
            .map(|h| {
                let pool = self.store.pool(h.pool_idx);
                let token_out = pool.other_token(h.token_in)?;
                let (variant, router, fee) = match pool.variant {
                    DexVariant::UniswapV3 => (1u8, self.cfg.v3_router?, pool.fee),
                    // Curve: the pool is its own "router"; pack coin indices
                    // (i<<8)|j into `fee` for the on-chain exchange(i, j, ...).
                    DexVariant::CurveStableSwap => {
                        let i: u32 = if h.token_in == pool.token0 { 0 } else { 1 };
                        let j = 1 - i;
                        let PoolId::Address(addr) = pool.id else { return None };
                        (2u8, addr, (i << 8) | j)
                    }
                    // Wrapper: the wrapper contract is its own "router"; pack
                    // (kind<<1)|dir into `fee`. token0 = share, so token_in ==
                    // token0 => unwrap/redeem (dir=1), else wrap/deposit (dir=0).
                    DexVariant::Wrapper => {
                        let kind = match &pool.state {
                            PoolState::Wrapper(w) => match w.kind {
                                WrapperKind::WstEth => 0u32,
                                WrapperKind::Erc4626 => 1u32,
                            },
                            _ => return None,
                        };
                        let dir: u32 = if h.token_in == pool.token0 { 1 } else { 0 };
                        let PoolId::Address(addr) = pool.id else { return None };
                        (3u8, addr, (kind << 1) | dir)
                    }
                    _ => (0u8, self.cfg.v2_router?, pool.fee),
                };
                Some(PathParam {
                    variant,
                    router,
                    token_in: h.token_in,
                    token_out,
                    fee,
                })
            })
            .collect()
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

        let (profit, pi, amount_in) = match best {
            Some(b) => b,
            None => return vec![],
        };
        let est_profit_wei = self.profit_to_wei(profit as u128);
        info!(
            "arb opportunity: path #{pi} amount_in={amount_in} profit={profit} base-units (~{est_profit_wei} wei)",
        );

        // Emit an executable action only if we have a deployed bot and the
        // routers required by this path's hops; otherwise detection-only.
        let path = &self.paths[pi];
        match (self.cfg.bot_address, self.path_params(path)) {
            (Some(bot_address), Some(path_params)) => {
                vec![Action::Arb(Box::new(ArbOpportunity {
                    bot_address,
                    amount_in,
                    flashloan: self.cfg.flashloan,
                    loan_from: self.cfg.loan_from,
                    path: path_params,
                    est_profit_wei,
                    target_block: next_block,
                    gas_estimate: self.cfg.gas_estimate,
                }))]
            }
            _ => {
                info!("detection-only (no bot_address/router configured); not submitting");
                vec![]
            }
        }
    }
}

#[async_trait]
impl Strategy<Event, Action> for TriangularArb {
    async fn sync_state(&mut self) -> Result<()> {
        // 1. Discover pools (cached CSV or creation-event scan across V2/V3
        //    factories, incremental since the last run).
        let pools = load_pools(
            &self.provider,
            self.cfg.multicall,
            &self.cfg.factories,
            &self.cfg.cache_path,
        )
        .await?;
        self.store = PoolStore::from_pools(pools);
        info!("initial pool count: {}", self.store.len());

        // 1b. Seed config-listed Curve pools (fully — amp/balances/fee) and add
        //     them to the store so they participate in path generation.
        if !self.cfg.curve_pools.is_empty() {
            let curve = fetch_curve_pools(&self.provider, &self.cfg.curve_pools, V3_SEED_CONCURRENCY).await;
            for cp in &curve {
                self.store.insert(Pool::new_curve(
                    cp.address,
                    cp.coin0,
                    cp.coin1,
                    cp.decimals0,
                    cp.decimals1,
                    cp.state,
                ));
            }
            info!("seeded {} / {} Curve pools", curve.len(), self.cfg.curve_pools.len());
        }

        // 1c. Seed config-listed wrapper/vault conversions (wstETH, ERC-4626) as
        //     synthetic share<->asset hops, and add them to the store.
        if !self.cfg.wrappers.is_empty() {
            let wraps = fetch_wrappers(&self.provider, &self.cfg.wrappers, V3_SEED_CONCURRENCY).await;
            for wp in &wraps {
                self.store.insert(Pool::new_wrapper(
                    wp.share,
                    wp.share,
                    wp.asset,
                    wp.decimals_share,
                    wp.decimals_asset,
                    wp.state,
                ));
            }
            info!("seeded {} / {} wrappers", wraps.len(), self.cfg.wrappers.len());
        }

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

        // 3b. Flag path-participating pools that hold a rebasing token — their
        //     balances drift without a log, so they're re-synced on the refresh
        //     tick instead of being warm-updated.
        self.rebasing_v2.clear();
        self.rebasing_curve.clear();
        if !self.cfg.rebasing_tokens.is_empty() {
            let rb: HashSet<Address> = self.cfg.rebasing_tokens.iter().copied().collect();
            for &idx in &needed {
                let pool = self.store.pool(idx);
                if !(rb.contains(&pool.token0) || rb.contains(&pool.token1)) {
                    continue;
                }
                let PoolId::Address(addr) = pool.id else { continue };
                match pool.variant {
                    DexVariant::UniswapV2 => self.rebasing_v2.push(addr),
                    DexVariant::CurveStableSwap => self.rebasing_curve.push(addr),
                    // V3/wrapper pools with a rebasing token aren't auto-resynced;
                    // blacklist them via `blacklist` if needed.
                    _ => warn!("rebasing token in non-V2/Curve pool {addr}; consider blacklisting"),
                }
            }
            info!(
                "tracking {} V2 + {} Curve rebasing pools for periodic resync",
                self.rebasing_v2.len(),
                self.rebasing_curve.len()
            );
        }

        // 4. Cold-seed state for the pools used by paths, split by variant:
        //    V2 reserves via one multicall; V3 slot0+liquidity+ticks concurrently.
        let mut v2_addrs: Vec<Address> = Vec::new();
        let mut v3_addrs: Vec<(Address, i32)> = Vec::new();
        for &idx in &needed {
            let pool = self.store.pool(idx);
            let PoolId::Address(addr) = pool.id else { continue };
            match pool.variant {
                DexVariant::UniswapV3 => v3_addrs.push((addr, pool.tick_spacing)),
                // Curve/wrapper pools were already fully seeded at steps 1b/1c.
                DexVariant::CurveStableSwap | DexVariant::Wrapper | DexVariant::UniswapV4 => {}
                DexVariant::UniswapV2 => v2_addrs.push(addr),
            }
        }

        // V2.
        let reserves = get_v2_reserves(&self.provider, self.cfg.multicall, &v2_addrs).await?;
        let mut v2_seeded = 0usize;
        for (addr, (r0, r1)) in reserves {
            if let Some(pool) = self.store.get_mut(&PoolId::Address(addr)) {
                pool.set_v2_reserves(r0, r1);
                v2_seeded += 1;
            }
        }

        // V3.
        let mut v3_seeded = 0usize;
        if !v3_addrs.is_empty() {
            let states = fetch_v3_states(
                &self.provider,
                self.cfg.tick_lens,
                &v3_addrs,
                self.cfg.v3_word_radius,
                V3_SEED_CONCURRENCY,
            )
            .await;
            for (addr, state) in states {
                if let Some(pool) = self.store.get_mut(&PoolId::Address(addr)) {
                    pool.set_v3_full_state(state);
                    v3_seeded += 1;
                }
            }
        }
        info!(
            "seeded state for {v2_seeded} V2 + {v3_seeded}/{} V3 pools",
            v3_addrs.len()
        );
        if self.paths.is_empty() {
            warn!("no triangular paths found — check factory/base token config");
        }
        Ok(())
    }

    async fn process_event(&mut self, event: Event) -> Vec<Action> {
        match event {
            Event::Log(log) => {
                // V2 Sync -> overwrite reserves; V3 Swap -> overwrite price/liq/tick.
                if let Some((pool, r0, r1)) = decode_v2_sync(&log) {
                    if let Some(idx) = self.store.index_of(&PoolId::Address(pool)) {
                        self.store.pool_mut(idx).set_v2_reserves(r0, r1);
                        self.touched.insert(idx);
                    }
                } else if let Some((pool, sqrt_price, liquidity, tick)) = decode_v3_swap(&log) {
                    if let Some(idx) = self.store.index_of(&PoolId::Address(pool)) {
                        self.store.pool_mut(idx).set_v3_state(sqrt_price, liquidity, tick);
                        self.touched.insert(idx);
                    }
                } else if let Some(pool) = decode_curve_exchange(&log) {
                    // Curve balances aren't fully recoverable from the event (admin
                    // fees), so re-fetch the two balances for the swapped pool.
                    if let Some(idx) = self.store.index_of(&PoolId::Address(pool)) {
                        if let Ok(balances) = fetch_curve_balances(&self.provider, pool).await {
                            self.store.pool_mut(idx).set_curve_balances(balances);
                            self.touched.insert(idx);
                        }
                    }
                }
                vec![]
            }
            Event::Block(block) => {
                // Periodic maintenance: re-seed wrapper rates + rebasing pools.
                if self.cfg.refresh_blocks > 0
                    && block.number.saturating_sub(self.last_refresh) >= self.cfg.refresh_blocks
                {
                    self.refresh_dynamic_state().await;
                    self.last_refresh = block.number;
                }
                self.evaluate(block.number + 1)
            }
        }
    }
}
