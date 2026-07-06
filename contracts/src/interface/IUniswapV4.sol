// SPDX-License-Identifier: UNLICENSED
pragma solidity ^0.8.13;

/// Minimal Uniswap V4 surface for the executor scaffold. The full PoolManager
/// ABI (PoolKey, BalanceDelta, Currency, swap/settle/take/sync) is intentionally
/// not reproduced here — this is a skeleton (see V4ArbExecutor.sol).
interface IPoolManager {
    /// Unlock the manager; the caller's `unlockCallback` runs with `data`.
    function unlock(bytes calldata data) external returns (bytes memory);
}

/// Callback invoked by `IPoolManager.unlock`.
interface IUnlockCallback {
    function unlockCallback(bytes calldata data) external returns (bytes memory);
}
