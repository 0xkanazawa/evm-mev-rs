// SPDX-License-Identifier: UNLICENSED
pragma solidity ^0.8.13;

/// Minimal Curve StableSwap plain-pool surface. `exchange` swaps `dx` of coin
/// `i` for coin `j`, sending the output to the caller.
interface ICurvePool {
    function exchange(int128 i, int128 j, uint256 dx, uint256 min_dy) external returns (uint256);
}
