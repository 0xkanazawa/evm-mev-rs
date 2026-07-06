//! Arbitrage transaction construction: ABI-encodes `V3ArbBot.execute(amountIn,
//! loanType, loanPool, Hop[])` (a typed call, not the old bit-packed fallback
//! calldata), and adds Artemis-style profit-aware gas bidding.

use alloy::sol_types::SolCall;
use alloy_primitives::{aliases::U24, Address, Bytes, U256};

use crate::abi::{executeCall, Hop};

/// Flashloan source selector, matching the contract's `loanType` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flashloan {
    None = 0,
    /// Balancer vault flashloan (fee-free).
    Balancer = 1,
    /// Uniswap V2 pair flash-swap (0.30% premium).
    UniswapV2 = 2,
    /// Uniswap V3 pool `flash()` (the pool's fee-tier premium; `loan_from` is a
    /// V3 pool holding the borrowed token).
    UniswapV3 = 3,
}

/// One hop of the on-chain swap path.
#[derive(Debug, Clone, Copy)]
pub struct PathParam {
    /// 0 = Uniswap V2, 1 = Uniswap V3.
    pub variant: u8,
    pub router: Address,
    pub token_in: Address,
    pub token_out: Address,
    /// V3 fee tier in pips (ignored for V2).
    pub fee: u32,
}

/// A sized, ready-to-submit arbitrage opportunity emitted by a strategy. The
/// executor turns this into a signed transaction.
#[derive(Debug, Clone)]
pub struct ArbOpportunity {
    pub bot_address: Address,
    pub amount_in: U256,
    pub flashloan: Flashloan,
    pub loan_from: Address,
    pub path: Vec<PathParam>,
    /// Estimated profit in wei (converted from base-token units by the strategy
    /// via the base/WETH pool when available; 0 if unknown).
    pub est_profit_wei: u128,
    pub target_block: u64,
    pub gas_estimate: u64,
}

/// ABI-encode the `V3ArbBot.execute(...)` call (selector + typed `Hop[]`).
pub fn build_arb_calldata(
    amount_in: U256,
    flashloan: Flashloan,
    loan_from: Address,
    path: &[PathParam],
) -> Bytes {
    let hops: Vec<Hop> = path
        .iter()
        .map(|p| Hop {
            variant: p.variant,
            router: p.router,
            tokenIn: p.token_in,
            tokenOut: p.token_out,
            fee: U24::from(p.fee),
        })
        .collect();
    let call = executeCall {
        amountIn: amount_in,
        loanType: flashloan as u8,
        loanPool: loan_from,
        hops,
    };
    Bytes::from(call.abi_encode())
}

/// Profit-aware EIP-1559 fees (Artemis `GasBidInfo`): break-even gas price is
/// `profit_wei / gas`, and we bid `bid_percentage`% of the headroom above the
/// next base fee as priority fee. Falls back to `default_tip_wei` when profit is
/// unknown. Returns `(max_priority_fee_per_gas, max_fee_per_gas)`.
pub fn profit_aware_fees(
    est_profit_wei: u128,
    gas: u64,
    next_base_fee: u128,
    bid_percentage: u64,
    default_tip_wei: u128,
) -> (u128, u128) {
    let gas = gas.max(1) as u128;
    let priority = if est_profit_wei == 0 {
        default_tip_wei
    } else {
        let breakeven_gas_price = est_profit_wei / gas;
        let headroom = breakeven_gas_price.saturating_sub(next_base_fee);
        (headroom * bid_percentage as u128 / 100).max(1)
    };
    let max_fee = next_base_fee.saturating_mul(2).saturating_add(priority);
    (priority, max_fee)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_primitives::address;

    #[test]
    fn calldata_encodes_execute_call() {
        let r = address!("1111111111111111111111111111111111111111");
        let ti = address!("2222222222222222222222222222222222222222");
        let to = address!("3333333333333333333333333333333333333333");
        let vault = address!("BA12222222228d8Ba445958a75a0704d566BF2C8");
        let data = build_arb_calldata(
            U256::from(1000u64),
            Flashloan::Balancer,
            vault,
            &[PathParam { variant: 1, router: r, token_in: ti, token_out: to, fee: 500 }],
        );
        // Starts with the execute() selector.
        assert_eq!(&data[0..4], &executeCall::SELECTOR);
        // Decodes back to the same arguments.
        let decoded = executeCall::abi_decode(&data).expect("decode");
        assert_eq!(decoded.amountIn, U256::from(1000u64));
        assert_eq!(decoded.loanType, 1u8);
        assert_eq!(decoded.loanPool, vault);
        assert_eq!(decoded.hops.len(), 1);
        assert_eq!(decoded.hops[0].variant, 1u8);
        assert_eq!(decoded.hops[0].router, r);
        assert_eq!(decoded.hops[0].tokenIn, ti);
        assert_eq!(decoded.hops[0].fee, U24::from(500u32));
    }

    #[test]
    fn loan_type_values_match_contract() {
        let vault = address!("BA12222222228d8Ba445958a75a0704d566BF2C8");
        let hop = [PathParam {
            variant: 0,
            router: vault,
            token_in: vault,
            token_out: vault,
            fee: 0,
        }];
        for (fl, want) in [
            (Flashloan::None, 0u8),
            (Flashloan::Balancer, 1),
            (Flashloan::UniswapV2, 2),
            (Flashloan::UniswapV3, 3),
        ] {
            let data = build_arb_calldata(U256::from(1u64), fl, vault, &hop);
            let decoded = executeCall::abi_decode(&data).expect("decode");
            assert_eq!(decoded.loanType, want, "{fl:?}");
        }
    }

    #[test]
    fn gas_bid_uses_breakeven_and_percentage() {
        // profit 1e16 wei, 500k gas -> breakeven 2e10 wei/gas (20 gwei).
        let (prio, max_fee) = profit_aware_fees(10_000_000_000_000_000, 500_000, 5_000_000_000, 50, 1);
        // breakeven 20 gwei - 5 gwei base = 15 gwei headroom, 50% = 7.5 gwei tip
        assert_eq!(prio, 7_500_000_000);
        assert!(max_fee > prio);
    }

    #[test]
    fn gas_bid_falls_back_without_profit() {
        let (prio, _) = profit_aware_fees(0, 500_000, 5_000_000_000, 50, 42);
        assert_eq!(prio, 42);
    }
}
