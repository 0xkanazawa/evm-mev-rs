//! Per-variant AMM pricing math.

pub mod v2 {
    //! Uniswap V2 constant-product math, ported 1:1 from the original
    //! `simulator.rs::UniswapV2Simulator` onto `alloy_primitives::U256`.

    use alloy_primitives::U256;

    /// `U256 -> f64` (alloy has no direct cast). Saturates for out-of-range
    /// values; fine for realistic reserve magnitudes.
    #[inline]
    pub fn u256_to_f64(v: U256) -> f64 {
        v.saturating_to::<u128>() as f64
    }

    /// Output amount for a constant-product swap.
    ///
    /// NOTE — bespoke fee encoding preserved from the original template: `fee`
    /// is the pool's native value (e.g. SushiSwap's `300`), and the effective
    /// multiplier is `1000 - fee/100` over a denominator of `1000`. For a 0.30%
    /// pool that is `997/1000`, matching canonical Uniswap V2. Kept verbatim so
    /// results are bit-identical to the pre-refactor bot; normalize before here
    /// if you onboard pools whose `fee` is encoded differently.
    #[inline]
    pub fn get_amount_out(
        amount_in: U256,
        reserve_in: U256,
        reserve_out: U256,
        fee: U256,
    ) -> Option<U256> {
        if reserve_in.is_zero() || reserve_out.is_zero() {
            return None;
        }
        let fee = fee / U256::from(100);
        let amount_in_with_fee = amount_in * (U256::from(1000) - fee);
        let numerator = amount_in_with_fee * reserve_out;
        let denominator = reserve_in * U256::from(1000) + amount_in_with_fee;
        numerator.checked_div(denominator)
    }

    /// Spot price `reserve1/reserve0` normalized for decimals. Ported from
    /// `reserves_to_price`; `token0_in == true` returns token1-per-token0.
    pub fn reserves_to_price(
        reserve0: U256,
        reserve1: U256,
        decimals0: u8,
        decimals1: u8,
        token0_in: bool,
    ) -> f64 {
        let r0 = u256_to_f64(reserve0);
        let r1 = u256_to_f64(reserve1);
        if r0 == 0.0 || r1 == 0.0 {
            return 0.0;
        }
        let mult = 10f64.powi(decimals0 as i32 - decimals1 as i32);
        let price = (r1 / r0) * mult;
        if token0_in {
            price
        } else {
            1.0 / price
        }
    }
}

pub mod v3 {
    //! Uniswap V3 concentrated-liquidity math.
    //!
    //! SCAFFOLD (Phase 4): the full tick-crossing swap loop (sqrtPriceX96,
    //! liquidity, tick bitmap) will be implemented here, reusing `amms` tick
    //! math. Until then V3 pools return `None` from offline quoting and are
    //! priced by the engine's REVM oracle.

    use crate::pool::Pool;
    use alloy_primitives::U256;

    #[inline]
    pub fn get_amount_out(_pool: &Pool, _amount_in: U256, _zero_for_one: bool) -> Option<U256> {
        None
    }
}
