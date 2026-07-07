//! Multi-chain configuration (`chains.toml`). Replaces the single-chain `.env`
//! `constants::Env` and every address inlined in the old `strategy.rs`.
//!
//! Secrets (private key) stay in env; RPC URLs and any other field may reference
//! env vars with `${VAR}` syntax, interpolated at load time.

use alloy_primitives::Address;
use amm_core::pool::DexVariant;
use anyhow::{Context, Result};
use serde::Deserialize;
use std::path::Path;

use crate::multi::MULTICALL3;

/// Top-level config: a list of chains to run concurrently.
#[derive(Debug, Clone, Deserialize)]
pub struct GlobalConfig {
    #[serde(rename = "chain")]
    pub chains: Vec<ChainConfig>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ChainConfig {
    pub name: String,
    pub chain_id: u64,
    pub ws_url: String,
    pub http_url: String,
    pub base_token: Address,
    pub base_decimals: u8,
    #[serde(default = "default_multicall")]
    pub multicall: Address,
    /// Max trade size to search, in whole base tokens. (`u64`: toml has no u128.)
    pub max_amount_in_whole: u64,
    /// Minimum profit to act on, in base-token smallest units.
    pub min_profit_units: u64,
    #[serde(default = "default_gas_estimate")]
    pub gas_estimate: u64,
    pub cache_path: String,
    #[serde(default)]
    pub blacklist: Vec<Address>,
    #[serde(rename = "factory")]
    pub factories: Vec<FactoryConfig>,
    #[serde(rename = "router", default)]
    pub routers: Vec<RouterConfig>,
    #[serde(default)]
    pub submission: SubmissionConfig,

    // --- Execution (Phase 3). When bot_address is unset the strategy runs in
    //     detection-only mode (logs opportunities, submits nothing). ---
    #[serde(default)]
    pub bot_address: Option<Address>,
    /// WETH (or chain wrapped-native) address, for converting profit to wei.
    #[serde(default)]
    pub weth: Option<Address>,
    /// Percent of profit headroom bid as priority fee (0..=100).
    #[serde(default = "default_bid_pct")]
    pub bid_percentage: u64,
    /// Priority fee (gwei) used when profit can't be priced in wei.
    #[serde(default = "default_tip_gwei")]
    pub default_tip_gwei: u64,
    /// "mempool" | "bundle".
    #[serde(default = "default_submit_mode")]
    pub submit_mode: String,
    /// "none" | "balancer" | "univ2".
    #[serde(default = "default_flashloan_source")]
    pub flashloan_source: String,
    /// Balancer vault / UniV2 pair to borrow from.
    #[serde(default)]
    pub flashloan_pool: Option<Address>,
    /// Run a pre-submit simulation and drop reverting arbs.
    #[serde(default = "default_true")]
    pub validate_submit: bool,
    /// Simulation backend: "eth_call" (node round-trip) or "revm" (local fork
    /// via AlloyDB — exact gas + realized profit, foundation for bundle sim).
    #[serde(default = "default_sim_backend")]
    pub sim_backend: String,

    // --- V3 discovery / seeding (Phase 4). ---
    /// Chain's Uniswap V3 TickLens deployment. Defaults to the mainnet address.
    #[serde(default)]
    pub tick_lens: Option<Address>,
    /// TickLens bitmap-word radius fetched around each V3 pool's price when
    /// seeding its ticks (larger = deeper book cached, more RPC per pool).
    #[serde(default = "default_v3_word_radius")]
    pub v3_word_radius: u16,

    // --- Curve venue. ---
    /// Explicit Curve StableSwap 2-coin plain-pool addresses to include (Curve
    /// has no uniform factory event, so pools are listed rather than scanned).
    #[serde(default)]
    pub curve_pools: Vec<Address>,

    // --- Wrapper / vault conversions (wstETH, ERC-4626, …). ---
    #[serde(rename = "wrapper", default)]
    pub wrappers: Vec<WrapperConfig>,

    // --- Periodic maintenance. ---
    /// Blocks between periodic re-seeds of wrapper rates and rebasing-pool
    /// reserves (0 = never; startup seed only).
    #[serde(default = "default_refresh_blocks")]
    pub refresh_blocks: u64,
    /// Tokens that rebase (raw stETH, aTokens, …). A pool holding one is
    /// re-synced from chain every `refresh_blocks`, since rebases change its
    /// balance without emitting a `Sync`/`Swap`/`TokenExchange` log.
    #[serde(default)]
    pub rebasing_tokens: Vec<Address>,
}

/// A rate-based wrapper conversion to include as a synthetic hop.
#[derive(Debug, Clone, Deserialize)]
pub struct WrapperConfig {
    /// The wrapper/vault token (wstETH address, ERC-4626 vault address).
    pub address: Address,
    /// "wsteth" | "erc4626".
    pub kind: String,
}

impl WrapperConfig {
    /// Parse the string `kind` into a [`WrapperKind`], or `None` if unknown.
    pub fn wrapper_kind(&self) -> Option<amm_core::pool::WrapperKind> {
        match self.kind.as_str() {
            "wsteth" => Some(amm_core::pool::WrapperKind::WstEth),
            "erc4626" => Some(amm_core::pool::WrapperKind::Erc4626),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct FactoryConfig {
    pub address: Address,
    pub variant: DexVariant,
    pub start_block: u64,
    /// Native fee encoding (300 = 0.30%). Defaults to 300.
    #[serde(default = "default_fee")]
    pub fee: u32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RouterConfig {
    pub address: Address,
    pub variant: DexVariant,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SubmissionConfig {
    #[serde(default)]
    pub builders: Vec<String>,
}

fn default_multicall() -> Address {
    MULTICALL3
}
fn default_fee() -> u32 {
    300
}
fn default_gas_estimate() -> u64 {
    550_000
}
fn default_bid_pct() -> u64 {
    90
}
fn default_tip_gwei() -> u64 {
    1
}
fn default_submit_mode() -> String {
    "mempool".to_string()
}
fn default_flashloan_source() -> String {
    "none".to_string()
}
fn default_true() -> bool {
    true
}
fn default_v3_word_radius() -> u16 {
    5
}
fn default_refresh_blocks() -> u64 {
    300
}
fn default_sim_backend() -> String {
    "eth_call".to_string()
}

impl ChainConfig {
    /// V2 factories only.
    pub fn v2_factories(&self) -> Vec<&FactoryConfig> {
        self.factories
            .iter()
            .filter(|f| matches!(f.variant, DexVariant::UniswapV2))
            .collect()
    }

    /// All V2 + V3 factories as discovery descriptors (V4 is a scaffold and is
    /// omitted). Used by the strategy's `sync_state` pool discovery.
    pub fn discovery_factories(&self) -> Vec<crate::discovery::Factory> {
        self.factories
            .iter()
            .filter(|f| !matches!(f.variant, DexVariant::UniswapV4))
            .map(|f| crate::discovery::Factory {
                address: f.address,
                variant: f.variant,
                start_block: f.start_block,
                fee: f.fee,
            })
            .collect()
    }

    /// Chain's V3 TickLens deployment, defaulting to the mainnet address.
    pub fn tick_lens_or_default(&self) -> Address {
        self.tick_lens.unwrap_or(crate::v3_fetch::TICK_LENS)
    }

    /// Configured wrappers as `(address, kind)`, skipping unknown `kind`s (with
    /// a warning).
    pub fn wrapper_specs(&self) -> Vec<(Address, amm_core::pool::WrapperKind)> {
        self.wrappers
            .iter()
            .filter_map(|w| match w.wrapper_kind() {
                Some(k) => Some((w.address, k)),
                None => {
                    log::warn!("unknown wrapper kind '{}' for {}; skipping", w.kind, w.address);
                    None
                }
            })
            .collect()
    }

    /// First configured V2 router (used for every V2 hop of an arb path).
    pub fn v2_router(&self) -> Option<Address> {
        self.router_for(DexVariant::UniswapV2)
    }

    /// First configured V3 router (SwapRouter), used for V3 hops.
    pub fn v3_router(&self) -> Option<Address> {
        self.router_for(DexVariant::UniswapV3)
    }

    fn router_for(&self, variant: DexVariant) -> Option<Address> {
        self.routers
            .iter()
            .find(|r| r.variant == variant)
            .map(|r| r.address)
    }
}

impl GlobalConfig {
    /// Load and parse `chains.toml`, interpolating `${VAR}` from the environment.
    /// Interpolation runs over parsed string *values* only, so `${...}` in
    /// comments is ignored.
    pub fn load(path: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("reading config {}", path.display()))?;
        let mut value: toml::Value = toml::from_str(&raw)
            .with_context(|| format!("parsing config {}", path.display()))?;
        interpolate_value(&mut value)?;
        let cfg: GlobalConfig = value
            .try_into()
            .with_context(|| format!("deserializing config {}", path.display()))?;
        Ok(cfg)
    }
}

/// Recursively interpolate `${VAR}` in every string value of a parsed TOML tree.
fn interpolate_value(v: &mut toml::Value) -> Result<()> {
    match v {
        toml::Value::String(s) => *s = interpolate_env(s)?,
        toml::Value::Array(a) => {
            for x in a {
                interpolate_value(x)?;
            }
        }
        toml::Value::Table(t) => {
            for (_, x) in t.iter_mut() {
                interpolate_value(x)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Replace every `${VAR}` in `s` with `std::env::var("VAR")`. Errors if a
/// referenced variable is unset.
pub fn interpolate_env(s: &str) -> Result<String> {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
            let end = s[i + 2..]
                .find('}')
                .map(|e| i + 2 + e)
                .context("unterminated ${...} in config")?;
            let var = &s[i + 2..end];
            let val = std::env::var(var)
                .with_context(|| format!("config references unset env var {var}"))?;
            out.push_str(&val);
            i = end + 1;
        } else {
            out.push(bytes[i] as char);
            i += 1;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interpolates_env_vars() {
        std::env::set_var("TEST_CFG_URL", "wss://example/ws");
        let out = interpolate_env(r#"ws_url = "${TEST_CFG_URL}""#).unwrap();
        assert_eq!(out, r#"ws_url = "wss://example/ws""#);
    }

    #[test]
    fn parses_two_chain_config() {
        std::env::set_var("A_WS", "wss://a/ws");
        std::env::set_var("A_HTTP", "https://a/http");
        std::env::set_var("B_WS", "wss://b/ws");
        std::env::set_var("B_HTTP", "https://b/http");
        let toml_src = r#"
[[chain]]
name = "ethereum"
chain_id = 1
ws_url = "${A_WS}"
http_url = "${A_HTTP}"
base_token = "0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48"
base_decimals = 6
max_amount_in_whole = 100000
min_profit_units = 1000000
cache_path = "config/.cached-pools-ethereum.csv"
blacklist = ["0x9469603F3Efbcf17e4A5868d81C701BDbD222555"]

  [[chain.factory]]
  address = "0xC0AEe478e3658e2610c5F7A4A2E1777cE9e4f2Ac"
  variant = "UniswapV2"
  start_block = 10794229
  fee = 300

  [chain.submission]
  builders = ["https://relay.flashbots.net"]

[[chain]]
name = "base"
chain_id = 8453
ws_url = "${B_WS}"
http_url = "${B_HTTP}"
base_token = "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913"
base_decimals = 6
max_amount_in_whole = 50000
min_profit_units = 500000
cache_path = "config/.cached-pools-base.csv"

  [[chain.factory]]
  address = "0x8909Dc15e40173Ff4699343b6eB8132c65e18eC6"
  variant = "UniswapV2"
  start_block = 6601915
"#;
        let interp = interpolate_env(toml_src).unwrap();
        let cfg: GlobalConfig = toml::from_str(&interp).unwrap();
        assert_eq!(cfg.chains.len(), 2);
        let eth = &cfg.chains[0];
        assert_eq!(eth.name, "ethereum");
        assert_eq!(eth.chain_id, 1);
        assert_eq!(eth.ws_url, "wss://a/ws");
        assert_eq!(eth.base_decimals, 6);
        assert_eq!(eth.v2_factories().len(), 1);
        assert_eq!(eth.v2_factories()[0].fee, 300);
        assert_eq!(eth.multicall, default_multicall()); // default applied
        assert_eq!(eth.submission.builders.len(), 1);
        assert_eq!(eth.blacklist.len(), 1);
        // second chain uses default gas estimate
        assert_eq!(cfg.chains[1].gas_estimate, 550_000);
    }
}
