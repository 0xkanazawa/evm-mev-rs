# Rust MEV bot + Solidity executors

A multi-chain triangular DEX arbitrage bot on the modern Rust stack
(**alloy 2.1**), paired with the on-chain Solidity executor contracts it drives.

The bot is structured as a pluggable **Collector / Strategy / Executor** engine
(adapted from Paradigm's Artemis) and ships an example DEX arbitrage strategy
that:

- Discovers pools from historical factory events (`PairCreated` / `PoolCreated`).
- Builds triangular arbitrage paths from every pool it finds.
- Seeds reserves/state with batched Multicall3 requests and keeps them warm off
  new blocks and logs.
- Streams new blocks and logs asynchronously.
- Prices routes offline — Uniswap V2 constant-product, **V3 concentrated
  liquidity**, **Curve StableSwap**, and **rate-based wrapper/vault** hops
  (wstETH / ERC-4626).
- Gates every opportunity through a pre-submit simulation (`eth_call` +
  `stateOverride`, or a local **REVM** fork), applies profit-aware gas bidding,
  and submits to multiple builders via `eth_sendBundle` (or the mempool).

Two components live in this repo:

| Directory | What it is |
|-----------|------------|
| [`rust/`](rust/) | The off-chain bot: the arbitrage engine, strategies, and per-chain runner. |
| [`contracts/`](contracts/) | The on-chain Solidity executors the bot calls (V2 / V3 / V4). |

---

## Rust bot (`rust/`)

A Cargo workspace:

| Crate | Role |
|-------|------|
| `crates/amm-core` | Pure AMM math + arbitrage-path graph. V2 constant-product, V3 concentrated-liquidity tick math, Curve StableSwap `get_dy` (2-coin plain pools), rate-based wrapper conversions, adjacency-indexed triangular path generation, ternary size optimizer. No networking — trivially testable. |
| `crates/mev-engine` | The engine: `Collector` / `Strategy` / `Executor` traits + `Engine<E,A>` runtime, unified `Event` / `Action`, alloy providers/collectors, `sol!` ABIs, Multicall3 seeding, pool discovery, V3 state fetch (TickLens), the pre-submit sim gate (`eth_call` + stateOverride **or** a local **REVM** fork over `AlloyDB`), profit-aware gas bidding, and multi-builder `eth_sendBundle`. |
| `crates/strategies/triangular-arb` | The arbitrage strategy as a pluggable `Strategy`. Add a new strategy in its own crate — no engine changes. |
| `crates/bot` | Loads `config/chains.toml` and runs one `Engine` per chain. |

### Configure & run

```bash
cd rust
cp .env.example .env          # set PRIVATE_KEY, WSS_URL, HTTPS_URL
# edit config/chains.toml (per-chain factories, routers, base token, submission)
cargo run -p bot
```

Without `bot_address` / routers in the config the bot runs **detection-only**
(logs opportunities, submits nothing). See [`rust/README.md`](rust/README.md)
for the full crate and config walkthrough.

### Test

```bash
cd rust
cargo test --workspace          # offline unit tests (math parity, engine seam, config, bundler)
# live-chain integration tests (need an archive/full node):
FORK_RPC_URL=https://... cargo test -p mev-engine -- --include-ignored
```

The V3 math is verified against the on-chain Uniswap **QuoterV2**, and the
pre-submit gate against real state.

---

## Solidity executors (`contracts/`)

Foundry project (solc 0.8.13). The bot builds a hop plan off-chain and calls one
of these executors on-chain:

| Contract | Role |
|----------|------|
| `V2ArbBot.sol` | Bit-packed multi-hop executor for Uniswap V2-variant pools, with a Balancer or UniV2 flash-swap flashloan. |
| `V3ArbBot.sol` | Typed `Hop[]` multi-hop executor mixing V2 / V3 / Curve / wrapper hops, with a Balancer (0%), UniV2 (0.30%), or UniV3 `flash()` (pool fee) flashloan. Successor to `V2ArbBot`. |
| `V4ArbExecutor.sol` | Uniswap V4 singleton scaffold (owner-gated `unlock` handshake; per-hop swap/settle/take deferred). |

Test against a mainnet fork with Anvil / Foundry:

```bash
cd contracts
forge build
anvil --fork-url $HTTPS_URL          # in a separate shell
FORK_RPC_URL=https://... forge test --match-contract V3ArbBotForkTest -vv
```

---

## Environment

Copy [`rust/.env.example`](rust/.env.example) to `rust/.env` and fill in:

- **HTTPS_URL** / **WSS_URL** — your node endpoints (interpolated into
  `config/chains.toml`).
- **PRIVATE_KEY** — the bot owner / sender key. Protect it.
- **SIGNING_KEY** — optional Flashbots reputation signer for authenticated
  builders (flashbots / titan).
- **FORK_RPC_URL** — optional archive/fork RPC for the gated integration tests.

Per-chain addresses (factories, routers, base token, flashloan source, builders)
live in [`rust/config/chains.toml`](rust/config/chains.toml), not in `.env`.
