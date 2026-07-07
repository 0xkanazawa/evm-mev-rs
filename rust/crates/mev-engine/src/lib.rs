//! `mev-engine` — the live arbitrage bot engine.
//!
//! Core is an alloy-native Collector/Strategy/Executor pipeline adapted from
//! Paradigm's Artemis. Concrete collectors, executors, discovery, the state
//! cache, and the REVM harness build on top (added in later phases). Strategies
//! live in their own crates and depend only on [`types`].

pub mod abi;
pub mod builder_client;
pub mod bundler;
pub mod collectors;
pub mod config;
pub mod decode;
pub mod discovery;
pub mod engine;
pub mod executors;
pub mod messages;
pub mod multi;
pub mod provider;
pub mod revm_sim;
pub mod sim;
pub mod types;
pub mod utils;
pub mod v4_quote;
pub mod curve_fetch;
pub mod v3_fetch;
pub mod wrapper_fetch;

pub use bundler::{ArbOpportunity, Flashloan, PathParam};
pub use engine::Engine;
pub use messages::{Action, Event, NewBlock};
pub use types::{Collector, CollectorMap, CollectorStream, Executor, ExecutorMap, Strategy};

/// Re-exported so strategy crates can name the provider type without a direct
/// alloy dependency.
pub use alloy::providers::DynProvider;
