// SPDX-License-Identifier: MIT
pragma solidity ^0.8.13;

import "forge-std/Test.sol";
import "openzeppelin-contracts/token/ERC20/IERC20.sol";
import "../src/V3ArbBot.sol";

/// Fork test: exercises the V3 hop path end-to-end against mainnet state.
/// Runs only when FORK_RPC_URL is set:
///   FORK_RPC_URL=... forge test --match-contract V3ArbBotForkTest
contract V3ArbBotForkTest is Test {
    address constant USDC = 0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48;
    address constant WETH = 0xC02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2;
    address constant V3_ROUTER = 0xE592427A0AEce92De3Edee1F18E0157C05861564; // SwapRouter
    address constant V2_ROUTER = 0x7a250d5630B4cF539739dF2C5dAcb4c659F2488D; // Uniswap V2

    V3ArbBot bot;
    address owner = address(0xB0B);

    function setUp() public {
        try vm.envString("FORK_RPC_URL") returns (string memory url) {
            vm.createSelectFork(url);
        } catch {
            return; // no fork; tests below early-return
        }
        vm.prank(owner);
        bot = new V3ArbBot(owner, WETH);
    }

    function _hasFork() internal view returns (bool) {
        return address(bot) != address(0);
    }

    /// A single V3 hop (USDC -> WETH) via the bot's owner-only `execute`
    /// (no flashloan) leaves the bot holding WETH.
    function testV3SingleHopSwap() public {
        if (!_hasFork()) return;

        uint256 amountIn = 1_000e6; // 1000 USDC
        deal(USDC, address(bot), amountIn);

        V3ArbBot.Hop[] memory hops = new V3ArbBot.Hop[](1);
        hops[0] = V3ArbBot.Hop({
            variant: 1, // V3
            router: V3_ROUTER,
            tokenIn: USDC,
            tokenOut: WETH,
            fee: 500
        });

        vm.prank(owner);
        bot.execute(amountIn, 0 /* LOAN_NONE */, address(0), hops);

        uint256 wethOut = IERC20(WETH).balanceOf(address(bot));
        assertGt(wethOut, 0, "bot should hold WETH after the V3 swap");
        emit log_named_uint("WETH received", wethOut);
        // USDC should be spent.
        assertLt(IERC20(USDC).balanceOf(address(bot)), amountIn);
    }

    /// The Uniswap-V3 `flash()` loan path: borrow USDC from a V3 pool, run a
    /// (lossy) round-trip, and repay principal + the pool's fee-tier premium.
    /// A pre-funded buffer covers the round-trip loss; the point is that the
    /// flash callback fires and the pool is made whole (else the tx reverts).
    function testV3FlashLoanRepays() public {
        if (!_hasFork()) return;

        // Flash lender is the USDC/WETH 0.30% pool (USDC = token0). It must NOT
        // be a pool the path swaps through, else V3's reentrancy lock (LOK)
        // trips — the hops below route through the 0.05% pool instead.
        address flashPool = 0x8ad599c3A0ff1De082011EFDDc58f1908eb6e6D8;
        uint256 amountIn = 1_000e6;
        uint256 buffer = 50e6; // covers round-trip fee loss + flash premium
        deal(USDC, address(bot), buffer);

        uint256 poolUsdcBefore = IERC20(USDC).balanceOf(flashPool);

        // USDC -> WETH -> USDC, both hops on the 0.05% pool: returns to the
        // borrowed token without touching the flash lender.
        V3ArbBot.Hop[] memory hops = new V3ArbBot.Hop[](2);
        hops[0] = V3ArbBot.Hop(1, V3_ROUTER, USDC, WETH, 500);
        hops[1] = V3ArbBot.Hop(1, V3_ROUTER, WETH, USDC, 500);

        vm.prank(owner);
        bot.execute(amountIn, 3 /* LOAN_UNIV3 */, flashPool, hops);

        // Pool repaid at least principal + premium (fee0 = 1000e6 * 0.30%).
        uint256 premium = (amountIn * 3000) / 1_000_000;
        assertGe(
            IERC20(USDC).balanceOf(flashPool),
            poolUsdcBefore + premium,
            "flash pool must be repaid principal + premium"
        );
        // Buffer was drawn down by the round-trip loss + premium.
        assertLt(IERC20(USDC).balanceOf(address(bot)), buffer);
    }

    /// A single Curve hop (FRAX -> USDC) via the FRAX/USDC plain pool leaves the
    /// bot holding USDC. `fee` packs coin indices (i=0, j=1) as (0<<8)|1 = 1.
    function testCurveSingleHopSwap() public {
        if (!_hasFork()) return;

        address FRAX = 0x853d955aCEf822Db058eb8505911ED77F175b99e;
        address curvePool = 0xDcEF968d416a41Cdac0ED8702fAC8128A64241A2; // FRAX/USDC
        uint256 amountIn = 10_000e18; // 10k FRAX
        deal(FRAX, address(bot), amountIn);

        V3ArbBot.Hop[] memory hops = new V3ArbBot.Hop[](1);
        hops[0] = V3ArbBot.Hop({
            variant: 2, // Curve
            router: curvePool,
            tokenIn: FRAX,
            tokenOut: USDC,
            fee: 1 // (i=0 << 8) | (j=1)
        });

        vm.prank(owner);
        bot.execute(amountIn, 0 /* LOAN_NONE */, address(0), hops);

        uint256 usdcOut = IERC20(USDC).balanceOf(address(bot));
        assertGt(usdcOut, 0, "bot should hold USDC after the Curve swap");
        emit log_named_uint("USDC received", usdcOut);
        assertEq(IERC20(FRAX).balanceOf(address(bot)), 0, "FRAX spent");
    }

    /// Wrapper hop, wstETH kind: unwrap wstETH -> stETH. fee packs
    /// (kind=WSTETH(0) << 1) | dir=1 (share in) = 1. Output must exceed input
    /// (wstETH accrues above 1 stETH).
    function testWrapperUnwrapWstETH() public {
        if (!_hasFork()) return;
        address wstETH = 0x7f39C581F595B53c5cb19bD0b3f8dA6c935E2Ca0;
        address stETH = 0xae7ab96520DE3A18E5e111B5EaAb095312D7fE84;
        uint256 amountIn = 1e18;
        deal(wstETH, address(bot), amountIn);

        V3ArbBot.Hop[] memory hops = new V3ArbBot.Hop[](1);
        hops[0] = V3ArbBot.Hop(3, wstETH, wstETH, stETH, 1); // (0<<1)|1

        vm.prank(owner);
        bot.execute(amountIn, 0, address(0), hops);

        uint256 out = IERC20(stETH).balanceOf(address(bot));
        assertGt(out, amountIn, "1 wstETH should unwrap to > 1 stETH");
        emit log_named_uint("stETH received", out);
    }

    /// Wrapper hop, ERC-4626 kind: redeem sDAI -> DAI. fee packs
    /// (kind=ERC4626(1) << 1) | dir=1 (share in) = 3. sDAI is worth > 1 DAI.
    function testWrapperRedeemSDai() public {
        if (!_hasFork()) return;
        address sDAI = 0x83F20F44975D03b1b09e64809B757c47f942BEeA;
        address DAI = 0x6B175474E89094C44Da98b954EedeAC495271d0F;
        uint256 amountIn = 1000e18;
        deal(sDAI, address(bot), amountIn);

        V3ArbBot.Hop[] memory hops = new V3ArbBot.Hop[](1);
        hops[0] = V3ArbBot.Hop(3, sDAI, sDAI, DAI, 3); // (1<<1)|1

        vm.prank(owner);
        bot.execute(amountIn, 0, address(0), hops);

        uint256 out = IERC20(DAI).balanceOf(address(bot));
        assertGt(out, amountIn, "1000 sDAI should redeem to > 1000 DAI");
        emit log_named_uint("DAI received", out);
    }

    /// Non-owner cannot call execute.
    function testOnlyOwnerExecutes() public {
        if (!_hasFork()) return;
        V3ArbBot.Hop[] memory hops = new V3ArbBot.Hop[](1);
        hops[0] = V3ArbBot.Hop(1, V3_ROUTER, USDC, WETH, 500);
        vm.expectRevert(bytes("not owner"));
        bot.execute(1e6, 0, address(0), hops);
    }
}
