//! The unified `Event` and `Action` types every strategy/executor shares.
//!
//! Adding a strategy that reuses these variants needs no change here. A strategy
//! that needs a genuinely new input/output *additively* gets a new variant plus
//! a collector/executor — the engine dispatch never changes.

use alloy::rpc::types::{Log, TransactionRequest};
use alloy_primitives::Bytes;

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

/// A signed, ordered set of transactions to land in a target block.
#[derive(Debug, Clone)]
pub struct BundleAction {
    /// RLP-encoded signed transactions, in order.
    pub signed_txs: Vec<Bytes>,
    /// Block the bundle targets (usually current + 1).
    pub target_block: u64,
    /// Estimated profit in wei, for profit-aware bidding / logging.
    pub est_profit_wei: u128,
}

/// Everything an executor can carry out.
#[derive(Debug, Clone)]
pub enum Action {
    /// Submit a bundle to builders / relay (Phase 3: multi-builder + REVM sim).
    SubmitBundle(BundleAction),
    /// Submit a single tx to the public mempool (profit-aware gas bidding).
    SubmitTx(Box<TransactionRequest>),
}
