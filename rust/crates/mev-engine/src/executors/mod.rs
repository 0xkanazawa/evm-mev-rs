//! Concrete executors: carry out engine actions. Adapted from Artemis's
//! `mempool_executor` / `flashbots_executor` (ethers→alloy).

pub mod arb;

pub use arb::{ArbExecutor, SimBackend, SubmitMode};
