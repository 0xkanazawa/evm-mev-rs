//! Pre-submit validation / dry-run. Simulates the arbitrage transaction against
//! current chain state via `eth_call` (optionally with `stateOverride`) before
//! broadcasting, so reverting or failing arbs are dropped without spending gas
//! or builder/relay reputation.
//!
//! State overrides let a dry run execute against *hypothetical* state — e.g.
//! funding the sender's native balance so the call can't fail for gas reasons,
//! or injecting an ERC20 balance/allowance so an inventory (non-flashloan) path
//! can be simulated on a bot that isn't pre-funded.
//!
//! This is the node-side gate. The local `revm` fork engine (planned) serves the
//! complementary role of full multi-tx/bundle simulation and an offline pricing
//! oracle inside the hot loop.

use alloy::providers::{DynProvider, Provider};
use alloy::rpc::types::state::{AccountOverride, StateOverride};
use alloy::rpc::types::TransactionRequest;
use alloy_primitives::map::B256HashMap;
use alloy_primitives::{keccak256, Address, B256, U256};

/// Outcome of simulating a candidate transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SimOutcome {
    /// The call succeeded (returned data without reverting).
    Ok,
    /// The call reverted / failed; the reason string if the node provided one.
    Reverted(String),
}

impl SimOutcome {
    pub fn is_ok(&self) -> bool {
        matches!(self, SimOutcome::Ok)
    }
}

/// Simulate `tx` against the latest state via `eth_call`, optionally applying
/// `overrides`. A successful call means the arb executes without reverting; a
/// failure means drop it.
pub async fn validate_call(
    provider: &DynProvider,
    tx: TransactionRequest,
    overrides: Option<StateOverride>,
) -> SimOutcome {
    match provider.call(tx).overrides_opt(overrides).await {
        Ok(_) => SimOutcome::Ok,
        Err(e) => SimOutcome::Reverted(e.to_string()),
    }
}

/// Override `account`'s native balance to `wei`. Used so a dry run can't fail
/// for "insufficient funds for gas" regardless of the sender's real balance.
pub fn fund_native_override(account: Address, wei: U256) -> StateOverride {
    let mut o = StateOverride::default();
    o.insert(
        account,
        AccountOverride {
            balance: Some(wei),
            ..Default::default()
        },
    );
    o
}

/// Storage key of a Solidity `mapping(address => X)` entry: `keccak256(pad32(key)
/// ++ pad32(slot))`.
fn mapping_slot(key: Address, slot: U256) -> B256 {
    let mut buf = [0u8; 64];
    buf[12..32].copy_from_slice(key.as_slice());
    buf[32..64].copy_from_slice(&slot.to_be_bytes::<32>());
    keccak256(buf)
}

/// Add an ERC20 `balanceOf[holder] = amount` override for `token`, given the
/// token's `balances` mapping storage slot. Merges into `overrides` so it can be
/// combined with other overrides. (Slot is token-specific — e.g. 9 for mainnet
/// USDC, 0 for many others.)
pub fn with_erc20_balance(
    mut overrides: StateOverride,
    token: Address,
    holder: Address,
    balances_slot: U256,
    amount: U256,
) -> StateOverride {
    let key = mapping_slot(holder, balances_slot);
    let acct = overrides.entry(token).or_default();
    acct.state_diff
        .get_or_insert_with(B256HashMap::default)
        .insert(key, B256::from(amount.to_be_bytes::<32>()));
    overrides
}

/// Add an ERC20 `allowance[owner][spender] = amount` override for `token`, given
/// the token's `allowance` (nested) mapping storage slot.
pub fn with_erc20_allowance(
    mut overrides: StateOverride,
    token: Address,
    owner: Address,
    spender: Address,
    allowance_slot: U256,
    amount: U256,
) -> StateOverride {
    // allowance[owner][spender]: keccak(spender ++ keccak(owner ++ slot)).
    let inner = mapping_slot(owner, allowance_slot);
    let key = mapping_slot(spender, U256::from_be_bytes(inner.0));
    let acct = overrides.entry(token).or_default();
    acct.state_diff
        .get_or_insert_with(B256HashMap::default)
        .insert(key, B256::from(amount.to_be_bytes::<32>()));
    overrides
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::http_provider;
    use alloy::network::TransactionBuilder;
    use alloy_primitives::address;

    /// Fork test — runs only when FORK_RPC_URL is set (an archive/full node).
    /// A simple value-transfer call from a funded-looking address should not
    /// revert; a call to a contract with bad calldata should.
    #[tokio::test]
    async fn validate_call_against_fork() {
        let Ok(url) = std::env::var("FORK_RPC_URL") else {
            eprintln!("skipping: FORK_RPC_URL not set");
            return;
        };
        let provider = http_provider(&url).await.expect("provider");

        // A no-op eth_call to the zero address with empty data succeeds.
        let ok_tx = TransactionRequest::default()
            .with_to(address!("0000000000000000000000000000000000000000"))
            .with_value(U256::ZERO);
        assert!(validate_call(&provider, ok_tx, None).await.is_ok());

        // Calling USDC.transfer with malformed/oversized intent from the zero
        // address (no balance) should revert.
        let usdc = address!("A0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48");
        // transfer(addr, 1e30) selector 0xa9059cbb
        let mut data = vec![0xa9, 0x05, 0x9c, 0xbb];
        data.extend_from_slice(&[0u8; 12]);
        data.extend_from_slice(usdc.as_slice()); // to = usdc itself
        data.extend_from_slice(&U256::from(10u64).pow(U256::from(30u64)).to_be_bytes::<32>());
        let bad_tx = TransactionRequest::default()
            .with_from(address!("0000000000000000000000000000000000000001"))
            .with_to(usdc)
            .with_input(data);
        assert!(!validate_call(&provider, bad_tx.clone(), None).await.is_ok());

        // stateOverride works end-to-end: inject balanceOf[holder] for USDC
        // (balances mapping slot = 9) and read it back via an eth_call to
        // balanceOf(holder). The override must be reflected in the return.
        let holder = address!("0000000000000000000000000000000000000001");
        let injected = U256::from(10u64).pow(U256::from(31u64));
        let overrides = with_erc20_balance(
            StateOverride::default(),
            usdc,
            holder,
            U256::from(9u64),
            injected,
        );
        // balanceOf(holder): selector 0x70a08231 + padded holder.
        let mut bal_data = vec![0x70, 0xa0, 0x82, 0x31];
        bal_data.extend_from_slice(&[0u8; 12]);
        bal_data.extend_from_slice(holder.as_slice());
        let bal_tx = TransactionRequest::default().with_to(usdc).with_input(bal_data);
        let ret = provider
            .call(bal_tx)
            .overrides(overrides)
            .await
            .expect("balanceOf call");
        assert_eq!(U256::from_be_slice(&ret), injected, "override not reflected");
    }

    #[test]
    fn erc20_balance_override_targets_token_slot() {
        let token = address!("A0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48");
        let holder = address!("0000000000000000000000000000000000000001");
        let o = with_erc20_balance(
            StateOverride::default(),
            token,
            holder,
            U256::from(9u64),
            U256::from(1234u64),
        );
        let acct = o.get(&token).expect("token override present");
        let sd = acct.state_diff.as_ref().expect("state_diff set");
        let key = mapping_slot(holder, U256::from(9u64));
        assert_eq!(sd.get(&key), Some(&B256::from(U256::from(1234u64).to_be_bytes::<32>())));
    }
}
