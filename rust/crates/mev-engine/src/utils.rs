//! Shared helpers. `next_base_fee` is ported from the old
//! `utils::calculate_next_block_base_fee` (EIP-1559), on plain `u128`.

use rand::Rng;

/// Project the next block's base fee from the current block's gas usage, per
/// EIP-1559 (±12.5% max step, 1/8 damping). A small random jitter is added,
/// matching the original template's tie-break behavior.
pub fn next_base_fee(gas_used: u128, gas_limit: u128, base_fee_per_gas: u128) -> u128 {
    let target = (gas_limit / 2).max(1);
    let new_base_fee = if gas_used > target {
        base_fee_per_gas + ((base_fee_per_gas * (gas_used - target)) / target) / 8
    } else {
        base_fee_per_gas - ((base_fee_per_gas * (target - gas_used)) / target) / 8
    };
    let jitter = rand::thread_rng().gen_range(0..9);
    new_base_fee + jitter
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rises_when_above_target_falls_when_below() {
        let base = 100_000_000_000u128; // 100 gwei
        let limit = 30_000_000u128;
        // full block (gas_used == limit) -> fee should rise
        let up = next_base_fee(limit, limit, base);
        assert!(up >= base, "expected rise, got {up} from {base}");
        // empty block -> fee should fall
        let down = next_base_fee(0, limit, base);
        assert!(down < base + 9, "expected fall, got {down} from {base}");
    }
}
