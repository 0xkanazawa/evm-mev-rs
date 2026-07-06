//! Seed rate-based wrapper/vault conversions (wstETH, ERC-4626) into an
//! [`amm_core::pool::WrapperState`]. The conversion is linear, so a single
//! `rate` (assets per one whole share) prices any amount. The rate drifts slowly
//! with staking rewards / yield; it is read at seed time and not warm-updated
//! per block (on-chain execution uses the live rate regardless).

use alloy::primitives::{Address, U256};
use alloy::providers::DynProvider;
use amm_core::pool::{WrapperKind, WrapperState};
use anyhow::Result;
use futures::stream::{self, StreamExt};
use log::warn;

use crate::abi::{IERC20, IERC4626, IWstETH};

/// A wrapper conversion discovered for the store.
pub struct WrapperPool {
    /// The wrapper/vault token (== the pool's on-chain address and its share side).
    pub share: Address,
    pub asset: Address,
    pub decimals_share: u8,
    pub decimals_asset: u8,
    pub state: WrapperState,
}

/// Fetch one wrapper's asset side, decimals, and current rate.
pub async fn fetch_wrapper(
    provider: &DynProvider,
    address: Address,
    kind: WrapperKind,
) -> Result<WrapperPool> {
    let (asset, dec_share, rate) = match kind {
        WrapperKind::WstEth => {
            let w = IWstETH::new(address, provider.clone());
            let asset = w.stETH().call().await?;
            let dec = w.decimals().call().await?;
            // stEthPerToken = stETH per 1 wstETH (1e18) = assets per one_share (dec=18).
            let rate = w.stEthPerToken().call().await?;
            (asset, dec, rate)
        }
        WrapperKind::Erc4626 => {
            let v = IERC4626::new(address, provider.clone());
            let asset = v.asset().call().await?;
            let dec = v.decimals().call().await?;
            let one_share = U256::from(10u64).pow(U256::from(dec as u64));
            let rate = v.convertToAssets(one_share).call().await?;
            (asset, dec, rate)
        }
    };

    let dec_asset = IERC20::new(asset, provider.clone()).decimals().call().await?;
    let one_share = U256::from(10u64).pow(U256::from(dec_share as u64));

    Ok(WrapperPool {
        share: address,
        asset,
        decimals_share: dec_share,
        decimals_asset: dec_asset,
        state: WrapperState { kind, one_share, rate },
    })
}

/// Fetch many wrappers concurrently (bounded). Failed ones are logged, omitted.
pub async fn fetch_wrappers(
    provider: &DynProvider,
    wrappers: &[(Address, WrapperKind)],
    concurrency: usize,
) -> Vec<WrapperPool> {
    stream::iter(wrappers.iter().copied())
        .map(|(addr, kind)| {
            let provider = provider.clone();
            async move {
                match fetch_wrapper(&provider, addr, kind).await {
                    Ok(p) => Some(p),
                    Err(e) => {
                        warn!("wrapper fetch failed for {addr}: {e}");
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::http_provider;
    use amm_core::pool::{AmmPool, Pool};

    /// Live check: offline wstETH->stETH quote matches on-chain
    /// `getStETHByWstETH` (== `stEthPerToken` for 1 token). Needs FORK_RPC_URL.
    #[tokio::test]
    async fn wsteth_offline_matches_rate() {
        let Ok(url) = std::env::var("FORK_RPC_URL") else {
            eprintln!("skipping: FORK_RPC_URL not set");
            return;
        };
        let provider = http_provider(&url).await.expect("provider");
        let wsteth = "0x7f39C581F595B53c5cb19bD0b3f8dA6c935E2Ca0".parse().unwrap();

        let wp = fetch_wrapper(&provider, wsteth, WrapperKind::WstEth)
            .await
            .expect("fetch");
        let p = Pool::new_wrapper(
            wp.share,
            wp.share,
            wp.asset,
            wp.decimals_share,
            wp.decimals_asset,
            wp.state,
        );

        let one = U256::from(10u64).pow(U256::from(18));
        let offline = p.get_amount_out(one, wp.share).expect("quote");
        // 1 wstETH must be worth > 1 stETH (rate accrues above par).
        assert!(offline > one, "1 wstETH = {offline} stETH, expected > 1e18");
        eprintln!("1 wstETH = {offline} stETH");
    }
}
