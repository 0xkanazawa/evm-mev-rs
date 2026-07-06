// SPDX-License-Identifier: UNLICENSED
pragma solidity ^0.8.13;

/// Minimal Uniswap V3 SwapRouter (the classic router with a deadline).
interface ISwapRouter {
    struct ExactInputSingleParams {
        address tokenIn;
        address tokenOut;
        uint24 fee;
        address recipient;
        uint256 deadline;
        uint256 amountIn;
        uint256 amountOutMinimum;
        uint160 sqrtPriceLimitX96;
    }

    function exactInputSingle(ExactInputSingleParams calldata params)
        external
        payable
        returns (uint256 amountOut);
}

/// Minimal Uniswap V3 pool surface for flash loans. `flash` lends `amount0`/
/// `amount1` and calls back `uniswapV3FlashCallback` expecting repayment of the
/// principal plus the pool's fee-tier premium.
interface IUniswapV3PoolActions {
    function flash(address recipient, uint256 amount0, uint256 amount1, bytes calldata data) external;
    function token0() external view returns (address);
    function token1() external view returns (address);
}

/// Callback invoked by `IUniswapV3PoolActions.flash`.
interface IUniswapV3FlashCallback {
    function uniswapV3FlashCallback(uint256 fee0, uint256 fee1, bytes calldata data) external;
}
