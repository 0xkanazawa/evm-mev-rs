//! Fetch a Uniswap V3 pool's live state — `slot0`, `liquidity`, and the
//! initialized ticks around the current price (via the canonical TickLens) —
//! into an [`amm_core::pool::V3State`] the offline math can simulate.

use alloy::primitives::{address, Address, U256};
use alloy::providers::DynProvider;
use amm_core::pool::V3State;
use anyhow::Result;
use futures::stream::{self, StreamExt};
use log::warn;
use std::collections::BTreeMap;

use crate::abi::{ITickLens, IUniswapV3Pool};

/// Canonical Uniswap V3 TickLens (Ethereum mainnet). Other chains configure
/// their own via `ChainConfig::tick_lens`.
pub const TICK_LENS: Address = address!("bfd8137f7d1516D3ea5cA83523914859ec47F573");

/// Fetch V3 state for `pool`, loading initialized ticks for `±word_radius`
/// bitmap words around the current tick (enough for small/medium trades).
/// `lens` is the chain's TickLens deployment.
pub async fn fetch_v3_state(
    provider: &DynProvider,
    lens: Address,
    pool: Address,
    tick_spacing: i32,
    word_radius: i16,
) -> Result<V3State> {
    let v3 = IUniswapV3Pool::new(pool, provider.clone());
    let slot0 = v3.slot0().call().await?;
    let liquidity = v3.liquidity().call().await?;

    let sqrt_price_x96 = U256::from(slot0.sqrtPriceX96);
    let tick: i32 = slot0.tick.as_i32();

    // Compressed tick index -> bitmap word (floor division for negatives).
    let compressed = if tick < 0 && tick % tick_spacing != 0 {
        tick / tick_spacing - 1
    } else {
        tick / tick_spacing
    };
    let current_word = (compressed >> 8) as i16;

    let lens = ITickLens::new(lens, provider.clone());
    let mut ticks: BTreeMap<i32, i128> = BTreeMap::new();
    for w in (current_word - word_radius)..=(current_word + word_radius) {
        let populated = lens.getPopulatedTicksInWord(pool, w).call().await?;
        for pt in populated {
            ticks.insert(pt.tick.as_i32(), pt.liquidityNet);
        }
    }

    Ok(V3State {
        sqrt_price_x96,
        liquidity,
        tick,
        ticks,
    })
}

/// Concurrently seed V3 state for many pools (`(pool, tick_spacing)`), bounded to
/// `concurrency` in-flight fetches. Pools whose fetch fails are logged and
/// omitted (they simply stay unpriced until the next sync). Returns only the
/// successful `(pool, state)` pairs.
pub async fn fetch_v3_states(
    provider: &DynProvider,
    lens: Address,
    pools: &[(Address, i32)],
    word_radius: i16,
    concurrency: usize,
) -> Vec<(Address, V3State)> {
    stream::iter(pools.iter().copied())
        .map(|(pool, tick_spacing)| {
            let provider = provider.clone();
            async move {
                match fetch_v3_state(&provider, lens, pool, tick_spacing, word_radius).await {
                    Ok(state) => Some((pool, state)),
                    Err(e) => {
                        warn!("v3 seed failed for {pool}: {e}");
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
    use crate::abi::IQuoterV2;
    use crate::provider::http_provider;
    use alloy::primitives::address;
    use amm_core::pool::{AmmPool, Pool};

    /// Live-chain verification: our offline V3 `get_amount_out` must match
    /// Uniswap's on-chain QuoterV2 for a real pool. Runs only with FORK_RPC_URL.
    #[tokio::test]
    async fn v3_offline_matches_onchain_quoter() {
        let Ok(url) = std::env::var("FORK_RPC_URL") else {
            eprintln!("skipping: FORK_RPC_URL not set");
            return;
        };
        let provider = http_provider(&url).await.expect("provider");

        // USDC/WETH 0.05% pool (mainnet). USDC = token0, WETH = token1.
        let pool = address!("88e6A0c2dDD26FEEb64F039a2c41296FcB3f5640");
        let usdc = address!("A0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48");
        let weth = address!("C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2");
        let fee: u32 = 500;
        let tick_spacing = 10;

        let state = fetch_v3_state(&provider, TICK_LENS, pool, tick_spacing, 8)
            .await
            .expect("fetch v3 state");
        assert!(!state.ticks.is_empty(), "expected some initialized ticks");

        let p = Pool::new_v3(pool, usdc, weth, 6, 18, fee, tick_spacing, state);

        // 1,000 USDC in (token0 -> token1 = zeroForOne).
        let amount_in = U256::from(1_000_000_000u64); // 1000 * 1e6
        let offline = p.get_amount_out(amount_in, usdc).expect("offline quote");

        // On-chain QuoterV2.
        let quoter = IQuoterV2::new(
            address!("61fFE014bA17989E743c5F6cB21bF9697530B21e"),
            provider.clone(),
        );
        let params = IQuoterV2::QuoteExactInputSingleParams {
            tokenIn: usdc,
            tokenOut: weth,
            amountIn: amount_in,
            fee: alloy::primitives::aliases::U24::from(fee),
            sqrtPriceLimitX96: alloy::primitives::aliases::U160::ZERO,
        };
        let onchain = quoter
            .quoteExactInputSingle(params)
            .call()
            .await
            .expect("quoter call")
            .amountOut;

        // Compare within 0.5% (tick data is bounded to ±8 words).
        let (o, c) = (
            offline.to::<u128>() as f64,
            onchain.to::<u128>() as f64,
        );
        let rel_err = (o - c).abs() / c;
        eprintln!("offline={o} onchain={c} rel_err={rel_err:.6}");
        assert!(rel_err < 0.005, "offline {o} vs onchain {c} (rel_err {rel_err})");
    }
}
