# Rust MEV bot (alloy)

A multi-chain triangular DEX arbitrage bot on the modern Rust stack (**alloy
2.1**), structured as a pluggable Collector/Strategy/Executor engine adapted from
Paradigm's Artemis.

## Workspace

| Crate | Role |
|-------|------|
| `crates/amm-core` | Pure AMM math + arbitrage-path graph. V2 constant-product, **V3 concentrated-liquidity tick math**, **Curve StableSwap `get_dy`** (2-coin plain pools), **rate-based wrapper conversions** (wstETH / ERC-4626), adjacency-indexed triangular path generation, ternary size optimizer. No networking — trivially testable. |
| `crates/mev-engine` | The engine: `Collector`/`Strategy`/`Executor` traits + `Engine<E,A>` runtime, unified `Event`/`Action`, alloy providers/collectors, `sol!` ABIs, Multicall3 seeding, pool discovery, V3 state fetch (TickLens), the pre-submit sim gate (`eth_call` + stateOverride **or** a local **REVM** fork over `AlloyDB`), profit-aware gas bidding, and multi-builder `eth_sendBundle`. |
| `crates/strategies/triangular-arb` | The arbitrage strategy as a pluggable `Strategy`. Add a new strategy in its own crate — no engine changes. |
| `crates/bot` | Loads `config/chains.toml` and runs one `Engine` per chain. |

## Configure & run

```bash
cp .env.example .env          # set PRIVATE_KEY, WSS_URL, HTTPS_URL
# edit config/chains.toml (per-chain factories, routers, base token, submission)
cargo run -p bot
```

Without `bot_address`/routers in the config the bot runs **detection-only**
(logs opportunities, submits nothing).

## Test

```bash
cargo test --workspace          # offline unit tests (math parity, engine seam, config, bundler)
# live-chain integration tests (need an archive/full node):
FORK_RPC_URL=https://... cargo test -p mev-engine -- --include-ignored
```

The V3 math is verified against the on-chain Uniswap **QuoterV2** and the
pre-submit gate against real state.

## Contracts

`../contracts`: `V3ArbBot.sol` (typed multi-hop executor mixing V2 / V3 / Curve
hops, with a Balancer, UniV2, or UniV3-`flash()` flashloan) and
`V4ArbExecutor.sol` (V4 singleton scaffold).

```bash
cd ../contracts && forge build
FORK_RPC_URL=https://... forge test --match-contract V3ArbBotForkTest -vv
```
