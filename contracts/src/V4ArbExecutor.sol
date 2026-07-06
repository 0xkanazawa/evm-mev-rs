// SPDX-License-Identifier: MIT
pragma solidity ^0.8.13;

import "openzeppelin-contracts/token/ERC20/IERC20.sol";
import "openzeppelin-contracts/token/ERC20/utils/SafeERC20.sol";

import "./interface/IUniswapV4.sol";

/// SCAFFOLD (Phase 5): Uniswap V4 singleton arbitrage executor.
///
/// V4 replaces per-pool contracts with a single `PoolManager` and flash
/// accounting: a swap is performed inside an `unlock` callback, after which the
/// executor must `settle` what it owes and `take` what it is owed so the net
/// balance delta is zero. This contract wires the owner-gated entry point and
/// the `unlockCallback` handshake; the actual per-hop `swap` + settle/take math
/// (and hook handling) is deferred — see the TODO in `unlockCallback`.
///
/// Deliberately minimal so it compiles under solc 0.8.13 without importing the
/// full v4-core (which requires transient storage / solc >= 0.8.24).
contract V4ArbExecutor is IUnlockCallback {
    using SafeERC20 for IERC20;

    address public immutable owner;
    IPoolManager public immutable manager;

    constructor(address _owner, address _manager) {
        owner = _owner;
        manager = IPoolManager(_manager);
    }

    function recoverToken(address token) external {
        require(msg.sender == owner, "not owner");
        IERC20(token).safeTransfer(msg.sender, IERC20(token).balanceOf(address(this)) - 1);
    }

    /// Owner-only entry: begin a V4 arb by unlocking the manager. `data` carries
    /// the ABI-encoded hop plan the callback will execute.
    function execute(bytes calldata data) external returns (bytes memory) {
        require(msg.sender == owner, "not owner");
        return manager.unlock(data);
    }

    /// Invoked by the PoolManager during `unlock`.
    function unlockCallback(bytes calldata data) external override returns (bytes memory) {
        require(msg.sender == address(manager), "not manager");
        // TODO(Phase 5+): decode the PoolKey path + amounts from `data`, then for
        // each hop call `manager.swap(key, params, hookData)`, accumulate the
        // BalanceDelta, and finally `settle()` currencies owed to the manager and
        // `take()` currencies owed to us so the net delta is zero. Hook-bearing
        // pools must be gated by a hook policy before trading.
        data; // silence unused-parameter warning
        revert("V4 swap not implemented (scaffold)");
    }
}
