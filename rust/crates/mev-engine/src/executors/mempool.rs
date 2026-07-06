//! Public-mempool executor. Ports Artemis's `MempoolExecutor`: fills, signs and
//! sends a transaction via a wallet-enabled provider.
//!
//! Profit-aware `GasBidInfo` bidding (breakeven-gas from estimated profit) is
//! wired in Phase 3; for now the tx's own gas fields (or node defaults) apply.

use alloy::providers::{DynProvider, Provider};
use anyhow::Result;
use async_trait::async_trait;
use log::{error, info};

use crate::messages::Action;
use crate::types::Executor;

pub struct MempoolExecutor {
    /// Provider built with a wallet (see `provider::signer_http_provider`).
    provider: DynProvider,
}

impl MempoolExecutor {
    pub fn new(provider: DynProvider) -> Self {
        Self { provider }
    }
}

#[async_trait]
impl Executor<Action> for MempoolExecutor {
    async fn execute(&self, action: Action) -> Result<()> {
        // Filter-demux: only handle SubmitTx; ignore bundle actions.
        let tx = match action {
            Action::SubmitTx(tx) => *tx,
            Action::SubmitBundle(_) => return Ok(()),
        };
        match self.provider.send_transaction(tx).await {
            Ok(pending) => {
                info!("submitted tx to mempool: {}", pending.tx_hash());
            }
            Err(e) => error!("mempool submission failed: {e:?}"),
        }
        Ok(())
    }
}
