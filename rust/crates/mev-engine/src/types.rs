//! The Collector / Strategy / Executor trait triad and the map adapters that
//! lift heterogeneous concrete components into one unified `Event`/`Action`
//! type. Alloy-native re-implementation of Artemis's `artemis-core/src/types.rs`
//! (patterns preserved; no ethers dependency).
//!
//! A new strategy plugs in by implementing [`Strategy`] over the shared
//! `Event`/`Action` enums — the engine and these traits never change.

use anyhow::Result;
use async_trait::async_trait;
use futures::Stream;
use std::pin::Pin;

/// A stream of events emitted by a [`Collector`].
pub type CollectorStream<'a, E> = Pin<Box<dyn Stream<Item = E> + Send + 'a>>;

/// Turns an external source (blocks, logs, mempool, …) into a stream of `E`.
#[async_trait]
pub trait Collector<E>: Send + Sync {
    async fn get_event_stream(&self) -> Result<CollectorStream<'_, E>>;
}

/// Stateful opportunity logic: bootstrap once via [`sync_state`](Strategy::sync_state),
/// then map each event to zero or more actions.
#[async_trait]
pub trait Strategy<E, A>: Send + Sync {
    /// Load any state the strategy needs before the event loop starts.
    async fn sync_state(&mut self) -> Result<()> {
        Ok(())
    }

    /// React to one event, producing any resulting actions.
    async fn process_event(&mut self, event: E) -> Vec<A>;
}

/// Executes an action in some domain (bundle relay, public mempool, …).
#[async_trait]
pub trait Executor<A>: Send + Sync {
    async fn execute(&self, action: A) -> Result<()>;
}

/// Adapts a `Collector<E1>` into a `Collector<E2>` by mapping each event —
/// used to lift a concrete collector's event into the unified `Event` enum
/// (e.g. `|b| Event::Block(b)`).
pub struct CollectorMap<E, F> {
    collector: Box<dyn Collector<E>>,
    f: F,
}

impl<E, F> CollectorMap<E, F> {
    pub fn new(collector: Box<dyn Collector<E>>, f: F) -> Self {
        Self { collector, f }
    }
}

#[async_trait]
impl<E1, E2, F> Collector<E2> for CollectorMap<E1, F>
where
    E1: Send + Sync + 'static,
    E2: Send + Sync + 'static,
    F: Fn(E1) -> E2 + Send + Sync + Clone + 'static,
{
    async fn get_event_stream(&self) -> Result<CollectorStream<'_, E2>> {
        use futures::StreamExt;
        let stream = self.collector.get_event_stream().await?;
        let f = self.f.clone();
        Ok(Box::pin(stream.map(f)))
    }
}

/// Adapts an `Executor<A2>` into an `Executor<A1>` via a *filter-map*
/// `A1 -> Option<A2>`. Since every executor receives every broadcast action,
/// `None` means "this action isn't for me" (a no-op) — this is the demux that
/// routes each unified `Action` variant to the executor that handles it.
pub struct ExecutorMap<A, F> {
    executor: Box<dyn Executor<A>>,
    f: F,
}

impl<A, F> ExecutorMap<A, F> {
    pub fn new(executor: Box<dyn Executor<A>>, f: F) -> Self {
        Self { executor, f }
    }
}

#[async_trait]
impl<A1, A2, F> Executor<A1> for ExecutorMap<A2, F>
where
    A1: Send + Sync + 'static,
    A2: Send + Sync + 'static,
    F: Fn(A1) -> Option<A2> + Send + Sync + Clone + 'static,
{
    async fn execute(&self, action: A1) -> Result<()> {
        match (self.f)(action) {
            Some(a) => self.executor.execute(a).await,
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    // Executor that counts forwarded actions via a shared handle.
    struct RecordingExec(Arc<AtomicUsize>);

    #[async_trait]
    impl Executor<u8> for RecordingExec {
        async fn execute(&self, _action: u8) -> Result<()> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    #[derive(Clone)]
    enum Unified {
        Mine(u8),
        Other,
    }

    #[tokio::test]
    async fn executor_map_filters_unrelated_actions() {
        let count = Arc::new(AtomicUsize::new(0));
        let mapped = ExecutorMap::new(
            Box::new(RecordingExec(count.clone())),
            |a: Unified| match a {
                Unified::Mine(x) => Some(x),
                Unified::Other => None,
            },
        );
        // Unrelated action -> None -> no-op (no forward, no error).
        mapped.execute(Unified::Other).await.unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 0);
        // Relevant action -> Some -> forwarded exactly once.
        mapped.execute(Unified::Mine(7)).await.unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }
}
