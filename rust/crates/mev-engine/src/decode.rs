//! Log decoding for state-cache warm updates. Replaces the per-block
//! `utils::get_touched_pool_reserves` `get_logs` round-trip: the strategy
//! decodes streamed `Sync` logs in place instead.

use alloy::primitives::{Address, U256};
use alloy::rpc::types::Log;
use alloy::sol_types::SolEvent;

use crate::abi::{ICurvePool, IUniswapV2Pair, IUniswapV3Pool};

/// Decode a V2 `Sync(uint112,uint112)` log into `(pool, reserve0, reserve1)`.
/// Returns `None` for non-`Sync` logs.
pub fn decode_v2_sync(log: &Log) -> Option<(Address, U256, U256)> {
    let decoded = IUniswapV2Pair::Sync::decode_log(&log.inner).ok()?;
    let pool = log.inner.address;
    Some((
        pool,
        U256::from(decoded.reserve0),
        U256::from(decoded.reserve1),
    ))
}

/// Decode a V3 `Swap` log into `(pool, sqrtPriceX96, liquidity, tick)` — the
/// post-swap price/liquidity/tick, used to warm-update the pool in place. The
/// resident tick map is untouched (it only changes on Mint/Burn). Returns `None`
/// for non-`Swap` logs.
pub fn decode_v3_swap(log: &Log) -> Option<(Address, U256, u128, i32)> {
    let d = IUniswapV3Pool::Swap::decode_log(&log.inner).ok()?;
    Some((
        log.inner.address,
        U256::from(d.sqrtPriceX96),
        d.liquidity,
        d.tick.as_i32(),
    ))
}

/// Decode a Curve `TokenExchange` log, returning the pool address that swapped
/// (its balances must then be re-fetched). Returns `None` for other logs.
pub fn decode_curve_exchange(log: &Log) -> Option<Address> {
    ICurvePool::TokenExchange::decode_log(&log.inner).ok()?;
    Some(log.inner.address)
}
