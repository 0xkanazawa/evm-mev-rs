// SPDX-License-Identifier: MIT
pragma solidity ^0.8.13;

import "openzeppelin-contracts/token/ERC20/IERC20.sol";
import "openzeppelin-contracts/token/ERC20/utils/SafeERC20.sol";

import "./interface/IWETH.sol";
import "./interface/IUniswapV2.sol";
import "./interface/IUniswapV3.sol";
import "./interface/IBalancer.sol";
import "./interface/ICurve.sol";
import "./interface/IWrapper.sol";

/// Multi-hop arbitrage executor supporting mixed Uniswap V2 + V3 hops, with an
/// optional flashloan from Balancer (fee-free), a Uniswap-V2 pair flash-swap
/// (0.30%), or a Uniswap-V3 pool `flash()` (the pool's fee tier). Successor to
/// V2ArbBot.sol: a typed `Hop[]` ABI replaces the bit-packed calldata so V3's
/// per-hop fee tier fits cleanly.
contract V3ArbBot is IFlashLoanRecipient, IUniswapV2Callee, IUniswapV3FlashCallback {
    using SafeERC20 for IERC20;

    uint8 constant V2 = 0;
    uint8 constant V3 = 1;
    uint8 constant CURVE = 2;
    uint8 constant WRAP = 3;

    // Wrapper kinds packed into Hop.fee as (kind << 1) | dir.
    uint8 constant WRAP_WSTETH = 0;
    uint8 constant WRAP_ERC4626 = 1;

    uint8 constant LOAN_NONE = 0;
    uint8 constant LOAN_BALANCER = 1;
    uint8 constant LOAN_UNIV2 = 2;
    uint8 constant LOAN_UNIV3 = 3;

    address public immutable owner;
    IWETH public immutable mainCurrency;

    struct Hop {
        uint8 variant; // 0 = V2, 1 = V3, 2 = Curve, 3 = Wrapper
        address router; // V2 router / V3 SwapRouter / Curve pool / wrapper addr
        address tokenIn;
        address tokenOut;
        uint24 fee; // V3 fee tier; Curve: (i<<8)|j; Wrapper: (kind<<1)|dir
    }

    receive() external payable {
        mainCurrency.deposit{value: msg.value}();
    }

    constructor(address _owner, address _mainCurrency) {
        owner = _owner;
        mainCurrency = IWETH(_mainCurrency);
    }

    function recoverToken(address token) external {
        require(msg.sender == owner, "not owner");
        IERC20(token).safeTransfer(msg.sender, IERC20(token).balanceOf(address(this)) - 1);
    }

    function approveRouter(address router, address[] memory tokens, bool force) public {
        uint256 maxInt = type(uint256).max;
        for (uint256 i; i < tokens.length; ) {
            IERC20 token = IERC20(tokens[i]);
            if (token.allowance(address(this), router) < (maxInt / 2) || force) {
                token.safeApprove(router, maxInt);
            }
            unchecked {
                i++;
            }
        }
    }

    /// Owner-only entry point. `loanType` selects the funding source; `hops`
    /// is the ordered swap path. Reverts if the arb can't repay the loan.
    function execute(
        uint256 amountIn,
        uint8 loanType,
        address loanPool,
        Hop[] calldata hops
    ) external {
        require(msg.sender == owner, "not owner");
        require(hops.length > 0, "no hops");

        if (loanType == LOAN_NONE) {
            _run(amountIn, hops);
            return;
        }

        bytes memory data = abi.encode(amountIn, loanPool, hops);
        address tokenBorrow = hops[0].tokenIn;

        if (loanType == LOAN_BALANCER) {
            IERC20[] memory tokens = new IERC20[](1);
            tokens[0] = IERC20(tokenBorrow);
            uint256[] memory amounts = new uint256[](1);
            amounts[0] = amountIn;
            IBalancerVault(loanPool).flashLoan(IFlashLoanRecipient(address(this)), tokens, amounts, data);
        } else if (loanType == LOAN_UNIV2) {
            IUniswapV2Pair pool = IUniswapV2Pair(loanPool);
            if (tokenBorrow == pool.token0()) {
                pool.swap(amountIn, 0, address(this), data);
            } else {
                pool.swap(0, amountIn, address(this), data);
            }
        } else if (loanType == LOAN_UNIV3) {
            IUniswapV3PoolActions pool = IUniswapV3PoolActions(loanPool);
            if (tokenBorrow == pool.token0()) {
                pool.flash(address(this), amountIn, 0, data);
            } else {
                pool.flash(address(this), 0, amountIn, data);
            }
        }
    }

    function receiveFlashLoan(
        IERC20[] memory tokens,
        uint256[] memory amounts,
        uint256[] memory,
        bytes memory data
    ) external override {
        (uint256 amountIn, address vault, Hop[] memory hops) = abi.decode(data, (uint256, address, Hop[]));
        require(msg.sender == vault, "not vault");
        _run(amountIn, hops);
        // Repay principal (Balancer flashloans are fee-free).
        tokens[0].transfer(vault, amounts[0]);
    }

    function uniswapV2Call(
        address sender,
        uint256 amount0,
        uint256 amount1,
        bytes memory data
    ) external override {
        (uint256 amountInDecoded, address loanPool, Hop[] memory hops) = abi.decode(data, (uint256, address, Hop[]));
        require(msg.sender == loanPool, "not loanPool");
        require(sender == address(this), "not sender");
        _run(amountInDecoded, hops);

        uint256 amountIn = amount0 == 0 ? amount1 : amount0;
        uint256 fee = (amountIn * 3) / 997 + 1;
        IERC20(hops[0].tokenIn).transfer(loanPool, amountIn + fee);
    }

    /// Uniswap V3 flash callback. Borrows `amountIn` of `hops[0].tokenIn` from
    /// the V3 pool, runs the path, and repays principal plus the pool's fee-tier
    /// premium (`fee0`/`fee1`, whichever token was borrowed).
    function uniswapV3FlashCallback(uint256 fee0, uint256 fee1, bytes calldata data) external override {
        (uint256 amountIn, address loanPool, Hop[] memory hops) = abi.decode(data, (uint256, address, Hop[]));
        require(msg.sender == loanPool, "not loanPool");
        _run(amountIn, hops);

        address tokenBorrow = hops[0].tokenIn;
        uint256 premium = tokenBorrow == IUniswapV3PoolActions(loanPool).token0() ? fee0 : fee1;
        IERC20(tokenBorrow).safeTransfer(loanPool, amountIn + premium);
    }

    function _run(uint256 amountIn, Hop[] memory hops) internal returns (uint256 amountOut) {
        amountOut = amountIn;
        for (uint256 i; i < hops.length; ) {
            if (hops[i].variant == V3) {
                amountOut = _swapV3(hops[i], amountOut);
            } else if (hops[i].variant == CURVE) {
                amountOut = _swapCurve(hops[i], amountOut);
            } else if (hops[i].variant == WRAP) {
                amountOut = _swapWrapper(hops[i], amountOut);
            } else {
                amountOut = _swapV2(hops[i], amountOut);
            }
            unchecked {
                i++;
            }
        }
    }

    function _swapV2(Hop memory hop, uint256 amountIn) internal returns (uint256) {
        address[] memory approvals = new address[](1);
        approvals[0] = hop.tokenIn;
        approveRouter(hop.router, approvals, false);

        address[] memory path = new address[](2);
        path[0] = hop.tokenIn;
        path[1] = hop.tokenOut;
        uint256[] memory amounts = IUniswapV2Router(hop.router).swapExactTokensForTokens(
            amountIn,
            0,
            path,
            address(this),
            block.timestamp + 60
        );
        return amounts[1];
    }

    function _swapV3(Hop memory hop, uint256 amountIn) internal returns (uint256) {
        address[] memory approvals = new address[](1);
        approvals[0] = hop.tokenIn;
        approveRouter(hop.router, approvals, false);

        return ISwapRouter(hop.router).exactInputSingle(
            ISwapRouter.ExactInputSingleParams({
                tokenIn: hop.tokenIn,
                tokenOut: hop.tokenOut,
                fee: hop.fee,
                recipient: address(this),
                deadline: block.timestamp + 60,
                amountIn: amountIn,
                amountOutMinimum: 0,
                sqrtPriceLimitX96: 0
            })
        );
    }

    /// Curve StableSwap hop. `hop.router` is the pool; `hop.fee` packs the coin
    /// indices as `(i << 8) | j`. Output is measured by `tokenOut` balance delta
    /// (older pools' `exchange` doesn't return a value).
    function _swapCurve(Hop memory hop, uint256 amountIn) internal returns (uint256) {
        address[] memory approvals = new address[](1);
        approvals[0] = hop.tokenIn;
        approveRouter(hop.router, approvals, false);

        int128 i = int128(uint128(hop.fee >> 8));
        int128 j = int128(uint128(hop.fee & 0xff));

        uint256 before = IERC20(hop.tokenOut).balanceOf(address(this));
        ICurvePool(hop.router).exchange(i, j, amountIn, 0);
        return IERC20(hop.tokenOut).balanceOf(address(this)) - before;
    }

    /// Wrapper/vault hop. `hop.router` is the wrapper/vault; `hop.fee` packs
    /// `(kind << 1) | dir`, where dir=1 means `tokenIn` is the share (unwrap /
    /// redeem) and dir=0 means it is the asset (wrap / deposit). Output is
    /// measured by `tokenOut` balance delta.
    function _swapWrapper(Hop memory hop, uint256 amountIn) internal returns (uint256) {
        address[] memory approvals = new address[](1);
        approvals[0] = hop.tokenIn;
        approveRouter(hop.router, approvals, false);

        uint8 kind = uint8(hop.fee >> 1);
        uint8 dir = uint8(hop.fee & 1);

        uint256 before = IERC20(hop.tokenOut).balanceOf(address(this));
        if (kind == WRAP_WSTETH) {
            if (dir == 1) {
                IWstETHWrap(hop.router).unwrap(amountIn);
            } else {
                IWstETHWrap(hop.router).wrap(amountIn);
            }
        } else {
            if (dir == 1) {
                IERC4626Vault(hop.router).redeem(amountIn, address(this), address(this));
            } else {
                IERC4626Vault(hop.router).deposit(amountIn, address(this));
            }
        }
        return IERC20(hop.tokenOut).balanceOf(address(this)) - before;
    }
}
