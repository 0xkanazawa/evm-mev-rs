//! `mev-engine` — the live arbitrage bot engine.
//!
//! Core is an alloy-native Collector/Strategy/Executor pipeline adapted from
//! Paradigm's Artemis. Concrete collectors, executors, discovery, the state
//! cache, and the REVM harness build on top (added in later phases). Strategies
//! live in their own crates and depend only on [`types`].

pub mod engine;
pub mod types;

pub use engine::Engine;
pub use types::{Collector, CollectorMap, CollectorStream, Executor, ExecutorMap, Strategy};
