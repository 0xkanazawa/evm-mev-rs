// SPDX-License-Identifier: UNLICENSED
pragma solidity ^0.8.13;

/// Lido wstETH wrap/unwrap. `wrap` takes stETH and mints wstETH; `unwrap` burns
/// wstETH and returns stETH. Both send the output to the caller.
interface IWstETHWrap {
    function wrap(uint256 stETHAmount) external returns (uint256);
    function unwrap(uint256 wstETHAmount) external returns (uint256);
}

/// ERC-4626 vault conversion. `deposit` takes assets and mints shares to
/// `receiver`; `redeem` burns shares from `owner` and returns assets.
interface IERC4626Vault {
    function deposit(uint256 assets, address receiver) external returns (uint256);
    function redeem(uint256 shares, address receiver, address owner) external returns (uint256);
}
