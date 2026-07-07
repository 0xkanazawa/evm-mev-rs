//! Local fork simulation with REVM. Forks chain state lazily from the provider
//! (`AlloyDB` behind a `CacheDB`) at the head block and executes the arbitrage
//! transaction in-process — no per-candidate RPC round-trip once state is warm.
//!
//! Compared to the `eth_call` gate ([`crate::sim`]) this gives exact `gas_used`
//! and reads *realized* profit from the bot's post-execution base-token balance,
//! and is the foundation for multi-tx / backrun bundle simulation (apply the
//! victim tx, then the arb, on the same `CacheDB`).
//!
//! Threading: `AlloyDB` is async; `WrapDatabaseAsync` bridges it to REVM's sync
//! `Database` via `block_in_place`, so this must run on a multi-threaded tokio
//! runtime (the bot's `#[tokio::main]` is; tests use `flavor = "multi_thread"`).

use alloy::eips::BlockId;
use alloy::providers::{DynProvider, Provider};
use alloy::sol_types::SolCall;
use alloy_primitives::{hex, Address, Bytes, TxKind, U256};
use anyhow::{anyhow, Result};
use revm::context::TxEnv;
use revm::database::{AlloyDB, CacheDB};
use revm::database_interface::WrapDatabaseAsync;
use revm::state::AccountInfo;
use revm::{Context, ExecuteCommitEvm, ExecuteEvm, MainBuilder, MainContext};

use crate::abi::IERC20;

/// Native balance granted to the sender in the fork so gas is always payable.
const SIM_BALANCE_WEI: u128 = 1_000_000_000_000_000_000_000_000; // 1e6 ETH

/// Result of locally simulating the arb transaction.
#[derive(Debug, Clone)]
pub struct RevmOutcome {
    /// The arb tx executed without reverting.
    pub success: bool,
    /// Exact gas consumed by the arb tx.
    pub gas_used: u64,
    /// Revert/halt data (hex) when `!success`.
    pub revert: Option<String>,
    /// Bot's base-token balance after execution — realized profit for a
    /// flashloan arb (the loan is repaid within the tx, leaving only profit).
    pub profit_base: U256,
}

/// Simulate `calldata` (a `V3ArbBot.execute(...)` call) sent from `sender` to
/// `bot`, forked at the head block. Reads realized profit as the bot's
/// `base_token` balance afterwards.
pub async fn validate_arb_revm(
    provider: &DynProvider,
    sender: Address,
    bot: Address,
    base_token: Address,
    calldata: Bytes,
    gas_limit: u64,
) -> Result<RevmOutcome> {
    // Block env + chain id are read async; the EVM run itself is synchronous
    // (WrapDatabaseAsync block_in_place's each lazy state fetch).
    let header = provider
        .get_block(BlockId::latest())
        .await?
        .ok_or_else(|| anyhow!("no latest block"))?
        .header;
    let chain_id = provider.get_chain_id().await?;
    let number = header.number;
    let timestamp = header.timestamp;
    let basefee = header.base_fee_per_gas.unwrap_or(0);

    run_sim(
        provider.clone(),
        sender,
        bot,
        base_token,
        calldata,
        gas_limit,
        number,
        timestamp,
        basefee,
        chain_id,
    )
}

/// Execute a read-only `to.call(calldata)` inside a head-forked `CacheDB` and
/// return its output bytes (errors if it reverts). This is the fork-DB oracle
/// used to price venues without closed-form math — e.g. the V4 Quoter (see
/// [`crate::v4_quote`]).
pub async fn call_view_revm(
    provider: &DynProvider,
    to: Address,
    calldata: Bytes,
) -> Result<Bytes> {
    let header = provider
        .get_block(BlockId::latest())
        .await?
        .ok_or_else(|| anyhow!("no latest block"))?
        .header;
    let chain_id = provider.get_chain_id().await?;
    run_call(
        provider.clone(),
        to,
        calldata,
        header.number,
        header.timestamp,
        header.base_fee_per_gas.unwrap_or(0),
        chain_id,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_call(
    provider: DynProvider,
    to: Address,
    calldata: Bytes,
    number: u64,
    timestamp: u64,
    basefee: u64,
    chain_id: u64,
) -> Result<Bytes> {
    let alloydb = AlloyDB::new(provider, BlockId::number(number));
    let wrapped = WrapDatabaseAsync::new(alloydb)
        .ok_or_else(|| anyhow!("REVM AlloyDB needs a multi-threaded tokio runtime"))?;
    let mut cache = CacheDB::new(wrapped);

    // Dummy funded caller so gas is payable.
    let caller = Address::from([0x11u8; 20]);
    cache.insert_account_info(
        caller,
        AccountInfo {
            balance: U256::from(SIM_BALANCE_WEI),
            nonce: 0,
            ..Default::default()
        },
    );

    let mut evm = Context::mainnet()
        .with_db(cache)
        .modify_cfg_chained(|c| c.chain_id = chain_id)
        .modify_block_chained(|b| {
            b.number = U256::from(number);
            b.timestamp = U256::from(timestamp);
            b.basefee = basefee;
        })
        .build_mainnet();

    let tx = TxEnv::builder()
        .caller(caller)
        .kind(TxKind::Call(to))
        .data(calldata)
        .value(U256::ZERO)
        // Under the EIP-7825 per-tx gas cap (2^24); ample for a quoter call.
        .gas_limit(16_000_000)
        .gas_price(basefee as u128)
        .nonce(0)
        .chain_id(Some(chain_id))
        .build_fill();
    let res = evm
        .transact(tx)
        .map_err(|e| anyhow!("revm view call: {e:?}"))?
        .result;
    if res.is_success() {
        Ok(res.into_output().unwrap_or_default())
    } else {
        Err(anyhow!(
            "revm view call reverted: 0x{}",
            hex::encode(res.into_output().unwrap_or_default())
        ))
    }
}

#[allow(clippy::too_many_arguments)]
fn run_sim(
    provider: DynProvider,
    sender: Address,
    bot: Address,
    base_token: Address,
    calldata: Bytes,
    gas_limit: u64,
    number: u64,
    timestamp: u64,
    basefee: u64,
    chain_id: u64,
) -> Result<RevmOutcome> {
    let alloydb = AlloyDB::new(provider, BlockId::number(number));
    let wrapped = WrapDatabaseAsync::new(alloydb)
        .ok_or_else(|| anyhow!("REVM AlloyDB needs a multi-threaded tokio runtime"))?;
    let mut cache = CacheDB::new(wrapped);

    // Fund the sender so gas is always payable; nonce 0 matches the tx below.
    cache.insert_account_info(
        sender,
        AccountInfo {
            balance: U256::from(SIM_BALANCE_WEI),
            nonce: 0,
            ..Default::default()
        },
    );

    let mut evm = Context::mainnet()
        .with_db(cache)
        .modify_cfg_chained(|c| c.chain_id = chain_id)
        .modify_block_chained(|b| {
            b.number = U256::from(number);
            b.timestamp = U256::from(timestamp);
            b.basefee = basefee;
        })
        .build_mainnet();

    // 1. Execute the arb, committing state so the balance read below sees it.
    let arb_tx = TxEnv::builder()
        .caller(sender)
        .kind(TxKind::Call(bot))
        .data(calldata)
        .value(U256::ZERO)
        .gas_limit(gas_limit)
        .gas_price(basefee as u128)
        .nonce(0)
        .chain_id(Some(chain_id))
        .build_fill();
    let arb_res = evm
        .transact_commit(arb_tx)
        .map_err(|e| anyhow!("revm arb transact: {e:?}"))?;

    let gas_used = arb_res.tx_gas_used();
    if !arb_res.is_success() {
        let revert = arb_res.into_output().map(|b| format!("0x{}", hex::encode(b)));
        return Ok(RevmOutcome {
            success: false,
            gas_used,
            revert,
            profit_base: U256::ZERO,
        });
    }

    // 2. Read the bot's base-token balance after the arb (realized profit for a
    //    flashloan path). Sender nonce is now 1.
    let bal_call = IERC20::balanceOfCall { account: bot }.abi_encode();
    let bal_tx = TxEnv::builder()
        .caller(sender)
        .kind(TxKind::Call(base_token))
        .data(bal_call.into())
        .gas_limit(1_000_000)
        .gas_price(basefee as u128)
        .nonce(1)
        .chain_id(Some(chain_id))
        .build_fill();
    let bal_res = evm
        .transact(bal_tx)
        .map_err(|e| anyhow!("revm balanceOf: {e:?}"))?
        .result;
    let profit_base = if bal_res.is_success() {
        bal_res
            .into_output()
            .map(|b| U256::from_be_slice(&b))
            .unwrap_or(U256::ZERO)
    } else {
        U256::ZERO
    };

    Ok(RevmOutcome {
        success: true,
        gas_used,
        revert: None,
        profit_base,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::http_provider;
    use alloy_primitives::address;

    /// Fork test: exercise the full REVM stack (AlloyDB lazy fetch → execute →
    /// read output) by calling USDC.balanceOf on a large holder via a raw sim.
    /// Runs only with FORK_RPC_URL; needs a multi-threaded runtime.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn revm_reads_state_over_fork() {
        let Ok(url) = std::env::var("FORK_RPC_URL") else {
            eprintln!("skipping: FORK_RPC_URL not set");
            return;
        };
        let provider = http_provider(&url).await.expect("provider");

        // Exercise the full stack: run USDC.decimals() as the "arb" call (a real
        // view that succeeds), then the harness reads balanceOf(USDC) on USDC.
        // We only assert it executes end to end and reports gas.
        let usdc = address!("A0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48");
        let sender = address!("0000000000000000000000000000000000000001");
        let calldata = Bytes::from(IERC20::decimalsCall {}.abi_encode());

        let out = validate_arb_revm(&provider, sender, usdc, usdc, calldata, 200_000)
            .await
            .expect("revm sim");
        assert!(out.success, "USDC.decimals() should not revert: {out:?}");
        assert!(out.gas_used > 0, "expected nonzero gas");
        eprintln!("gas_used={} profit_base={}", out.gas_used, out.profit_base);
    }
}
