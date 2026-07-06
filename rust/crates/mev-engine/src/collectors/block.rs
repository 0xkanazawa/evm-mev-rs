//! New-block collector — ports `streams::stream_new_blocks`.

use alloy::providers::{DynProvider, Provider};
use anyhow::Result;
use async_trait::async_trait;
use futures::StreamExt;

use crate::messages::NewBlock;
use crate::types::{Collector, CollectorStream};
use crate::utils::next_base_fee;

pub struct BlockCollector {
    provider: DynProvider,
}

impl BlockCollector {
    pub fn new(provider: DynProvider) -> Self {
        Self { provider }
    }
}

#[async_trait]
impl Collector<NewBlock> for BlockCollector {
    async fn get_event_stream(&self) -> Result<CollectorStream<'_, NewBlock>> {
        let sub = self.provider.subscribe_blocks().await?;
        let stream = sub.into_stream().map(|header| {
            let base_fee = header.base_fee_per_gas.unwrap_or_default() as u128;
            let next = next_base_fee(
                header.gas_used as u128,
                header.gas_limit as u128,
                base_fee,
            );
            NewBlock {
                number: header.number,
                base_fee,
                next_base_fee: next,
            }
        });
        Ok(Box::pin(stream))
    }
}
