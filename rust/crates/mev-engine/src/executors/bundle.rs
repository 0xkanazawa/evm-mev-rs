//! Bundle executor. Phase 1 scaffold: validates and logs the bundle. Phase 3
//! replaces the body with the rich multi-builder submission adapted from
//! chainbound's `EchoExecutor` — alloy-mev fan-out to BuilderNet + beaverbuild /
//! Titan / rsync / flashbots, with refund %, cancel/replace (replacement UUID),
//! reverting-tx hashes, and inclusion receipt tracking — plus REVM pre-submit
//! validation.

use anyhow::Result;
use async_trait::async_trait;
use log::info;

use crate::messages::Action;
use crate::types::Executor;

pub struct BundleExecutor {
    /// Builder endpoints to fan out to (from config `submission.builders`).
    builders: Vec<String>,
}

impl BundleExecutor {
    pub fn new(builders: Vec<String>) -> Self {
        Self { builders }
    }
}

#[async_trait]
impl Executor<Action> for BundleExecutor {
    async fn execute(&self, action: Action) -> Result<()> {
        // Filter-demux: only handle SubmitBundle.
        let bundle = match action {
            Action::SubmitBundle(b) => b,
            Action::SubmitTx(_) => return Ok(()),
        };
        // Phase 3: REVM-validate, then fan out to `self.builders` via alloy-mev.
        info!(
            "bundle ready: {} tx(s), target block {}, est profit {} wei, {} builder(s) [submission wired in Phase 3]",
            bundle.signed_txs.len(),
            bundle.target_block,
            bundle.est_profit_wei,
            self.builders.len(),
        );
        Ok(())
    }
}
