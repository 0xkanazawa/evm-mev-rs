//! Pool identity, per-variant state, and the [`AmmPool`] quoting abstraction.
//!
//! Design: a single concrete [`Pool`] struct carries an enum [`PoolState`]. The
//! hot loop quotes through [`AmmPool::get_amount_out`], which matches on the
//! state enum — static dispatch, inlinable, no vtable and no heap. `dyn` is
//! avoided entirely on the pricing path; variant handling is an enum match.

use alloy_primitives::{Address, B256, U256};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::math;
use crate::v3;

/// Which AMM family a pool belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DexVariant {
    UniswapV2,
    UniswapV3,
    UniswapV4,
    /// Curve StableSwap 2-coin plain pool.
    CurveStableSwap,
    /// Rate-based wrapper/vault conversion (wstETH, ERC-4626, …) — not an AMM;
    /// converts share<->asset at a deterministic rate via a wrap/unwrap call.
    Wrapper,
}

impl DexVariant {
    /// Integer tag used in the on-disk pool cache (kept compatible with the old
    /// CSV: 2 = V2, 3 = V3; 4 = V4, 5 = Curve, 6 = Wrapper are new).
    pub fn tag(&self) -> u8 {
        match self {
            DexVariant::UniswapV2 => 2,
            DexVariant::UniswapV3 => 3,
            DexVariant::UniswapV4 => 4,
            DexVariant::CurveStableSwap => 5,
            DexVariant::Wrapper => 6,
        }
    }

    pub fn from_tag(tag: u8) -> Option<Self> {
        match tag {
            2 => Some(DexVariant::UniswapV2),
            3 => Some(DexVariant::UniswapV3),
            4 => Some(DexVariant::UniswapV4),
            5 => Some(DexVariant::CurveStableSwap),
            6 => Some(DexVariant::Wrapper),
            _ => None,
        }
    }
}

/// Which wrapper/vault conversion a [`WrapperState`] represents. Determines the
/// on-chain call used to execute the hop (pricing is the same linear rate).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WrapperKind {
    /// Lido wstETH <-> stETH (`wrap`/`unwrap`, rate = `stEthPerToken`).
    WstEth,
    /// ERC-4626 vault share <-> asset (`deposit`/`redeem`, rate =
    /// `convertToAssets`).
    Erc4626,
}

/// A pool's on-chain identity. V2/V3 pools are addressable contracts; a V4 pool
/// is a `poolId` key inside the singleton `PoolManager`, so it has no address of
/// its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PoolId {
    /// V2 / V3 contract address.
    Address(Address),
    /// V4 `poolId = keccak(PoolKey)`.
    Hash(B256),
}

impl From<Address> for PoolId {
    fn from(a: Address) -> Self {
        PoolId::Address(a)
    }
}

impl From<B256> for PoolId {
    fn from(h: B256) -> Self {
        PoolId::Hash(h)
    }
}

/// Uniswap V2 constant-product reserves. Replaces the old `multi::Reserve`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct V2State {
    pub reserve0: U256,
    pub reserve1: U256,
}

/// Uniswap V3 concentrated-liquidity state, including the resident tick map
/// (`tick -> liquidityNet`) needed for offline tick-crossing simulation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct V3State {
    pub sqrt_price_x96: U256,
    pub liquidity: u128,
    pub tick: i32,
    /// Initialized ticks -> liquidityNet, seeded by the engine.
    pub ticks: BTreeMap<i32, i128>,
}

/// Uniswap V4 singleton state. Scaffold only — pricing is delegated to REVM
/// until closed-form V4 math + hook policy are implemented.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct V4State {
    pub sqrt_price_x96: U256,
    pub liquidity: u128,
    pub tick: i32,
}

/// Curve StableSwap 2-coin plain-pool state. `amp` is the precise amplification
/// (`A() * 100`); `precision_mul[k] = 10^(18 - decimals_k)` normalizes raw
/// `balances` to a common 1e18 precision; `fee` is over `curve::FEE_DENOMINATOR`.
/// Coins are held in on-chain `coins(0)`/`coins(1)` order (NOT sorted), so
/// [`Pool::token0`]/`token1` map to coin index 0/1.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CurveState {
    pub amp: U256,
    pub balances: [U256; 2],
    pub precision_mul: [U256; 2],
    pub fee: U256,
}

/// Rate-based wrapper conversion state. Models a linear `share <-> asset`
/// conversion: `assets = shares * rate / one_share`, where `one_share =
/// 10^share_decimals` and `rate = assets-per-one-whole-share` (in asset units).
/// [`Pool::token0`] is the share, `token1` the asset. The rate drifts slowly
/// (staking rewards / yield) and is re-seeded from chain, not per-swap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WrapperState {
    pub kind: WrapperKind,
    pub one_share: U256,
    pub rate: U256,
}

/// Per-variant mutable pool state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PoolState {
    V2(V2State),
    V3(V3State),
    V4(V4State),
    Curve(CurveState),
    Wrapper(WrapperState),
}

/// A tradable pool: static metadata + mutable [`PoolState`].
///
/// Tokens are stored in canonical `token0 < token1` order. `fee` keeps the
/// pool's *native* encoding (for V2 SushiSwap-style forks that is the value the
/// original template fed into its fee math; see [`math::v2::get_amount_out`]).
#[derive(Debug, Clone)]
pub struct Pool {
    pub id: PoolId,
    pub variant: DexVariant,
    pub token0: Address,
    pub token1: Address,
    pub decimals0: u8,
    pub decimals1: u8,
    /// Fee in the pool's native encoding (V2: e.g. 300; V3/V4: hundredths of a bip).
    pub fee: u32,
    /// V3/V4 tick spacing (0 for V2).
    pub tick_spacing: i32,
    /// V4 hooks contract (zero for V2/V3).
    pub hooks: Address,
    pub state: PoolState,
}

impl Pool {
    /// Construct a V2 pool with zeroed reserves (seeded later by the engine).
    pub fn new_v2(
        address: Address,
        token0: Address,
        token1: Address,
        decimals0: u8,
        decimals1: u8,
        fee: u32,
    ) -> Self {
        Pool {
            id: PoolId::Address(address),
            variant: DexVariant::UniswapV2,
            token0,
            token1,
            decimals0,
            decimals1,
            fee,
            tick_spacing: 0,
            hooks: Address::ZERO,
            state: PoolState::V2(V2State::default()),
        }
    }

    /// Construct a V3 pool. `fee` is the fee tier in pips (500/3000/10000).
    #[allow(clippy::too_many_arguments)]
    pub fn new_v3(
        address: Address,
        token0: Address,
        token1: Address,
        decimals0: u8,
        decimals1: u8,
        fee: u32,
        tick_spacing: i32,
        state: V3State,
    ) -> Self {
        Pool {
            id: PoolId::Address(address),
            variant: DexVariant::UniswapV3,
            token0,
            token1,
            decimals0,
            decimals1,
            fee,
            tick_spacing,
            hooks: Address::ZERO,
            state: PoolState::V3(state),
        }
    }

    /// Construct a Curve 2-coin plain StableSwap pool. `coin0`/`coin1` are in
    /// on-chain `coins(0)`/`coins(1)` order (not address-sorted).
    #[allow(clippy::too_many_arguments)]
    pub fn new_curve(
        address: Address,
        coin0: Address,
        coin1: Address,
        decimals0: u8,
        decimals1: u8,
        state: CurveState,
    ) -> Self {
        Pool {
            id: PoolId::Address(address),
            variant: DexVariant::CurveStableSwap,
            token0: coin0,
            token1: coin1,
            decimals0,
            decimals1,
            fee: 0,
            tick_spacing: 0,
            hooks: Address::ZERO,
            state: PoolState::Curve(state),
        }
    }

    /// Construct a wrapper/vault conversion "pool". `share` is the wrapper token
    /// (wstETH / vault share), `asset` the underlying (stETH / vault asset).
    pub fn new_wrapper(
        address: Address,
        share: Address,
        asset: Address,
        decimals_share: u8,
        decimals_asset: u8,
        state: WrapperState,
    ) -> Self {
        Pool {
            id: PoolId::Address(address),
            variant: DexVariant::Wrapper,
            token0: share,
            token1: asset,
            decimals0: decimals_share,
            decimals1: decimals_asset,
            fee: 0,
            tick_spacing: 0,
            hooks: Address::ZERO,
            state: PoolState::Wrapper(state),
        }
    }

    /// The other token in the pair given one side.
    pub fn other_token(&self, token: Address) -> Option<Address> {
        if token == self.token0 {
            Some(self.token1)
        } else if token == self.token1 {
            Some(self.token0)
        } else {
            None
        }
    }

    pub fn has_token(&self, token: Address) -> bool {
        token == self.token0 || token == self.token1
    }

    /// Overwrite V2 reserves (called by the engine on a decoded `Sync` log or a
    /// cold multicall seed). Returns whether the value changed.
    pub fn set_v2_reserves(&mut self, reserve0: U256, reserve1: U256) -> bool {
        match &mut self.state {
            PoolState::V2(s) => {
                let changed = s.reserve0 != reserve0 || s.reserve1 != reserve1;
                s.reserve0 = reserve0;
                s.reserve1 = reserve1;
                changed
            }
            _ => false,
        }
    }

    /// Replace the whole V3 state (called on the cold seed with fetched
    /// `slot0`/`liquidity`/ticks). No-op for non-V3 pools.
    pub fn set_v3_full_state(&mut self, state: V3State) {
        if let PoolState::V3(s) = &mut self.state {
            *s = state;
        }
    }

    /// Warm-update V3 price/liquidity/tick from a decoded `Swap` log, keeping the
    /// resident tick map (which only changes on Mint/Burn). Returns whether
    /// anything changed.
    pub fn set_v3_state(&mut self, sqrt_price_x96: U256, liquidity: u128, tick: i32) -> bool {
        match &mut self.state {
            PoolState::V3(s) => {
                let changed =
                    s.sqrt_price_x96 != sqrt_price_x96 || s.liquidity != liquidity || s.tick != tick;
                s.sqrt_price_x96 = sqrt_price_x96;
                s.liquidity = liquidity;
                s.tick = tick;
                changed
            }
            _ => false,
        }
    }

    /// Replace the whole Curve state (cold seed with fetched
    /// amp/balances/fee/precision). No-op for non-Curve pools.
    pub fn set_curve_full_state(&mut self, state: CurveState) {
        if let PoolState::Curve(s) = &mut self.state {
            *s = state;
        }
    }

    /// Update a wrapper's conversion rate (drifts with staking rewards / yield;
    /// refreshed periodically). Returns whether it changed.
    pub fn set_wrapper_rate(&mut self, rate: U256) -> bool {
        match &mut self.state {
            PoolState::Wrapper(w) => {
                let changed = w.rate != rate;
                w.rate = rate;
                changed
            }
            _ => false,
        }
    }

    /// Warm-update Curve coin balances (the only per-swap-varying field; `amp`
    /// and `fee` change rarely and are refreshed on re-seed). Returns whether
    /// anything changed.
    pub fn set_curve_balances(&mut self, balances: [U256; 2]) -> bool {
        match &mut self.state {
            PoolState::Curve(s) => {
                let changed = s.balances != balances;
                s.balances = balances;
                changed
            }
            _ => false,
        }
    }
}

/// Static-dispatch quoting interface. Implemented directly on the concrete
/// [`Pool`]; the hot loop calls it without indirection.
pub trait AmmPool {
    fn id(&self) -> PoolId;
    fn tokens(&self) -> (Address, Address);
    fn variant(&self) -> DexVariant;

    /// Off-chain output quote for swapping `amount_in` of `token_in`. Returns
    /// `None` when the pool cannot be priced offline (unseeded state, wrong
    /// token, or a variant whose closed-form math is not yet implemented — V3
    /// full math is Phase 4, V4 is REVM-only).
    fn get_amount_out(&self, amount_in: U256, token_in: Address) -> Option<U256>;
}

#[cfg(test)]
mod wrapper_tests {
    use super::*;
    use alloy_primitives::address;

    #[test]
    fn wrapper_rate_converts_both_directions() {
        let e18 = U256::from(10u64).pow(U256::from(18));
        // 1 share = 1.2 asset (e.g. wstETH at 1.2 stETH/wstETH).
        let state = WrapperState {
            kind: WrapperKind::WstEth,
            one_share: e18,
            rate: e18 * U256::from(12) / U256::from(10),
        };
        let share = address!("7f39C581F595B53c5cb19bD0b3f8dA6c935E2Ca0"); // wstETH
        let asset = address!("ae7ab96520DE3A18E5e111B5EaAb095312D7fE84"); // stETH
        let p = Pool::new_wrapper(share, share, asset, 18, 18, state);

        // 1 share -> 1.2 asset.
        let out = p.get_amount_out(e18, share).unwrap();
        assert_eq!(out, e18 * U256::from(12) / U256::from(10));
        // 1.2 asset -> ~1 share (round-trips).
        let back = p.get_amount_out(out, asset).unwrap();
        assert_eq!(back, e18);
    }
}

impl AmmPool for Pool {
    #[inline]
    fn id(&self) -> PoolId {
        self.id
    }

    #[inline]
    fn tokens(&self) -> (Address, Address) {
        (self.token0, self.token1)
    }

    #[inline]
    fn variant(&self) -> DexVariant {
        self.variant
    }

    #[inline]
    fn get_amount_out(&self, amount_in: U256, token_in: Address) -> Option<U256> {
        let zero_for_one = token_in == self.token0;
        if !zero_for_one && token_in != self.token1 {
            return None;
        }
        match &self.state {
            PoolState::V2(s) => {
                let (reserve_in, reserve_out) = if zero_for_one {
                    (s.reserve0, s.reserve1)
                } else {
                    (s.reserve1, s.reserve0)
                };
                math::v2::get_amount_out(amount_in, reserve_in, reserve_out, U256::from(self.fee))
            }
            // Concentrated-liquidity tick-crossing swap. `fee` for V3 is the
            // fee tier in pips (500/3000/10000); ticks are resident in state.
            PoolState::V3(s) => v3::get_amount_out(
                s.sqrt_price_x96,
                s.liquidity,
                s.tick,
                self.fee,
                &s.ticks,
                amount_in,
                zero_for_one,
            ),
            // Curve StableSwap: coins are in on-chain order, so token0 -> i=0.
            PoolState::Curve(s) => {
                let (i, j) = if zero_for_one { (0, 1) } else { (1, 0) };
                crate::curve::get_dy(
                    i,
                    j,
                    amount_in,
                    &s.balances,
                    &s.precision_mul,
                    s.amp,
                    s.fee,
                )
            }
            // Wrapper: linear rate conversion. token0 = share, token1 = asset.
            PoolState::Wrapper(w) => {
                if zero_for_one {
                    // share -> asset
                    Some(amount_in * w.rate / w.one_share)
                } else {
                    // asset -> share
                    if w.rate.is_zero() {
                        None
                    } else {
                        Some(amount_in * w.one_share / w.rate)
                    }
                }
            }
            // V4 has no closed-form offline quote (singleton + flash accounting +
            // hooks). It is priced by the REVM fork oracle instead — see
            // `mev_engine::v4_quote` (this `None` routes callers there).
            PoolState::V4(_) => None,
        }
    }
}
