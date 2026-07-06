//! Arbitrage transaction construction. Ports the old `bundler::order_tx`
//! calldata packing to alloy, and adds Artemis-style profit-aware gas bidding.
//!
//! Calldata layout (matches `V2ArbBot.sol`'s `fallback()` + `_execute`): a flat
//! sequence of 32-byte words with no function selector, so the call lands in
//! `fallback()`:
//!
//! ```text
//! word0  amountIn (uint256)
//! word1  useLoan  (uint256: 0=none, 1=Balancer, 2=UniswapV2 flashswap)
//! word2  loanPool (address)              // Balancer vault / UniV2 pair
//! word3  router_1 (address)              // then 3 words per hop:
//! word4  tokenIn_1(address)              //   router, tokenIn, tokenOut
//! word5  tokenOut_1(address)
//! ...    (repeated per hop)
//! ```
//! `_execute` derives `nhop = len(data)/0x60 - 1`.

use alloy_primitives::{Address, Bytes, U256};

/// Flashloan source selector, matching the contract's `useLoan` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flashloan {
    None = 0,
    Balancer = 1,
    UniswapV2 = 2,
}

/// One hop of the on-chain swap path.
#[derive(Debug, Clone, Copy)]
pub struct PathParam {
    pub router: Address,
    pub token_in: Address,
    pub token_out: Address,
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

#[inline]
fn push_u256(buf: &mut Vec<u8>, v: U256) {
    buf.extend_from_slice(&v.to_be_bytes::<32>());
}

#[inline]
fn push_addr(buf: &mut Vec<u8>, a: Address) {
    buf.extend_from_slice(&[0u8; 12]); // left-pad address to 32 bytes
    buf.extend_from_slice(a.as_slice());
}

/// Build the raw (selector-less) calldata for `V2ArbBot`'s `fallback()`.
pub fn build_arb_calldata(
    amount_in: U256,
    flashloan: Flashloan,
    loan_from: Address,
    path: &[PathParam],
) -> Bytes {
    let mut buf = Vec::with_capacity(32 * (3 + 3 * path.len()));
    push_u256(&mut buf, amount_in);
    push_u256(&mut buf, U256::from(flashloan as u64));
    push_addr(&mut buf, loan_from);
    for hop in path {
        push_addr(&mut buf, hop.router);
        push_addr(&mut buf, hop.token_in);
        push_addr(&mut buf, hop.token_out);
    }
    Bytes::from(buf)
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
    fn calldata_layout_is_packed_words() {
        let r = address!("1111111111111111111111111111111111111111");
        let ti = address!("2222222222222222222222222222222222222222");
        let to = address!("3333333333333333333333333333333333333333");
        let vault = address!("BA12222222228d8Ba445958a75a0704d566BF2C8");
        let data = build_arb_calldata(
            U256::from(1000u64),
            Flashloan::Balancer,
            vault,
            &[PathParam { router: r, token_in: ti, token_out: to }],
        );
        // 3 header words + 3 hop words = 6 words = 192 bytes.
        assert_eq!(data.len(), 192);
        // word0 = amountIn
        assert_eq!(U256::from_be_slice(&data[0..32]), U256::from(1000u64));
        // word1 = useLoan = 1 (Balancer)
        assert_eq!(U256::from_be_slice(&data[32..64]), U256::from(1u64));
        // word2 = loanPool (address right-aligned)
        assert_eq!(Address::from_slice(&data[64 + 12..96]), vault);
        // word3 = router_1
        assert_eq!(Address::from_slice(&data[96 + 12..128]), r);
        // nhop derivation the contract uses: len/0x60 - 1 == 1
        assert_eq!(data.len() / 0x60 - 1, 1);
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
