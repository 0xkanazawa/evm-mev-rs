//! Engine-seam test (plan verification item): a new `Collector`, `Strategy`,
//! and `Executor` are defined entirely in this external test file and driven
//! through the real `Engine` with **zero edits** to `engine.rs`/`types.rs`.
//! This is the concrete proof that strategies plug in without touching core.

use anyhow::Result;
use async_trait::async_trait;
use mev_engine::types::{Collector, CollectorStream, Executor, Strategy};
use mev_engine::Engine;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

// A finite collector that emits a fixed list of numbers.
struct VecCollector(Vec<u64>);

#[async_trait]
impl Collector<u64> for VecCollector {
    async fn get_event_stream(&self) -> Result<CollectorStream<'_, u64>> {
        let items = self.0.clone();
        Ok(Box::pin(futures::stream::iter(items)))
    }
}

// A brand-new strategy: doubles each event into an action. Implemented purely
// against the public trait — the engine never learns its concrete type.
struct DoublingStrategy;

#[async_trait]
impl Strategy<u64, u64> for DoublingStrategy {
    async fn process_event(&mut self, event: u64) -> Vec<u64> {
        vec![event * 2]
    }
}

// An executor that sums the actions it receives.
struct SummingExecutor(Arc<AtomicU64>);

#[async_trait]
impl Executor<u64> for SummingExecutor {
    async fn execute(&self, action: u64) -> Result<()> {
        self.0.fetch_add(action, Ordering::SeqCst);
        Ok(())
    }
}

#[tokio::test]
async fn new_strategy_runs_through_engine_without_core_changes() {
    let sum = Arc::new(AtomicU64::new(0));

    let mut engine: Engine<u64, u64> = Engine::new();
    engine.add_collector(Box::new(VecCollector(vec![1, 2, 3, 4])));
    engine.add_strategy(Box::new(DoublingStrategy)); // <-- the only "wiring" line
    engine.add_executor(Box::new(SummingExecutor(sum.clone())));

    let mut set = engine.run().await.expect("engine starts");

    // Give the pipeline a moment to drain the finite collector, then stop tasks.
    // (Collectors finish; strategy/executor loops idle on closed channels.)
    for _ in 0..50 {
        if sum.load(Ordering::SeqCst) == (1 + 2 + 3 + 4) * 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    set.shutdown().await;

    // 2*(1+2+3+4) = 20
    assert_eq!(sum.load(Ordering::SeqCst), 20);
}
