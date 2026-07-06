//! Direct `eth_sendBundle` submission to block builders, implementing the
//! Flashbots signature-auth protocol over reqwest. Replaces ethers-flashbots;
//! alloy-mev 1.0 pins alloy 1.0.x and is incompatible with our alloy 2.1, so we
//! speak the builder JSON-RPC directly. Supports multi-builder fan-out, a
//! replacement UUID (cancel/replace), and reverting-tx hashes.

use alloy::signers::local::PrivateKeySigner;
use alloy::signers::Signer;
use alloy_primitives::{hex, keccak256};
use anyhow::Result;
use log::warn;
use serde_json::{json, Value};
use std::fmt;

/// A block-builder submission endpoint. Named builders have known URLs;
/// `Custom` holds an arbitrary `eth_sendBundle` URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Builder {
    Flashbots,
    Beaverbuild,
    Titan,
    Rsync,
    BuilderNet,
    Custom(String),
}

impl Builder {
    /// The `eth_sendBundle` endpoint URL.
    pub fn url(&self) -> &str {
        match self {
            Builder::Flashbots => "https://relay.flashbots.net",
            Builder::Beaverbuild => "https://rpc.beaverbuild.org",
            Builder::Titan => "https://rpc.titanbuilder.xyz",
            Builder::Rsync => "https://rsync-builder.xyz",
            Builder::BuilderNet => "https://rpc.buildernet.org",
            Builder::Custom(url) => url,
        }
    }

    /// Whether this builder requires the Flashbots signature header.
    pub fn requires_auth(&self) -> bool {
        matches!(self, Builder::Flashbots | Builder::Titan)
    }

    /// Parse a config entry (known name or raw `http(s)` URL).
    pub fn parse(s: &str) -> Option<Builder> {
        Some(match s {
            "flashbots" => Builder::Flashbots,
            "beaverbuild" => Builder::Beaverbuild,
            "titan" => Builder::Titan,
            "rsync" => Builder::Rsync,
            "buildernet" => Builder::BuilderNet,
            u if u.starts_with("http") => Builder::Custom(u.to_string()),
            _ => return None,
        })
    }
}

impl fmt::Display for Builder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Builder::Flashbots => write!(f, "flashbots"),
            Builder::Beaverbuild => write!(f, "beaverbuild"),
            Builder::Titan => write!(f, "titan"),
            Builder::Rsync => write!(f, "rsync"),
            Builder::BuilderNet => write!(f, "buildernet"),
            Builder::Custom(url) => write!(f, "{url}"),
        }
    }
}

/// Parse a list of config builder entries, warning on (and skipping) unknowns.
pub fn parse_builders(entries: &[String]) -> Vec<Builder> {
    entries
        .iter()
        .filter_map(|e| match Builder::parse(e) {
            Some(b) => Some(b),
            None => {
                warn!("unknown builder '{e}', skipping");
                None
            }
        })
        .collect()
}

/// The `X-Flashbots-Signature` header value: `address:sig` where `sig` is an
/// EIP-191 personal-sign over the 0x-prefixed hex of `keccak256(body)`.
pub async fn flashbots_signature(signer: &PrivateKeySigner, body: &str) -> Result<String> {
    let hash = keccak256(body.as_bytes());
    let msg = format!("0x{}", hex::encode(hash));
    let sig = signer.sign_message(msg.as_bytes()).await?;
    Ok(format!(
        "{:?}:0x{}",
        signer.address(),
        hex::encode(sig.as_bytes())
    ))
}

/// Build the `eth_sendBundle` params object.
pub fn bundle_params(
    signed_txs: &[String],
    block_number: u64,
    replacement_uuid: Option<&str>,
    reverting_tx_hashes: &[String],
) -> Value {
    let mut params = json!({
        "txs": signed_txs,
        "blockNumber": format!("0x{block_number:x}"),
    });
    if let Some(uuid) = replacement_uuid {
        params["replacementUuid"] = json!(uuid);
    }
    if !reverting_tx_hashes.is_empty() {
        params["revertingTxHashes"] = json!(reverting_tx_hashes);
    }
    params
}

/// POST an `eth_sendBundle` to one builder. `signer` (if set) adds the
/// Flashbots signature header (required by flashbots/titan, ignored by others).
pub async fn send_bundle(
    client: &reqwest::Client,
    url: &str,
    params: &Value,
    signer: Option<&PrivateKeySigner>,
) -> Result<Value> {
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "eth_sendBundle",
        "params": [params],
    });
    let body_str = serde_json::to_string(&body)?;

    let mut req = client
        .post(url)
        .header("Content-Type", "application/json")
        .body(body_str.clone());
    if let Some(s) = signer {
        req = req.header("X-Flashbots-Signature", flashbots_signature(s, &body_str).await?);
    }

    let resp = req.send().await?;
    let val: Value = resp.json().await?;
    Ok(val)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_known_builders_and_urls() {
        assert_eq!(Builder::parse("flashbots"), Some(Builder::Flashbots));
        assert_eq!(Builder::parse("flashbots").unwrap().url(), "https://relay.flashbots.net");
        assert!(Builder::parse("flashbots").unwrap().requires_auth());
        assert!(!Builder::parse("beaverbuild").unwrap().requires_auth());
        assert_eq!(
            Builder::parse("https://my-builder.xyz"),
            Some(Builder::Custom("https://my-builder.xyz".into()))
        );
        assert_eq!(Builder::parse("nonsense"), None);
        // parse_builders skips unknowns
        let bs = parse_builders(&["flashbots".into(), "nope".into(), "rsync".into()]);
        assert_eq!(bs, vec![Builder::Flashbots, Builder::Rsync]);
    }

    #[test]
    fn bundle_params_shape() {
        let p = bundle_params(&["0xabc".into()], 0x100, Some("uuid-1"), &[]);
        assert_eq!(p["txs"][0], "0xabc");
        assert_eq!(p["blockNumber"], "0x100");
        assert_eq!(p["replacementUuid"], "uuid-1");
        assert!(p.get("revertingTxHashes").is_none());
    }

    #[tokio::test]
    async fn flashbots_signature_is_addr_colon_sig() {
        // deterministic test key
        let signer: PrivateKeySigner =
            "0xb3e5dc08b18918cce982438a28877e440aafc01fef4c314b95d0609bf946585f"
                .parse()
                .unwrap();
        let sig = flashbots_signature(&signer, r#"{"hello":"world"}"#).await.unwrap();
        let (addr, sig_hex) = sig.split_once(':').unwrap();
        assert_eq!(addr.to_lowercase(), format!("{:?}", signer.address()));
        assert!(sig_hex.starts_with("0x") && sig_hex.len() == 2 + 130); // 65-byte sig
    }
}
