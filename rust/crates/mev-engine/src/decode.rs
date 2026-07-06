//! Log decoding for state-cache warm updates. Replaces the per-block
//! `utils::get_touched_pool_reserves` `get_logs` round-trip: the strategy
//! decodes streamed `Sync` logs in place instead.

use alloy::primitives::{Address, U256};
use alloy::rpc::types::Log;
use alloy::sol_types::SolEvent;

use crate::abi::IUniswapV2Pair;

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
