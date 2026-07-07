//! The runnable multi-chain arbitrage bot.
//!
//! Loads `chains.toml`, then spawns one `Engine<Event, Action>` per chain via a
//! `ChainWorker`. Each worker owns its own providers, collectors, strategy, and
//! executors — no shared mutable state across chains.

use std::path::PathBuf;

use alloy::rpc::types::Filter;
use alloy::signers::local::PrivateKeySigner;
use alloy::sol_types::SolEvent;
use anyhow::{Context, Result};
use log::{error, info};
use tokio::task::JoinSet;

use mev_engine::abi::{ICurvePool, IUniswapV2Pair, IUniswapV3Pool};
use mev_engine::builder_client::parse_builders;
use mev_engine::collectors::{BlockCollector, LogCollector};
use mev_engine::config::{ChainConfig, GlobalConfig};
use mev_engine::executors::{ArbExecutor, SimBackend, SubmitMode};
use mev_engine::messages::Event;
use mev_engine::provider::{signer_http_provider, ws_provider};
use mev_engine::types::CollectorMap;
use mev_engine::utils::setup_logger;
use mev_engine::Engine;
use triangular_arb::{ArbConfig, TriangularArb};

fn env(key: &str) -> Result<String> {
    std::env::var(key).with_context(|| format!("missing env var {key}"))
}

/// Builds and runs one chain's engine.
struct ChainWorker {
    chain: ChainConfig,
    signer: PrivateKeySigner,
    /// Flashbots reputation signer for authenticated builders (optional).
    bundle_signer: Option<PrivateKeySigner>,
}

impl ChainWorker {
    fn new(
        chain: ChainConfig,
        signer: PrivateKeySigner,
        bundle_signer: Option<PrivateKeySigner>,
    ) -> Self {
        Self {
            chain,
            signer,
            bundle_signer,
        }
    }

    /// Wire collectors + strategy + executors into an engine and run it. Returns
    /// the engine's internal JoinSet (drained by the caller's outer set).
    async fn run(self) -> Result<()> {
        let chain = &self.chain;
        info!("[{}] chain_id={} starting", chain.name, chain.chain_id);

        let ws = ws_provider(&chain.ws_url).await?;
        let http = signer_http_provider(&chain.http_url, self.signer.clone()).await?;

        let mut engine: Engine<Event, _> = Engine::new();

        // Collectors lifted into the unified Event enum.
        engine.add_collector(Box::new(CollectorMap::new(
            Box::new(BlockCollector::new(ws.clone())),
            Event::Block,
        )));
        // Warm-update logs: V2 `Sync` (reserves), V3 `Swap` (price/liq/tick),
        // and Curve `TokenExchange` (triggers a balance re-fetch).
        let state_filter = Filter::new().event_signature(vec![
            IUniswapV2Pair::Sync::SIGNATURE_HASH,
            IUniswapV3Pool::Swap::SIGNATURE_HASH,
            ICurvePool::TokenExchange::SIGNATURE_HASH,
        ]);
        engine.add_collector(Box::new(CollectorMap::new(
            Box::new(LogCollector::new(ws.clone(), state_filter)),
            Event::Log,
        )));

        // Strategy (pluggable — adding another is one more add_strategy line).
        let arb_cfg = ArbConfig::from_chain(chain);
        engine.add_strategy(Box::new(TriangularArb::new(http.clone(), arb_cfg)));

        // Executor: build/sign/submit sized opportunities with profit-aware
        // gas bidding.
        let mode = match chain.submit_mode.as_str() {
            "bundle" => SubmitMode::Bundle,
            "dryrun" => SubmitMode::DryRun,
            _ => SubmitMode::Mempool,
        };
        let default_tip_wei = chain.default_tip_gwei as u128 * 1_000_000_000;
        engine.add_executor(Box::new(ArbExecutor::new(
            http.clone(),
            self.signer.clone(),
            mode,
            chain.bid_percentage,
            default_tip_wei,
            chain.validate_submit,
            SimBackend::parse(&chain.sim_backend),
            parse_builders(&chain.submission.builders),
            self.bundle_signer.clone(),
        )));

        let mut set = engine.run().await.map_err(|e| anyhow::anyhow!("{e}"))?;
        while let Some(res) = set.join_next().await {
            if let Err(e) = res {
                error!("[{}] task error: {e:?}", chain.name);
            }
        }
        Ok(())
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    dotenvy::dotenv().ok();
    setup_logger()?;

    let private_key = env("PRIVATE_KEY")?;
    let signer: PrivateKeySigner = private_key.parse().context("bad PRIVATE_KEY")?;
    // Optional flashbots reputation signer for authenticated builders.
    let bundle_signer: Option<PrivateKeySigner> = std::env::var("SIGNING_KEY")
        .ok()
        .and_then(|k| k.parse().ok());

    let config_path =
        std::env::var("CONFIG_PATH").unwrap_or_else(|_| "config/chains.toml".to_string());
    let cfg = GlobalConfig::load(&PathBuf::from(&config_path))?;
    info!("loaded {} chain(s) from {config_path}", cfg.chains.len());

    // One engine per chain, run concurrently.
    let mut set = JoinSet::new();
    for chain in cfg.chains {
        let worker = ChainWorker::new(chain, signer.clone(), bundle_signer.clone());
        set.spawn(async move {
            let name = worker.chain.name.clone();
            if let Err(e) = worker.run().await {
                error!("[{name}] worker exited with error: {e:?}");
            }
        });
    }
    while set.join_next().await.is_some() {}
    Ok(())
}
