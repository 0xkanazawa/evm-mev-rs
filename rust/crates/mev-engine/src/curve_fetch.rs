//! Fetch a Curve StableSwap **2-coin plain pool**'s live state into an
//! [`amm_core::pool::CurveState`] the offline `get_dy` can price. Pools with 3+
//! coins, an ETH-sentinel coin, or a coin with >18 decimals are unsupported and
//! skipped (returns `None`).

use alloy::primitives::{address, Address, U256};
use alloy::providers::DynProvider;
use amm_core::pool::CurveState;
use anyhow::Result;
use futures::stream::{self, StreamExt};
use log::warn;

use crate::abi::{ICurvePool, IERC20};

/// Curve's ETH sentinel address (used by pools that hold native ETH).
const ETH_SENTINEL: Address = address!("EeeeeEeeeEeEeeEeEeEeeEEEeeeeEeeeeeeeEEeE");

/// Static + dynamic state discovered for one Curve pool.
pub struct CurvePool {
    pub address: Address,
    pub coin0: Address,
    pub coin1: Address,
    pub decimals0: u8,
    pub decimals1: u8,
    pub state: CurveState,
}

/// Fetch one Curve pool, or `None` if it isn't a supported 2-coin plain ERC20
/// pool. `amp` is stored precise (`A() * 100`).
pub async fn fetch_curve_pool(provider: &DynProvider, pool: Address) -> Result<Option<CurvePool>> {
    let c = ICurvePool::new(pool, provider.clone());

    // Reject 3+ coin pools: coins(2) must revert on a 2-coin pool.
    if c.coins(U256::from(2)).call().await.is_ok() {
        warn!("curve pool {pool}: 3+ coins unsupported, skipping");
        return Ok(None);
    }

    let coin0 = c.coins(U256::from(0)).call().await?;
    let coin1 = c.coins(U256::from(1)).call().await?;
    if coin0 == ETH_SENTINEL || coin1 == ETH_SENTINEL {
        warn!("curve pool {pool}: native-ETH coin unsupported, skipping");
        return Ok(None);
    }

    let dec0 = IERC20::new(coin0, provider.clone()).decimals().call().await?;
    let dec1 = IERC20::new(coin1, provider.clone()).decimals().call().await?;
    if dec0 > 18 || dec1 > 18 {
        warn!("curve pool {pool}: coin decimals >18 unsupported, skipping");
        return Ok(None);
    }

    let bal0 = c.balances(U256::from(0)).call().await?;
    let bal1 = c.balances(U256::from(1)).call().await?;
    let a = c.A().call().await?;
    let fee = c.fee().call().await?;

    let pm = |d: u8| U256::from(10u64).pow(U256::from(18 - d as u64));
    let state = CurveState {
        amp: a * U256::from(100), // precise = A() * A_PRECISION
        balances: [bal0, bal1],
        precision_mul: [pm(dec0), pm(dec1)],
        fee,
    };
    Ok(Some(CurvePool {
        address: pool,
        coin0,
        coin1,
        decimals0: dec0,
        decimals1: dec1,
        state,
    }))
}

/// Fetch many Curve pools concurrently (bounded). Unsupported/failed pools are
/// logged and omitted.
pub async fn fetch_curve_pools(
    provider: &DynProvider,
    pools: &[Address],
    concurrency: usize,
) -> Vec<CurvePool> {
    stream::iter(pools.iter().copied())
        .map(|pool| {
            let provider = provider.clone();
            async move {
                match fetch_curve_pool(&provider, pool).await {
                    Ok(p) => p,
                    Err(e) => {
                        warn!("curve fetch failed for {pool}: {e}");
                        None
                    }
                }
            }
        })
        .buffer_unordered(concurrency.max(1))
        .filter_map(|x| async move { x })
        .collect()
        .await
}

/// Fetch just the two coin balances of a Curve pool (warm-update path after a
/// `TokenExchange`).
pub async fn fetch_curve_balances(provider: &DynProvider, pool: Address) -> Result<[U256; 2]> {
    let c = ICurvePool::new(pool, provider.clone());
    let bal0 = c.balances(U256::from(0)).call().await?;
    let bal1 = c.balances(U256::from(1)).call().await?;
    Ok([bal0, bal1])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::http_provider;
    use amm_core::pool::{AmmPool, Pool};

    /// Live-chain check: our offline Curve `get_amount_out` must match the
    /// pool's on-chain `get_dy`. Runs only with FORK_RPC_URL.
    #[tokio::test]
    async fn curve_offline_matches_onchain_get_dy() {
        let Ok(url) = std::env::var("FORK_RPC_URL") else {
            eprintln!("skipping: FORK_RPC_URL not set");
            return;
        };
        let provider = http_provider(&url).await.expect("provider");

        // stETH/ETH is ETH-based; use a 2-coin ERC20 stable pool instead:
        // Curve stETH? no. Use the FRAX/USDC (crvFRAX) 2-coin plain pool.
        let pool = address!("DcEF968d416a41Cdac0ED8702fAC8128A64241A2"); // FRAX/USDC
        let fetched = fetch_curve_pool(&provider, pool)
            .await
            .expect("fetch")
            .expect("supported 2-coin pool");

        let p = Pool::new_curve(
            fetched.address,
            fetched.coin0,
            fetched.coin1,
            fetched.decimals0,
            fetched.decimals1,
            fetched.state,
        );

        // 100k of coin0 in.
        let dx = U256::from(100_000u64) * U256::from(10u64).pow(U256::from(fetched.decimals0 as u64));
        let offline = p.get_amount_out(dx, fetched.coin0).expect("offline quote");

        let onchain = ICurvePool::new(pool, provider.clone())
            .get_dy(0, 1, dx)
            .call()
            .await
            .expect("get_dy");

        let (o, c) = (offline.to::<u128>() as f64, onchain.to::<u128>() as f64);
        let rel_err = (o - c).abs() / c;
        eprintln!("offline={o} onchain={c} rel_err={rel_err:.9}");
        assert!(rel_err < 1e-6, "offline {o} vs onchain {c} (rel_err {rel_err})");
    }
}
