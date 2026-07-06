//! Pool discovery. Replaces the `cfmms`-based `pools::load_all_pools_from_v2`
//! with an alloy-native `PairCreated` log scan + Multicall3 decimals fetch, and
//! a versioned CSV cache. (`amms` is introduced in Phase 4 for V3 tick math /
//! V3 discovery; V2 is a self-contained log scan here.)
//!
//! Discovery is **incremental**: alongside the pool CSV we persist a per-factory
//! high-water block (the last block scanned) in a sidecar `.scan` file. On every
//! startup we load the cached pools, then scan each factory's `PairCreated`
//! events only from its high-water block to the current head, appending any new
//! pools to the cache. A brand-new factory added to the config (absent from the
//! sidecar) is scanned from its configured `start_block`, so its full history is
//! picked up. Deleting the pool CSV forces a full re-scan (the sidecar is
//! ignored when the CSV is missing).

use alloy::primitives::Address;
use alloy::providers::{DynProvider, Provider};
use alloy::rpc::types::Filter;
use alloy::sol_types::SolEvent;
use amm_core::pool::{DexVariant, Pool, PoolId};
use anyhow::Result;
use log::info;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::abi::IUniswapV2Factory;
use crate::multi::get_token_decimals;

/// Blocks per `get_logs` window when scanning history.
const LOG_WINDOW: u64 = 10_000;
/// CSV cache schema version — bump to invalidate stale caches.
const CACHE_VERSION: &str = "v2";

/// A V2 factory to scan: `(address, start_block, native_fee)`.
pub type V2Factory = (Address, u64, u32);

/// Load V2 pools across one or more factories, resuming from the cache and only
/// scanning `PairCreated` history newer than the last run. `fee` is the pool's
/// native encoding (300 for a 0.30% pool — see `amm_core::math::v2`).
///
/// The pool CSV and the per-factory scan high-water sidecar are kept in sync: a
/// present CSV enables incremental scanning; a missing CSV forces a full scan
/// (the sidecar is ignored so a deleted cache can't strand history).
pub async fn load_v2_pools(
    provider: &DynProvider,
    multicall: Address,
    factories: &[V2Factory],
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

    // New (pair, token0, token1, fee) tuples discovered this run.
    let mut new_pairs: Vec<(Address, Address, Address, u32)> = Vec::new();
    let mut new_tokens: BTreeSet<Address> = BTreeSet::new();

    for &(factory, from_block, fee) in factories {
        // Resume just past the high-water mark for a previously-scanned factory,
        // else scan from its configured start block. Never before `from_block`.
        let start_block = scanned_through
            .get(&factory)
            .map(|b| b.saturating_add(1))
            .unwrap_or(from_block)
            .max(from_block);
        if start_block > latest {
            scanned_through.insert(factory, latest);
            continue;
        }

        info!("scanning PairCreated for factory {factory} from {start_block} to {latest}");
        let mut start = start_block;
        while start <= latest {
            let end = (start + LOG_WINDOW - 1).min(latest);
            let filter = Filter::new()
                .address(factory)
                .event(IUniswapV2Factory::PairCreated::SIGNATURE)
                .from_block(start)
                .to_block(end);
            let logs = provider.get_logs(&filter).await?;
            for log in logs {
                if let Ok(decoded) = IUniswapV2Factory::PairCreated::decode_log(&log.inner) {
                    let (t0, t1, pair) = (decoded.token0, decoded.token1, decoded.pair);
                    // Skip pairs already in the cache (overlap or re-orged window).
                    if !known.insert(pair) {
                        continue;
                    }
                    new_tokens.insert(t0);
                    new_tokens.insert(t1);
                    new_pairs.push((pair, t0, t1, fee));
                }
            }
            start = end + 1;
        }
        scanned_through.insert(factory, latest);
    }

    if new_pairs.is_empty() {
        info!("no new pairs; {} cached pools current through block {latest}", pools.len());
        write_scan_meta(&scan_path, &scanned_through)?;
        return Ok(pools);
    }
    info!("found {} new pairs, {} new tokens", new_pairs.len(), new_tokens.len());

    let token_vec: Vec<Address> = new_tokens.into_iter().collect();
    let decimals = get_token_decimals(provider, multicall, &token_vec).await?;

    let mut added = 0usize;
    for (pair, t0, t1, fee) in new_pairs {
        if let (Some(&d0), Some(&d1)) = (decimals.get(&t0), decimals.get(&t1)) {
            pools.push(Pool::new_v2(pair, t0, t1, d0, d1, fee));
            added += 1;
        }
    }
    info!("added {added} new V2 pools; {} total", pools.len());

    write_cache(cache_path, &pools)?;
    write_scan_meta(&scan_path, &scanned_through)?;
    Ok(pools)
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

/// CSV columns: version,address,variant,token0,token1,decimals0,decimals1,fee.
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
        // Only V2 is cached/read at this phase.
        if !matches!(variant, DexVariant::UniswapV2) {
            continue;
        }
        let pool = Pool::new_v2(
            row[1].parse()?,
            row[3].parse()?,
            row[4].parse()?,
            row[5].parse()?,
            row[6].parse()?,
            row[7].parse()?,
        );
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
}
