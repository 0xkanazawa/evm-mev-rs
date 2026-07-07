//! Uniswap V4 pricing oracle. V4 pools live in the singleton `PoolManager` with
//! flash accounting and optional hooks, so there is no closed-form offline quote
//! (this is why [`amm_core::pool::AmmPool::get_amount_out`] returns `None` for
//! `PoolState::V4`). Instead we price a V4 swap by calling the canonical **V4
//! Quoter** inside a head-forked REVM DB ([`crate::revm_sim::call_view_revm`]) —
//! exact, hook-aware, and requiring no on-chain quoter round-trip per candidate
//! once state is cached.
//!
//! Strategy-level V4 discovery (scanning `PoolManager` `Initialize` events into
//! `PoolKey`s) is still deferred — this module is the pricing half of that work.

use alloy::primitives::{address, aliases::U24, Address, Bytes, U256};
use alloy::providers::DynProvider;
use alloy::sol_types::SolCall;
use anyhow::Result;

use crate::abi::IV4Quoter;
use crate::revm_sim::call_view_revm;

/// Canonical Uniswap V4 Quoter (Ethereum mainnet).
pub const V4_QUOTER: Address = address!("52F0E24D1c21C8A0cB1e5a5dD6198556BD9E1203");

/// A V4 pool identity. `currency0 < currency1`; native ETH is the zero address.
#[derive(Debug, Clone, Copy)]
pub struct V4PoolKey {
    pub currency0: Address,
    pub currency1: Address,
    pub fee: u32,
    pub tick_spacing: i32,
    pub hooks: Address,
}

impl V4PoolKey {
    fn to_abi(self) -> IV4Quoter::PoolKey {
        IV4Quoter::PoolKey {
            currency0: self.currency0,
            currency1: self.currency1,
            fee: U24::from(self.fee),
            tickSpacing: self.tick_spacing.try_into().unwrap_or_default(),
            hooks: self.hooks,
        }
    }
}

/// Quote `exactAmount` in of the pool's input side (`zero_for_one` = currency0 ->
/// currency1) via the V4 Quoter, executed in a forked REVM DB. Returns the exact
/// output amount. `hook_data` is empty for hookless pools.
pub async fn quote_v4_exact_in(
    provider: &DynProvider,
    quoter: Address,
    key: V4PoolKey,
    zero_for_one: bool,
    exact_amount: u128,
    hook_data: Bytes,
) -> Result<U256> {
    let params = IV4Quoter::QuoteExactSingleParams {
        poolKey: key.to_abi(),
        zeroForOne: zero_for_one,
        exactAmount: exact_amount,
        hookData: hook_data,
    };
    let calldata = IV4Quoter::quoteExactInputSingleCall { params }.abi_encode();
    let out = call_view_revm(provider, quoter, calldata.into()).await?;
    let decoded = IV4Quoter::quoteExactInputSingleCall::abi_decode_returns(&out)?;
    Ok(decoded.amountOut)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::http_provider;

    /// Live check: price 1 ETH -> USDC on the V4 ETH/USDC 0.05% pool through the
    /// REVM fork oracle; expect a sane USDC amount (roughly 1k–10k). Runs only
    /// with FORK_RPC_URL, on a multi-threaded runtime (AlloyDB).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn v4_quote_eth_usdc_via_revm() {
        let Ok(url) = std::env::var("FORK_RPC_URL") else {
            eprintln!("skipping: FORK_RPC_URL not set");
            return;
        };
        let provider = http_provider(&url).await.expect("provider");

        let usdc = address!("A0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48");
        let key = V4PoolKey {
            currency0: Address::ZERO, // native ETH
            currency1: usdc,
            fee: 500,
            tick_spacing: 10,
            hooks: Address::ZERO,
        };
        let amount_out = quote_v4_exact_in(
            &provider,
            V4_QUOTER,
            key,
            true, // ETH -> USDC
            1_000_000_000_000_000_000, // 1 ETH
            Bytes::new(),
        )
        .await
        .expect("v4 quote");

        let usdc_out = amount_out.to::<u128>();
        eprintln!("1 ETH -> {usdc_out} USDC-units (V4, via REVM)");
        assert!(
            usdc_out > 1_000_000_000 && usdc_out < 10_000_000_000,
            "1 ETH should be ~1k-10k USDC, got {usdc_out}"
        );
    }
}
