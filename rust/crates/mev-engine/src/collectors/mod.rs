//! Concrete collectors: turn provider subscriptions into engine events. Replace
//! the old free-standing `streams.rs` producers.

pub mod block;
pub mod log;

pub use block::BlockCollector;
pub use log::LogCollector;
