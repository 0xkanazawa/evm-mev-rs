//! Compile-time contract bindings via alloy's `sol!` macro. Replaces the old
//! runtime JSON-ABI loading (`abi/mod.rs`'s `fs::read_to_string`) and the
//! `abigen!` in `bundler.rs` — types and calldata are generated at build time.

use alloy::sol;

sol! {
    #[sol(rpc)]
    #[derive(Debug)]
    interface IUniswapV2Pair {
        // Events keep uint112 so their topic0 selector matches real logs.
        event Sync(uint112 reserve0, uint112 reserve1);
        event Swap(address indexed sender, uint amount0In, uint amount1In, uint amount0Out, uint amount1Out, address indexed to);
        // getReserves()'s selector is arg-only, so returning uint256 here is
        // wire-compatible (uint112 pads to a 32-byte slot) and decodes to U256.
        function getReserves() external view returns (uint256 reserve0, uint256 reserve1, uint256 blockTimestampLast);
        function token0() external view returns (address);
        function token1() external view returns (address);
    }
}

sol! {
    #[sol(rpc)]
    #[derive(Debug)]
    interface IUniswapV2Factory {
        event PairCreated(address indexed token0, address indexed token1, address pair, uint256 index);
        function allPairsLength() external view returns (uint256);
        function allPairs(uint256 index) external view returns (address pair);
    }
}

sol! {
    #[sol(rpc)]
    #[derive(Debug)]
    interface IERC20 {
        function decimals() external view returns (uint8);
        function balanceOf(address account) external view returns (uint256);
        function symbol() external view returns (string);
    }
}

sol! {
    #[sol(rpc)]
    #[derive(Debug)]
    interface IMulticall3 {
        struct Call3 {
            address target;
            bool allowFailure;
            bytes callData;
        }
        struct Result {
            bool success;
            bytes returnData;
        }
        function aggregate3(Call3[] calldata calls) external payable returns (Result[] memory returnData);
    }
}

sol! {
    #[sol(rpc)]
    #[derive(Debug)]
    interface IArbBot {
        function recoverToken(address token) external;
        function approveRouter(address router, address[] memory tokens, bool force) external;
    }
}
