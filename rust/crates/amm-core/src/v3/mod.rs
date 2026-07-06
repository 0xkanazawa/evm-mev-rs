//! Uniswap V3 concentrated-liquidity math, ported to alloy 2.1 `U256`
//! (the `amms`/`uniswap_v3_math` crates pin alloy 1.x and are incompatible).
//!
//! Verified two ways: unit tests against Uniswap SDK reference values, and a
//! live-chain test comparing [`get_amount_out`] to the on-chain QuoterV2.

pub mod full_math;
pub mod sqrt_price_math;
pub mod swap_math;
pub mod tick_math;

pub use swap_math::get_amount_out;
