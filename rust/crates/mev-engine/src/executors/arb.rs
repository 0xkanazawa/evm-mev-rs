//! Arbitrage executor: turns an [`ArbOpportunity`] into a signed transaction and
//! submits it. Phase 3a: builds the V2ArbBot calldata, applies profit-aware gas
//! bidding, and sends to the public mempool via the wallet provider.
//!
//! Phase 3b inserts REVM pre-submit validation before `send`; Phase 3c adds the
//! alloy-mev multi-builder bundle path (BuilderNet + beaverbuild/Titan/rsync/
//! flashbots) with refunds, cancel/replace, and inclusion receipt tracking.

use alloy::consensus::{SignableTransaction, TxEip1559, TxEnvelope};
use alloy::eips::eip2718::Encodable2718;
use alloy::network::TransactionBuilder;
use alloy::providers::{DynProvider, Provider};
use alloy::rpc::types::TransactionRequest;
use alloy::signers::local::PrivateKeySigner;
use alloy::signers::Signer;
use alloy_primitives::{hex, Address, Bytes, TxKind, U256};
use anyhow::Result;
use async_trait::async_trait;
use log::{error, info, warn};

use crate::builder_client::{bundle_params, send_bundle, Builder};
use crate::bundler::{build_arb_calldata, profit_aware_fees};
use crate::messages::Action;
use crate::revm_sim::validate_arb_revm;
use crate::sim::{fund_native_override, validate_call};
use crate::types::Executor;

/// Native balance the dry-run/validation sim grants the sender so an `eth_call`
/// can never fail for "insufficient funds for gas" (1e6 ETH).
const SIM_SENDER_BALANCE_WEI: u128 = 1_000_000_000_000_000_000_000_000;

/// How an arb opportunity is submitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmitMode {
    /// Public mempool.
    Mempool,
    /// Bundle to builders.
    Bundle,
    /// Simulate and log the result; never sign or broadcast. A safe dry run.
    DryRun,
}

/// Which simulator the pre-submit gate / dry run uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimBackend {
    /// Node `eth_call` (with a native-balance state override).
    EthCall,
    /// Local REVM fork over `AlloyDB` (exact gas + realized profit).
    Revm,
}

impl SimBackend {
    pub fn parse(s: &str) -> Self {
        match s {
            "revm" => SimBackend::Revm,
            _ => SimBackend::EthCall,
        }
    }
}

pub struct ArbExecutor {
    /// Wallet-enabled provider (fills nonce + signs on mempool send; reads state).
    provider: DynProvider,
    /// Wallet signer (sender = bot owner); also used to sign bundle txs locally.
    signer: PrivateKeySigner,
    /// Cached sender address (= signer.address()).
    sender: Address,
    mode: SubmitMode,
    /// Fraction of profit headroom to bid as priority fee (0..=100).
    bid_percentage: u64,
    /// Priority fee (wei) used when profit is unknown.
    default_tip_wei: u128,
    /// Run a pre-submit validation and drop reverting arbs.
    validate: bool,
    /// Simulator backend for validation / dry run.
    sim_backend: SimBackend,
    /// Builders to fan out to (bundle mode).
    builders: Vec<Builder>,
    /// Flashbots reputation signer for authenticated builders (flashbots/titan).
    bundle_signer: Option<PrivateKeySigner>,
}

impl ArbExecutor {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        provider: DynProvider,
        signer: PrivateKeySigner,
        mode: SubmitMode,
        bid_percentage: u64,
        default_tip_wei: u128,
        validate: bool,
        sim_backend: SimBackend,
        builders: Vec<Builder>,
        bundle_signer: Option<PrivateKeySigner>,
    ) -> Self {
        let sender = signer.address();
        Self {
            provider,
            signer,
            sender,
            mode,
            bid_percentage,
            default_tip_wei,
            validate,
            sim_backend,
            builders,
            bundle_signer,
        }
    }

    /// Build an EIP-1559 arb tx, sign it locally with the wallet signer, and
    /// return its raw 2718-encoded hex (for `eth_sendBundle`). Portable — does
    /// not rely on node-side `eth_fillTransaction`.
    async fn sign_raw(
        &self,
        calldata: Bytes,
        opp_bot: Address,
        gas_limit: u64,
        max_priority: u128,
        max_fee: u128,
    ) -> Result<String> {
        let chain_id = self.provider.get_chain_id().await?;
        let nonce = self
            .provider
            .get_transaction_count(self.sender)
            .pending()
            .await?;
        let tx = TxEip1559 {
            chain_id,
            nonce,
            gas_limit,
            max_fee_per_gas: max_fee,
            max_priority_fee_per_gas: max_priority,
            to: TxKind::Call(opp_bot),
            value: U256::ZERO,
            input: calldata,
            access_list: Default::default(),
        };
        let sighash = tx.signature_hash();
        let signature = self.signer.sign_hash(&sighash).await?;
        let envelope: TxEnvelope = tx.into_signed(signature).into();
        Ok(format!("0x{}", hex::encode(envelope.encoded_2718())))
    }

    /// Submit the arb as a bundle, fanned out to all configured builders, with a
    /// replacement UUID (cancel/replace) and per-builder response tracking.
    #[allow(clippy::too_many_arguments)]
    async fn submit_bundle(
        &self,
        calldata: Bytes,
        opp_bot: Address,
        gas_limit: u64,
        max_priority: u128,
        max_fee: u128,
        target_block: u64,
    ) -> Result<()> {
        let raw = self
            .sign_raw(calldata, opp_bot, gas_limit, max_priority, max_fee)
            .await?;
        let replacement_uuid = format!("{:032x}", rand::random::<u128>());
        let params = bundle_params(&[raw], target_block, Some(&replacement_uuid), &[]);

        let client = reqwest::Client::new();
        let mut sent = 0usize;
        let mut accepted = 0usize;
        for b in &self.builders {
            let signer = if b.requires_auth() {
                self.bundle_signer.as_ref()
            } else {
                None
            };
            sent += 1;
            match send_bundle(&client, b.url(), &params, signer).await {
                Ok(resp) if resp.get("error").is_none() => {
                    accepted += 1;
                    info!("builder {b}: accepted ({resp})");
                }
                Ok(resp) => warn!("builder {b}: rejected ({})", resp["error"]),
                Err(e) => warn!("builder {b}: send failed: {e}"),
            }
        }
        info!(
            "bundle for block {target_block} sent to {sent} builder(s), {accepted} accepted (uuid {replacement_uuid})"
        );
        Ok(())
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
            .with_input(calldata.clone())
            .with_value(U256::ZERO)
            .with_gas_limit(opp.gas_estimate)
            .with_max_priority_fee_per_gas(max_priority)
            .with_max_fee_per_gas(max_fee);

        // Simulate when validating or in dry-run mode, via the selected backend.
        // eth_call funds the sender's native balance via override so the call
        // can't fail for gas; REVM forks state locally, giving exact gas_used and
        // realized profit (bot's base-token balance after a flashloan arb). For
        // inventory (LOAN_NONE) paths on an unfunded bot with eth_call, add ERC20
        // balance overrides via `sim::with_erc20_*`.
        let dry_run = self.mode == SubmitMode::DryRun;
        if self.validate || dry_run {
            let (ok, detail) = match self.sim_backend {
                SimBackend::EthCall => {
                    let overrides = Some(fund_native_override(
                        self.sender,
                        U256::from(SIM_SENDER_BALANCE_WEI),
                    ));
                    let outcome = validate_call(&self.provider, tx.clone(), overrides).await;
                    (outcome.is_ok(), format!("eth_call: {outcome:?}"))
                }
                SimBackend::Revm => {
                    // The borrowed/base token is the first hop's input.
                    let base_token = opp
                        .path
                        .first()
                        .map(|h| h.token_in)
                        .unwrap_or(opp.bot_address);
                    match validate_arb_revm(
                        &self.provider,
                        self.sender,
                        opp.bot_address,
                        base_token,
                        calldata.clone(),
                        opp.gas_estimate,
                    )
                    .await
                    {
                        Ok(o) if o.success => (
                            true,
                            format!("revm ok: gas_used={} profit_base={}", o.gas_used, o.profit_base),
                        ),
                        Ok(o) => (
                            false,
                            format!("revm revert: {:?} (gas_used={})", o.revert, o.gas_used),
                        ),
                        Err(e) => (false, format!("revm sim error: {e}")),
                    }
                }
            };

            if dry_run {
                if ok {
                    info!(
                        "[dry-run] arb WOULD execute: bot={} amount_in={} hops={} flashloan={:?} est_profit={} wei gas={} tip={} max_fee={} target_block={} | {detail}",
                        opp.bot_address, opp.amount_in, opp.path.len(), opp.flashloan,
                        opp.est_profit_wei, opp.gas_estimate, max_priority, max_fee, opp.target_block,
                    );
                } else {
                    info!(
                        "[dry-run] arb would REVERT (not sent): {detail} (bot={} amount_in={} target_block={})",
                        opp.bot_address, opp.amount_in, opp.target_block,
                    );
                }
                return Ok(());
            }

            if !ok {
                info!("pre-submit sim rejected arb (block {}): {detail}", opp.target_block);
                return Ok(());
            }
        }

        match self.mode {
            SubmitMode::DryRun => unreachable!("dry run returned above"),
            SubmitMode::Mempool => match self.provider.send_transaction(tx).await {
                Ok(pending) => info!(
                    "submitted arb tx {} (tip {max_priority} wei, target block {})",
                    pending.tx_hash(),
                    opp.target_block
                ),
                Err(e) => error!("mempool submission failed: {e:?}"),
            },
            SubmitMode::Bundle => {
                if let Err(e) = self
                    .submit_bundle(
                        calldata,
                        opp.bot_address,
                        opp.gas_estimate,
                        max_priority,
                        max_fee,
                        opp.target_block,
                    )
                    .await
                {
                    error!("bundle submission failed: {e:?}");
                }
            }
        }
        Ok(())
    }
}
