//! Pool discovery. Replaces the `cfmms`-based `pools::load_all_pools_from_v2`
//! with an alloy-native `PairCreated` log scan + Multicall3 decimals fetch, and
//! a versioned CSV cache. (`amms` is introduced in Phase 4 for V3 tick math /
//! V3 discovery; V2 is a self-contained log scan here.)

use alloy::primitives::Address;
use alloy::providers::{DynProvider, Provider};
use alloy::rpc::types::Filter;
use alloy::sol_types::SolEvent;
use amm_core::pool::{DexVariant, Pool};
use anyhow::Result;
use log::info;
use std::collections::BTreeSet;
use std::path::Path;

use crate::abi::IUniswapV2Factory;
use crate::multi::get_token_decimals;

/// Blocks per `get_logs` window when scanning history.
const LOG_WINDOW: u64 = 10_000;
/// CSV cache schema version — bump to invalidate stale caches.
const CACHE_VERSION: &str = "v2";

/// A V2 factory to scan: `(address, start_block, native_fee)`.
pub type V2Factory = (Address, u64, u32);

/// Load V2 pools across one or more factories, using `cache_path` if present,
/// else scanning each factory's `PairCreated` history and seeding token
/// decimals via a single multicall. `fee` is the pool's native encoding (300
/// for a 0.30% pool — see `amm_core::math::v2`).
pub async fn load_v2_pools(
    provider: &DynProvider,
    multicall: Address,
    factories: &[V2Factory],
    cache_path: &Path,
) -> Result<Vec<Pool>> {
    if cache_path.exists() {
        let pools = read_cache(cache_path)?;
        info!("loaded {} pools from cache {}", pools.len(), cache_path.display());
        return Ok(pools);
    }

    let latest = provider.get_block_number().await?;

    // (pair, token0, token1, fee) tuples across all factories.
    let mut pairs: Vec<(Address, Address, Address, u32)> = Vec::new();
    let mut tokens: BTreeSet<Address> = BTreeSet::new();

    for &(factory, from_block, fee) in factories {
        info!("scanning PairCreated for factory {factory} from {from_block} to {latest}");
        let mut start = from_block;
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
                    tokens.insert(t0);
                    tokens.insert(t1);
                    pairs.push((pair, t0, t1, fee));
                }
            }
            start = end + 1;
        }
    }
    info!("found {} pairs, {} unique tokens", pairs.len(), tokens.len());

    let token_vec: Vec<Address> = tokens.into_iter().collect();
    let decimals = get_token_decimals(provider, multicall, &token_vec).await?;

    let pools: Vec<Pool> = pairs
        .into_iter()
        .filter_map(|(pair, t0, t1, fee)| {
            let d0 = *decimals.get(&t0)?;
            let d1 = *decimals.get(&t1)?;
            Some(Pool::new_v2(pair, t0, t1, d0, d1, fee))
        })
        .collect();
    info!("built {} V2 pools with known decimals", pools.len());

    write_cache(cache_path, &pools)?;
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
