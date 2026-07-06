//! The unified `Event` and `Action` types every strategy/executor shares.
//!
//! Adding a strategy that reuses these variants needs no change here. A strategy
//! that needs a genuinely new input/output *additively* gets a new variant plus
//! a collector/executor — the engine dispatch never changes.

use alloy::rpc::types::Log;

use crate::bundler::ArbOpportunity;

/// A newly-sealed block with the fee data the strategy needs.
#[derive(Debug, Clone)]
pub struct NewBlock {
    pub number: u64,
    pub base_fee: u128,
    /// EIP-1559 projected base fee for block N+1 (see `utils::next_base_fee`).
    pub next_base_fee: u128,
}

/// Everything a collector can surface into the engine.
#[derive(Debug, Clone)]
pub enum Event {
    Block(NewBlock),
    /// A raw log (e.g. `Sync`/`Swap`) used to warm-update the state cache.
    Log(Log),
}

/// Everything an executor can carry out.
#[derive(Debug, Clone)]
pub enum Action {
    /// A sized arbitrage opportunity: the executor builds, (REVM-validates in
    /// Phase 3b), signs, and submits the transaction.
    Arb(Box<ArbOpportunity>),
}
