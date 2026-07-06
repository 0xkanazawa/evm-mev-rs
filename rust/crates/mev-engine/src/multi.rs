//! Cold-seed pool state via Multicall3. Replaces the old ethers `Multicall`
//! batching in `multi.rs`; kept as the *seeding* path only — warm updates come
//! from decoded `Sync` logs in the strategy (no per-block RPC round-trip).

use alloy::primitives::{address, Address, U256};
use alloy::providers::DynProvider;
use alloy::sol_types::SolCall;
use anyhow::Result;
use std::collections::HashMap;

use crate::abi::IMulticall3::{self, Call3};
use crate::abi::{IERC20, IUniswapV2Pair};

/// Canonical Multicall3 deployment (same address on all major chains).
pub const MULTICALL3: Address = address!("cA11bde05977b3631167028862bE2a173976CA11");

/// Max calls per aggregate3 batch, mirroring the old 250-per-batch fan-out.
const BATCH: usize = 250;

/// Batched `getReserves()` for many V2 pools. Returns `pool -> (reserve0, reserve1)`.
pub async fn get_v2_reserves(
    provider: &DynProvider,
    multicall: Address,
    pools: &[Address],
) -> Result<HashMap<Address, (U256, U256)>> {
    let mc = IMulticall3::new(multicall, provider.clone());
    let mut out = HashMap::with_capacity(pools.len());

    for chunk in pools.chunks(BATCH) {
        let calls: Vec<Call3> = chunk
            .iter()
            .map(|p| Call3 {
                target: *p,
                allowFailure: true,
                callData: IUniswapV2Pair::getReservesCall {}.abi_encode().into(),
            })
            .collect();

        let results = mc.aggregate3(calls).call().await?;
        for (pool, res) in chunk.iter().zip(results.iter()) {
            if !res.success {
                continue;
            }
            if let Ok(r) = IUniswapV2Pair::getReservesCall::abi_decode_returns(&res.returnData) {
                out.insert(*pool, (r.reserve0, r.reserve1));
            }
        }
    }
    Ok(out)
}

/// Batched `decimals()` for many tokens. Tokens that revert are omitted.
pub async fn get_token_decimals(
    provider: &DynProvider,
    multicall: Address,
    tokens: &[Address],
) -> Result<HashMap<Address, u8>> {
    let mc = IMulticall3::new(multicall, provider.clone());
    let mut out = HashMap::with_capacity(tokens.len());

    for chunk in tokens.chunks(BATCH) {
        let calls: Vec<Call3> = chunk
            .iter()
            .map(|t| Call3 {
                target: *t,
                allowFailure: true,
                callData: IERC20::decimalsCall {}.abi_encode().into(),
            })
            .collect();

        let results = mc.aggregate3(calls).call().await?;
        for (token, res) in chunk.iter().zip(results.iter()) {
            if !res.success {
                continue;
            }
            if let Ok(d) = IERC20::decimalsCall::abi_decode_returns(&res.returnData) {
                out.insert(*token, d);
            }
        }
    }
    Ok(out)
}
