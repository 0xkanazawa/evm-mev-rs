//! Pre-submit validation. Simulates the arbitrage transaction against current
//! chain state via `eth_call` before broadcasting, so reverting or failing arbs
//! are dropped without spending gas or builder/relay reputation.
//!
//! This is the node-side gate. The local `revm` fork engine (Phase 4) serves the
//! complementary role of an *offline* V3/V4 pricing oracle inside the hot loop,
//! where per-candidate node round-trips would be too slow.

use alloy::providers::{DynProvider, Provider};
use alloy::rpc::types::TransactionRequest;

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

/// Simulate `tx` against the latest state via `eth_call`. A successful call
/// means the arb executes without reverting; a failure means drop it.
pub async fn validate_call(provider: &DynProvider, tx: TransactionRequest) -> SimOutcome {
    match provider.call(tx).await {
        Ok(_) => SimOutcome::Ok,
        Err(e) => SimOutcome::Reverted(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::http_provider;
    use alloy::network::TransactionBuilder;
    use alloy_primitives::{address, U256};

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
        assert!(validate_call(&provider, ok_tx).await.is_ok());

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
        assert!(!validate_call(&provider, bad_tx).await.is_ok());
    }
}
