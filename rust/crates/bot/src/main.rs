//! The runnable arbitrage bot.
//!
//! Phase 1d: builds one `Engine<Event, Action>` for a single chain (the
//! Ethereum/SushiSwap V2 setup the old bot targeted) and wires the block/log
//! collectors, the `triangular-arb` strategy, and the mempool/bundle executors.
//! Phase 2 replaces the hardcoded `ArbConfig` with a `chains.toml`-driven loop
//! that spawns one engine per chain.

use std::path::PathBuf;

use alloy::rpc::types::Filter;
use alloy::signers::local::PrivateKeySigner;
use alloy_primitives::address;
use anyhow::{Context, Result};
use log::info;

use mev_engine::collectors::{BlockCollector, LogCollector};
use mev_engine::executors::{BundleExecutor, MempoolExecutor};
use mev_engine::messages::Event;
use mev_engine::provider::{signer_http_provider, ws_provider};
use mev_engine::types::CollectorMap;
use mev_engine::utils::setup_logger;
use mev_engine::Engine;
use triangular_arb::{ArbConfig, TriangularArb};

fn env(key: &str) -> Result<String> {
    std::env::var(key).with_context(|| format!("missing env var {key}"))
}

#[tokio::main]
async fn main() -> Result<()> {
    dotenvy::dotenv().ok();
    setup_logger()?;

    let wss_url = env("WSS_URL")?;
    let https_url = env("HTTPS_URL")?;
    let private_key = env("PRIVATE_KEY")?;

    // --- Hardcoded single-chain config (Ethereum / SushiSwap V2). Phase 2
    //     moves this into chains.toml. ---
    let cfg = ArbConfig {
        base_token: address!("A0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48"), // USDC
        base_decimals: 6,
        factory: address!("C0AEe478e3658e2610c5F7A4A2E1777cE9e4f2Ac"), // SushiSwap V2
        from_block: 10_794_229,
        fee: 300, // 0.30%
        multicall: mev_engine::multi::MULTICALL3,
        cache_path: PathBuf::from("config/.cached-pools-ethereum.csv"),
        max_amount_in_whole: 100_000, // up to 100k USDC
        min_profit_units: 1_000_000,  // 1 USDC (6 decimals)
        gas_estimate: 550_000,
        blacklist: vec![address!("9469603F3Efbcf17e4A5868d81C701BDbD222555")],
    };

    // Providers: ws for subscriptions, wallet-http for seeding + submission.
    let ws = ws_provider(&wss_url).await?;
    let signer: PrivateKeySigner = private_key.parse().context("bad PRIVATE_KEY")?;
    let http = signer_http_provider(&https_url, signer).await?;

    // Build the engine and wire components. Adding a strategy is one line.
    let mut engine: Engine<Event, _> = Engine::new();

    // Collectors, lifted into the unified Event enum.
    engine.add_collector(Box::new(CollectorMap::new(
        Box::new(BlockCollector::new(ws.clone())),
        Event::Block,
    )));
    let sync_filter = Filter::new().event("Sync(uint112,uint112)");
    engine.add_collector(Box::new(CollectorMap::new(
        Box::new(LogCollector::new(ws.clone(), sync_filter)),
        Event::Log,
    )));

    // The strategy (uses http provider for discovery + reserve seeding).
    engine.add_strategy(Box::new(TriangularArb::new(http.clone(), cfg)));

    // Executors (each ignores actions not meant for it).
    engine.add_executor(Box::new(MempoolExecutor::new(http.clone())));
    engine.add_executor(Box::new(BundleExecutor::new(vec![
        "https://relay.flashbots.net".to_string(),
    ])));

    info!("starting engine");
    let mut set = engine.run().await.map_err(|e| anyhow::anyhow!("{e}"))?;
    while let Some(res) = set.join_next().await {
        if let Err(e) = res {
            log::error!("task error: {e:?}");
        }
    }
    Ok(())
}
