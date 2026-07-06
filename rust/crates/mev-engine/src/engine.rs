//! The engine runtime: fans events from collectors to strategies to executors
//! over broadcast channels, one Tokio task per component. Alloy-native
//! re-implementation of Artemis's `artemis-core/src/engine.rs`.
//!
//! Adding a strategy/collector/executor is `add_*` + `run` — this file never
//! changes to support a new strategy.

use crate::types::{Collector, Executor, Strategy};
use log::{error, info};
use tokio::sync::broadcast::{self, Sender};
use tokio::task::JoinSet;

/// Event-processing engine, generic over the unified event `E` and action `A`.
pub struct Engine<E, A> {
    collectors: Vec<Box<dyn Collector<E>>>,
    strategies: Vec<Box<dyn Strategy<E, A>>>,
    executors: Vec<Box<dyn Executor<A>>>,
    event_channel_capacity: usize,
    action_channel_capacity: usize,
}

impl<E, A> Default for Engine<E, A> {
    fn default() -> Self {
        Self {
            collectors: vec![],
            strategies: vec![],
            executors: vec![],
            event_channel_capacity: 512,
            action_channel_capacity: 512,
        }
    }
}

impl<E, A> Engine<E, A>
where
    E: Send + Clone + 'static,
    A: Send + Clone + 'static,
{
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_event_capacity(mut self, cap: usize) -> Self {
        self.event_channel_capacity = cap;
        self
    }

    pub fn with_action_capacity(mut self, cap: usize) -> Self {
        self.action_channel_capacity = cap;
        self
    }

    pub fn add_collector(&mut self, collector: Box<dyn Collector<E>>) {
        self.collectors.push(collector);
    }

    pub fn add_strategy(&mut self, strategy: Box<dyn Strategy<E, A>>) {
        self.strategies.push(strategy);
    }

    pub fn add_executor(&mut self, executor: Box<dyn Executor<A>>) {
        self.executors.push(executor);
    }

    /// Bootstrap strategies (`sync_state`), then spawn one task per component.
    /// Returns the `JoinSet` for the caller to drive. Data flow:
    /// collectors → (event broadcast) → strategies → (action broadcast) → executors.
    ///
    /// Broadcast channels drop the oldest message for a lagging receiver
    /// (`RecvError::Lagged`) rather than blocking senders — the pipeline favors
    /// low latency over guaranteed delivery, same trade-off as Artemis.
    pub async fn run(self) -> Result<JoinSet<()>, Box<dyn std::error::Error>> {
        let (event_sender, _): (Sender<E>, _) = broadcast::channel(self.event_channel_capacity);
        let (action_sender, _): (Sender<A>, _) = broadcast::channel(self.action_channel_capacity);

        let mut set = JoinSet::new();

        // Executors: each receives every action.
        for executor in self.executors {
            let mut action_receiver = action_sender.subscribe();
            set.spawn(async move {
                info!("starting executor");
                loop {
                    match action_receiver.recv().await {
                        Ok(action) => {
                            if let Err(e) = executor.execute(action).await {
                                error!("error executing action: {e:?}");
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(n)) => {
                            error!("executor lagged, dropped {n} actions");
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            });
        }

        // Strategies: sync_state first (sequential), then one task each.
        for mut strategy in self.strategies {
            let mut event_receiver = event_sender.subscribe();
            let action_sender = action_sender.clone();
            strategy.sync_state().await?;
            set.spawn(async move {
                info!("starting strategy");
                loop {
                    match event_receiver.recv().await {
                        Ok(event) => {
                            for action in strategy.process_event(event).await {
                                // Err only means "no executor subscribers"; the
                                // payload is intentionally not logged so E/A need
                                // not be `Debug`.
                                if action_sender.send(action).is_err() {
                                    error!("no executors listening; action dropped");
                                }
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(n)) => {
                            error!("strategy lagged, dropped {n} events");
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            });
        }

        // Collectors: forward every stream item onto the event channel.
        for collector in self.collectors {
            let event_sender = event_sender.clone();
            set.spawn(async move {
                info!("starting collector");
                let mut stream = match collector.get_event_stream().await {
                    Ok(s) => s,
                    Err(e) => {
                        error!("collector failed to start: {e:?}");
                        return;
                    }
                };
                use tokio_stream::StreamExt;
                while let Some(event) = stream.next().await {
                    // Err only means "no live subscribers yet"; drop and continue.
                    let _ = event_sender.send(event);
                }
            });
        }

        Ok(set)
    }
}
