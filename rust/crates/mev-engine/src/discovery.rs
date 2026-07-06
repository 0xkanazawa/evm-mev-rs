//! Pool discovery. Replaces the `cfmms`-based `pools::load_all_pools_from_v2`
//! with an alloy-native factory-event log scan + Multicall3 decimals fetch, and
//! a versioned CSV cache. Handles both **V2** (`PairCreated`) and **V3**
//! (`PoolCreated`) factories; V3 pools carry their per-pool fee tier and tick
//! spacing from the event (live tick/price state is seeded separately by the
//! strategy via [`crate::v3_fetch`]).
//!
//! Discovery is **incremental**: alongside the pool CSV we persist a per-factory
//! high-water block (the last block scanned) in a sidecar `.scan` file. On every
//! startup we load the cached pools, then scan each factory's creation events
//! only from its high-water block to the current head, appending any new pools to
//! the cache. A brand-new factory added to the config (absent from the sidecar)
//! is scanned from its configured `start_block`, so its full history is picked
//! up. Deleting the pool CSV forces a full re-scan (the sidecar is ignored when
//! the CSV is missing).

use alloy::primitives::Address;
use alloy::providers::{DynProvider, Provider};
use alloy::rpc::types::Filter;
use alloy::sol_types::SolEvent;
use amm_core::pool::{DexVariant, Pool, PoolId, V3State};
use anyhow::Result;
use log::info;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::abi::{IUniswapV2Factory, IUniswapV3Factory};
use crate::multi::get_token_decimals;

/// Blocks per `get_logs` window when scanning history.
const LOG_WINDOW: u64 = 10_000;
/// CSV cache schema version — bump to invalidate stale caches. `v3` adds the
/// `variant`/`tick_spacing` columns needed to cache V3 pools alongside V2.
const CACHE_VERSION: &str = "v3";

/// A factory to scan for pools.
#[derive(Debug, Clone, Copy)]
pub struct Factory {
    pub address: Address,
    pub variant: DexVariant,
    /// First block to scan for a never-seen factory.
    pub start_block: u64,
    /// V2 native fee encoding (300 = 0.30%). Ignored for V3 (per-pool from event).
    pub fee: u32,
}

/// A pool discovered this run, before decimals are attached.
struct NewPool {
    address: Address,
    variant: DexVariant,
    token0: Address,
    token1: Address,
    fee: u32,
    tick_spacing: i32,
}

/// Load pools across one or more V2/V3 factories, resuming from the cache and
/// only scanning creation events newer than the last run.
///
/// The pool CSV and the per-factory scan high-water sidecar are kept in sync: a
/// present CSV enables incremental scanning; a missing CSV forces a full scan
/// (the sidecar is ignored so a deleted cache can't strand history).
pub async fn load_pools(
    provider: &DynProvider,
    multicall: Address,
    factories: &[Factory],
    cache_path: &Path,
) -> Result<Vec<Pool>> {
    let scan_path = scan_meta_path(cache_path);

    // Resume from cache only when the pool CSV exists; otherwise start fresh so a
    // deleted CSV re-scans full history regardless of a stale sidecar.
    let (mut pools, mut scanned_through) = if cache_path.exists() {
        let pools = read_cache(cache_path)?;
        let meta = read_scan_meta(&scan_path).unwrap_or_default();
        info!("loaded {} pools from cache {}", pools.len(), cache_path.display());
        (pools, meta)
    } else {
        (Vec::new(), HashMap::new())
    };

    let latest = provider.get_block_number().await?;

    // Addresses already known (from cache), to dedup incremental finds.
    let mut known: HashSet<Address> = pools
        .iter()
        .filter_map(|p| match p.id {
            PoolId::Address(a) => Some(a),
            PoolId::Hash(_) => None,
        })
        .collect();

    let mut new_pools: Vec<NewPool> = Vec::new();
    let mut new_tokens: BTreeSet<Address> = BTreeSet::new();

    for factory in factories {
        // Resume just past the high-water mark for a previously-scanned factory,
        // else scan from its configured start block. Never before `start_block`.
        let start_block = scanned_through
            .get(&factory.address)
            .map(|b| b.saturating_add(1))
            .unwrap_or(factory.start_block)
            .max(factory.start_block);
        if start_block > latest {
            scanned_through.insert(factory.address, latest);
            continue;
        }

        match factory.variant {
            DexVariant::UniswapV2 => {
                scan_v2(provider, factory, start_block, latest, &mut known, &mut new_pools, &mut new_tokens)
                    .await?;
            }
            DexVariant::UniswapV3 => {
                scan_v3(provider, factory, start_block, latest, &mut known, &mut new_pools, &mut new_tokens)
                    .await?;
            }
            // V4 is a scaffold; Curve pools are config-listed, not factory-scanned.
            DexVariant::UniswapV4 | DexVariant::CurveStableSwap | DexVariant::Wrapper => {
                info!("no factory scan for {:?}; skipping {}", factory.variant, factory.address);
                continue; // don't advance the high-water mark for an unscanned variant
            }
        }
        scanned_through.insert(factory.address, latest);
    }

    if new_pools.is_empty() {
        info!("no new pools; {} cached pools current through block {latest}", pools.len());
        write_scan_meta(&scan_path, &scanned_through)?;
        return Ok(pools);
    }
    info!("found {} new pools, {} new tokens", new_pools.len(), new_tokens.len());

    let token_vec: Vec<Address> = new_tokens.into_iter().collect();
    let decimals = get_token_decimals(provider, multicall, &token_vec).await?;

    let (mut v2, mut v3) = (0usize, 0usize);
    for np in new_pools {
        let (Some(&d0), Some(&d1)) = (decimals.get(&np.token0), decimals.get(&np.token1)) else {
            continue;
        };
        match np.variant {
            DexVariant::UniswapV2 => {
                pools.push(Pool::new_v2(np.address, np.token0, np.token1, d0, d1, np.fee));
                v2 += 1;
            }
            DexVariant::UniswapV3 => {
                // Empty state; live slot0/liquidity/ticks are seeded by the strategy.
                pools.push(Pool::new_v3(
                    np.address,
                    np.token0,
                    np.token1,
                    d0,
                    d1,
                    np.fee,
                    np.tick_spacing,
                    V3State::default(),
                ));
                v3 += 1;
            }
            DexVariant::UniswapV4 | DexVariant::CurveStableSwap | DexVariant::Wrapper => {}
        }
    }
    info!("added {v2} V2 + {v3} V3 pools; {} total", pools.len());

    write_cache(cache_path, &pools)?;
    write_scan_meta(&scan_path, &scanned_through)?;
    Ok(pools)
}

/// Scan a V2 factory's `PairCreated` events in `[start_block, latest]`, pushing
/// not-yet-known pairs into `new_pools`/`new_tokens`.
#[allow(clippy::too_many_arguments)]
async fn scan_v2(
    provider: &DynProvider,
    factory: &Factory,
    start_block: u64,
    latest: u64,
    known: &mut HashSet<Address>,
    new_pools: &mut Vec<NewPool>,
    new_tokens: &mut BTreeSet<Address>,
) -> Result<()> {
    info!("scanning V2 PairCreated for factory {} from {start_block} to {latest}", factory.address);
    let mut start = start_block;
    while start <= latest {
        let end = (start + LOG_WINDOW - 1).min(latest);
        let filter = Filter::new()
            .address(factory.address)
            .event(IUniswapV2Factory::PairCreated::SIGNATURE)
            .from_block(start)
            .to_block(end);
        for log in provider.get_logs(&filter).await? {
            if let Ok(d) = IUniswapV2Factory::PairCreated::decode_log(&log.inner) {
                if !known.insert(d.pair) {
                    continue; // overlap or re-orged window
                }
                new_tokens.insert(d.token0);
                new_tokens.insert(d.token1);
                new_pools.push(NewPool {
                    address: d.pair,
                    variant: DexVariant::UniswapV2,
                    token0: d.token0,
                    token1: d.token1,
                    fee: factory.fee,
                    tick_spacing: 0,
                });
            }
        }
        start = end + 1;
    }
    Ok(())
}

/// Scan a V3 factory's `PoolCreated` events in `[start_block, latest]`. Each
/// event carries the pool's own fee tier and tick spacing.
#[allow(clippy::too_many_arguments)]
async fn scan_v3(
    provider: &DynProvider,
    factory: &Factory,
    start_block: u64,
    latest: u64,
    known: &mut HashSet<Address>,
    new_pools: &mut Vec<NewPool>,
    new_tokens: &mut BTreeSet<Address>,
) -> Result<()> {
    info!("scanning V3 PoolCreated for factory {} from {start_block} to {latest}", factory.address);
    let mut start = start_block;
    while start <= latest {
        let end = (start + LOG_WINDOW - 1).min(latest);
        let filter = Filter::new()
            .address(factory.address)
            .event(IUniswapV3Factory::PoolCreated::SIGNATURE)
            .from_block(start)
            .to_block(end);
        for log in provider.get_logs(&filter).await? {
            if let Ok(d) = IUniswapV3Factory::PoolCreated::decode_log(&log.inner) {
                if !known.insert(d.pool) {
                    continue;
                }
                new_tokens.insert(d.token0);
                new_tokens.insert(d.token1);
                new_pools.push(NewPool {
                    address: d.pool,
                    variant: DexVariant::UniswapV3,
                    token0: d.token0,
                    token1: d.token1,
                    fee: d.fee.to::<u32>(),
                    tick_spacing: d.tickSpacing.as_i32(),
                });
            }
        }
        start = end + 1;
    }
    Ok(())
}

/// V4 pool discovery (SCAFFOLD, Phase 5). A full implementation scans the
/// singleton `PoolManager`'s `Initialize(id, currency0, currency1, fee,
/// tickSpacing, hooks, sqrtPriceX96, tick)` events to collect `poolId`s +
/// `PoolKey`s (keying pools by [`amm_core::pool::PoolId::Hash`]). Deferred: V4
/// pricing is REVM-only and the on-chain executor is a skeleton
/// (`contracts/src/V4ArbExecutor.sol`), so discovery returns nothing for now.
pub async fn load_v4_pools(
    _provider: &DynProvider,
    _pool_manager: Address,
    _from_block: u64,
) -> Result<Vec<Pool>> {
    info!("V4 discovery is a scaffold; skipping (see V4ArbExecutor.sol)");
    Ok(Vec::new())
}

/// Sidecar path holding per-factory scan high-water marks, next to the pool CSV
/// (e.g. `.cached-pools-ethereum.csv` -> `.cached-pools-ethereum.scan`).
fn scan_meta_path(cache_path: &Path) -> PathBuf {
    cache_path.with_extension("scan")
}

/// Read `factory,block` rows into a map. Missing/unreadable file -> empty map
/// (a full scan). Its `CACHE_VERSION` header pins it to the CSV schema.
fn read_scan_meta(path: &Path) -> Result<HashMap<Address, u64>> {
    if !path.exists() {
        return Ok(HashMap::new());
    }
    let mut r = csv::Reader::from_path(path)?;
    let mut out = HashMap::new();
    for row in r.records() {
        let row = row?;
        if row.get(0) != Some(CACHE_VERSION) {
            // Stale sidecar: ignore and re-derive by scanning from start blocks.
            return Ok(HashMap::new());
        }
        out.insert(row[1].parse()?, row[2].parse()?);
    }
    Ok(out)
}

/// CSV columns: version,factory,scanned_through_block.
fn write_scan_meta(path: &Path, marks: &HashMap<Address, u64>) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    let mut w = csv::Writer::from_path(path)?;
    w.write_record(["version", "factory", "scanned_through"])?;
    for (factory, block) in marks {
        w.write_record([CACHE_VERSION, &format!("{factory:?}"), &block.to_string()])?;
    }
    w.flush()?;
    Ok(())
}

/// CSV columns: version,address,variant,token0,token1,decimals0,decimals1,fee,tick_spacing.
/// Only static metadata is cached — live V2 reserves / V3 slot0+ticks are seeded
/// from chain on every run.
fn write_cache(path: &Path, pools: &[Pool]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    let mut w = csv::Writer::from_path(path)?;
    w.write_record([
        "version",
        "address",
        "variant",
        "token0",
        "token1",
        "decimals0",
        "decimals1",
        "fee",
        "tick_spacing",
    ])?;
    for p in pools {
        let addr = match p.id {
            amm_core::pool::PoolId::Address(a) => format!("{a:?}"),
            amm_core::pool::PoolId::Hash(h) => format!("{h:?}"),
        };
        w.write_record([
            CACHE_VERSION,
            &addr,
            &p.variant.tag().to_string(),
            &format!("{:?}", p.token0),
            &format!("{:?}", p.token1),
            &p.decimals0.to_string(),
            &p.decimals1.to_string(),
            &p.fee.to_string(),
            &p.tick_spacing.to_string(),
        ])?;
    }
    w.flush()?;
    Ok(())
}

fn read_cache(path: &Path) -> Result<Vec<Pool>> {
    let mut r = csv::Reader::from_path(path)?;
    let mut pools = Vec::new();
    for row in r.records() {
        let row = row?;
        if row.get(0) != Some(CACHE_VERSION) {
            anyhow::bail!("stale pool cache (want {CACHE_VERSION}); delete {}", path.display());
        }
        let variant = DexVariant::from_tag(row[2].parse()?)
            .ok_or_else(|| anyhow::anyhow!("bad variant tag"))?;
        let pool = match variant {
            DexVariant::UniswapV2 => Pool::new_v2(
                row[1].parse()?,
                row[3].parse()?,
                row[4].parse()?,
                row[5].parse()?,
                row[6].parse()?,
                row[7].parse()?,
            ),
            DexVariant::UniswapV3 => Pool::new_v3(
                row[1].parse()?,
                row[3].parse()?,
                row[4].parse()?,
                row[5].parse()?,
                row[6].parse()?,
                row[7].parse()?,
                row[8].parse()?,
                V3State::default(),
            ),
            // V4 (scaffold) and Curve (config-listed, seeded fresh) are not cached.
            DexVariant::UniswapV4 | DexVariant::CurveStableSwap | DexVariant::Wrapper => continue,
        };
        pools.push(pool);
    }
    Ok(pools)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy::primitives::address;

    #[test]
    fn scan_meta_path_is_sidecar_of_cache() {
        let p = scan_meta_path(Path::new("config/.cached-pools-ethereum.csv"));
        assert_eq!(p, PathBuf::from("config/.cached-pools-ethereum.scan"));
    }

    #[test]
    fn scan_meta_round_trips_and_stale_version_resets() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!("mev_scan_meta_{}.scan", std::process::id()));
        let factory = address!("5C69bEe701ef814a2B6a3EDD4B1652CB9cc5aA6f");

        let mut marks = HashMap::new();
        marks.insert(factory, 21_000_000u64);
        write_scan_meta(&path, &marks).unwrap();

        let read = read_scan_meta(&path).unwrap();
        assert_eq!(read.get(&factory), Some(&21_000_000));

        // A sidecar whose version doesn't match the CSV schema is ignored, so
        // discovery falls back to scanning from each factory's start block.
        std::fs::write(&path, "version,factory,scanned_through\nOLD,0x00,1\n").unwrap();
        assert!(read_scan_meta(&path).unwrap().is_empty());

        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn cache_round_trips_v2_and_v3_pools() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!("mev_pool_cache_{}.csv", std::process::id()));

        let v2 = Pool::new_v2(
            address!("B4e16d0168e52d35CaCD2c6185b44281Ec28C9Dc"), // USDC/WETH V2
            address!("A0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48"),
            address!("C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2"),
            6,
            18,
            300,
        );
        let v3 = Pool::new_v3(
            address!("88e6A0c2dDD26FEEb64F039a2c41296FcB3f5640"), // USDC/WETH V3 0.05%
            address!("A0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48"),
            address!("C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2"),
            6,
            18,
            500,
            10,
            V3State::default(),
        );

        write_cache(&path, &[v2, v3]).unwrap();
        let read = read_cache(&path).unwrap();
        assert_eq!(read.len(), 2);
        assert_eq!(read[0].variant, DexVariant::UniswapV2);
        assert_eq!(read[1].variant, DexVariant::UniswapV3);
        assert_eq!(read[1].fee, 500);
        assert_eq!(read[1].tick_spacing, 10);

        std::fs::remove_file(&path).ok();
    }
}
