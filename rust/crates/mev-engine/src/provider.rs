//! Provider construction. Replaces the ethers `Provider::<Ws/Http>` setup in
//! the old `main.rs`/`multi.rs`. Uses `DynProvider` so ws and http providers
//! share one concrete type that is cheap to clone across collectors/executors.

use alloy::network::EthereumWallet;
use alloy::providers::{DynProvider, Provider, ProviderBuilder, WsConnect};
use alloy::signers::local::PrivateKeySigner;
use anyhow::Result;

/// Websocket provider (subscriptions: blocks, logs, pending txs).
pub async fn ws_provider(url: &str) -> Result<DynProvider> {
    let ws = WsConnect::new(url.to_string());
    let provider = ProviderBuilder::new().connect_ws(ws).await?;
    Ok(provider.erased())
}

/// HTTP provider (multicall seeding, eth_call). No signer.
pub async fn http_provider(url: &str) -> Result<DynProvider> {
    let provider = ProviderBuilder::new().connect_http(url.parse()?);
    Ok(provider.erased())
}

/// HTTP provider with a wallet, for filling+signing+sending transactions
/// (public-mempool submission path).
pub async fn signer_http_provider(url: &str, signer: PrivateKeySigner) -> Result<DynProvider> {
    let wallet = EthereumWallet::from(signer);
    let provider = ProviderBuilder::new()
        .wallet(wallet)
        .connect_http(url.parse()?);
    Ok(provider.erased())
}
