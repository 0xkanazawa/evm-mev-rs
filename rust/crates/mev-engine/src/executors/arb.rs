//! Arbitrage executor: turns an [`ArbOpportunity`] into a signed transaction and
//! submits it. Phase 3a: builds the V2ArbBot calldata, applies profit-aware gas
//! bidding, and sends to the public mempool via the wallet provider.
//!
//! Phase 3b inserts REVM pre-submit validation before `send`; Phase 3c adds the
//! alloy-mev multi-builder bundle path (BuilderNet + beaverbuild/Titan/rsync/
//! flashbots) with refunds, cancel/replace, and inclusion receipt tracking.

use alloy::network::TransactionBuilder;
use alloy::providers::{DynProvider, Provider};
use alloy::rpc::types::TransactionRequest;
use alloy_primitives::{Address, U256};
use anyhow::Result;
use async_trait::async_trait;
use log::{error, info};

use crate::bundler::{build_arb_calldata, profit_aware_fees};
use crate::messages::Action;
use crate::sim::validate_call;
use crate::types::Executor;

/// How an arb opportunity is submitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmitMode {
    /// Public mempool (this phase).
    Mempool,
    /// Bundle to builders (Phase 3c; currently logs).
    Bundle,
}

pub struct ArbExecutor {
    /// Wallet-enabled provider (fills nonce + signs on send).
    provider: DynProvider,
    /// Sender / bot owner address (required for the owner-gated eth_call sim).
    sender: Address,
    mode: SubmitMode,
    /// Fraction of profit headroom to bid as priority fee (0..=100).
    bid_percentage: u64,
    /// Priority fee (wei) used when profit is unknown.
    default_tip_wei: u128,
    /// Run an eth_call pre-submit validation and drop reverting arbs.
    validate: bool,
    /// Builder endpoints (for the Phase 3c bundle path).
    builders: Vec<String>,
}

impl ArbExecutor {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        provider: DynProvider,
        sender: Address,
        mode: SubmitMode,
        bid_percentage: u64,
        default_tip_wei: u128,
        validate: bool,
        builders: Vec<String>,
    ) -> Self {
        Self {
            provider,
            sender,
            mode,
            bid_percentage,
            default_tip_wei,
            validate,
            builders,
        }
    }
}

#[async_trait]
impl Executor<Action> for ArbExecutor {
    async fn execute(&self, action: Action) -> Result<()> {
        let Action::Arb(opp) = action;

        let calldata = build_arb_calldata(opp.amount_in, opp.flashloan, opp.loan_from, &opp.path);

        // Next base fee estimate for bidding: use the latest block's base fee.
        let base_fee = self
            .provider
            .get_block(alloy::eips::BlockId::latest())
            .await
            .ok()
            .flatten()
            .and_then(|b| b.header.base_fee_per_gas)
            .unwrap_or(0) as u128;
        let (max_priority, max_fee) = profit_aware_fees(
            opp.est_profit_wei,
            opp.gas_estimate,
            base_fee,
            self.bid_percentage,
            self.default_tip_wei,
        );

        let tx = TransactionRequest::default()
            .with_from(self.sender)
            .with_to(opp.bot_address)
            .with_input(calldata)
            .with_value(U256::ZERO)
            .with_gas_limit(opp.gas_estimate)
            .with_max_priority_fee_per_gas(max_priority)
            .with_max_fee_per_gas(max_fee);

        // Pre-submit validation: simulate against current state; drop reverts.
        if self.validate {
            let outcome = validate_call(&self.provider, tx.clone()).await;
            if !outcome.is_ok() {
                info!("pre-submit sim rejected arb (block {}): {outcome:?}", opp.target_block);
                return Ok(());
            }
        }

        match self.mode {
            SubmitMode::Mempool => match self.provider.send_transaction(tx).await {
                Ok(pending) => info!(
                    "submitted arb tx {} (tip {max_priority} wei, target block {})",
                    pending.tx_hash(),
                    opp.target_block
                ),
                Err(e) => error!("mempool submission failed: {e:?}"),
            },
            SubmitMode::Bundle => info!(
                "arb bundle ready for block {} -> {} builder(s) [alloy-mev submission wired in Phase 3c]",
                opp.target_block,
                self.builders.len()
            ),
        }
        Ok(())
    }
}
