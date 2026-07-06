//! Log collector — ports `streams::stream_uniswap_v2_events`. Subscribes to a
//! filter (e.g. `Sync`) and forwards raw logs for state-cache warm updates.

use alloy::providers::{DynProvider, Provider};
use alloy::rpc::types::{Filter, Log};
use anyhow::Result;
use async_trait::async_trait;

use crate::types::{Collector, CollectorStream};

pub struct LogCollector {
    provider: DynProvider,
    filter: Filter,
}

impl LogCollector {
    pub fn new(provider: DynProvider, filter: Filter) -> Self {
        Self { provider, filter }
    }
}

#[async_trait]
impl Collector<Log> for LogCollector {
    async fn get_event_stream(&self) -> Result<CollectorStream<'_, Log>> {
        let sub = self.provider.subscribe_logs(&self.filter).await?;
        Ok(Box::pin(sub.into_stream()))
    }
}
