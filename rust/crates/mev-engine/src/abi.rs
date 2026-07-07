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

// V3ArbBot's typed multi-hop entry point (replaces the old bit-packed calldata).
sol! {
    #[derive(Debug)]
    struct Hop {
        uint8 variant;   // 0 = V2, 1 = V3
        address router;
        address tokenIn;
        address tokenOut;
        uint24 fee;      // V3 fee tier (ignored for V2)
    }
    function execute(uint256 amountIn, uint8 loanType, address loanPool, Hop[] hops) external;
}

sol! {
    #[sol(rpc)]
    #[derive(Debug)]
    interface IUniswapV3Factory {
        event PoolCreated(address indexed token0, address indexed token1, uint24 indexed fee, int24 tickSpacing, address pool);
    }
}

sol! {
    #[sol(rpc)]
    #[derive(Debug)]
    interface IUniswapV3Pool {
        event Swap(address indexed sender, address indexed recipient, int256 amount0, int256 amount1, uint160 sqrtPriceX96, uint128 liquidity, int24 tick);
        function slot0() external view returns (uint160 sqrtPriceX96, int24 tick, uint16 observationIndex, uint16 observationCardinality, uint16 observationCardinalityNext, uint8 feeProtocol, bool unlocked);
        function liquidity() external view returns (uint128);
        function fee() external view returns (uint24);
        function tickSpacing() external view returns (int24);
        function token0() external view returns (address);
        function token1() external view returns (address);
    }
}

sol! {
    #[sol(rpc)]
    #[derive(Debug)]
    interface IQuoterV2 {
        struct QuoteExactInputSingleParams {
            address tokenIn;
            address tokenOut;
            uint256 amountIn;
            uint24 fee;
            uint160 sqrtPriceLimitX96;
        }
        function quoteExactInputSingle(QuoteExactInputSingleParams memory params)
            external
            returns (uint256 amountOut, uint160 sqrtPriceX96After, uint32 initializedTicksCrossed, uint256 gasEstimate);
    }
}

sol! {
    #[sol(rpc)]
    #[derive(Debug)]
    interface ITickLens {
        struct PopulatedTick {
            int24 tick;
            int128 liquidityNet;
            uint128 liquidityGross;
        }
        function getPopulatedTicksInWord(address pool, int16 tickBitmapIndex)
            external
            view
            returns (PopulatedTick[] memory populatedTicks);
    }
}

sol! {
    #[sol(rpc)]
    #[derive(Debug)]
    interface ICurvePool {
        event TokenExchange(address indexed buyer, int128 sold_id, uint256 tokens_sold, int128 bought_id, uint256 tokens_bought);
        function coins(uint256 i) external view returns (address);
        function balances(uint256 i) external view returns (uint256);
        function A() external view returns (uint256);
        function fee() external view returns (uint256);
        function get_dy(int128 i, int128 j, uint256 dx) external view returns (uint256);
    }
}

sol! {
    #[sol(rpc)]
    #[derive(Debug)]
    interface IV4Quoter {
        struct PoolKey {
            address currency0;
            address currency1;
            uint24 fee;
            int24 tickSpacing;
            address hooks;
        }
        struct QuoteExactSingleParams {
            PoolKey poolKey;
            bool zeroForOne;
            uint128 exactAmount;
            bytes hookData;
        }
        function quoteExactInputSingle(QuoteExactSingleParams params)
            external
            returns (uint256 amountOut, uint256 gasEstimate);
    }
}

sol! {
    #[sol(rpc)]
    #[derive(Debug)]
    interface IWstETH {
        function stETH() external view returns (address);
        function stEthPerToken() external view returns (uint256);
        function decimals() external view returns (uint8);
    }
}

sol! {
    #[sol(rpc)]
    #[derive(Debug)]
    interface IERC4626 {
        function asset() external view returns (address);
        function decimals() external view returns (uint8);
        function convertToAssets(uint256 shares) external view returns (uint256);
    }
}
