//! Dev tool: send a bridge deposit from the local keryx wallet.
//!
//! Locks KERX at the bridge address with a `keryx-bridge` payload naming the
//! Solana recipient. The keryx wallet CLI has no `--payload` flag; this talks
//! to the wallet core directly (same local store as `keryx-cli`, so the
//! default wallet and accounts are shared).
//!
//! Prerequisites:
//! - keryxd running with wRPC Borsh (`--rpclisten-borsh=<lan-ip>`); the
//!   wallet speaks wRPC, not gRPC.
//! - A synced wallet account with balance (created via `keryx-cli`).
//!
//! The wallet secret is read from `KERYX_WALLET_SECRET` or prompted.

use anyhow::{anyhow, Context};
use clap::Parser;
use keryx_consensus_core::network::{NetworkId, NetworkType};
use keryx_relayer::{config::RelayerConfig, payload};
use keryx_wallet_core::api::traits::WalletApi;
use keryx_wallet_core::prelude::*;
use std::sync::Arc;

#[derive(Parser)]
#[command(name = "bridge-deposit", about = "Send a Keryx bridge deposit with payload (dev tool)")]
struct Cli {
    #[arg(long, env = "KERYX_BRIDGE_CONFIG", default_value = "relayer.yaml")]
    config: String,
    /// Solana recipient for the minted wKERX (base58).
    #[arg(long)]
    sol: String,
    /// Amount in sompi (1 KERX = 10^8 sompi).
    #[arg(long)]
    amount: u64,
    /// Wallet filename in the default store (omit for the default wallet).
    #[arg(long)]
    wallet_file: Option<String>,
    /// Account index (as listed by `keryx-cli account list`).
    #[arg(long, default_value = "0")]
    account: usize,
}

fn parse_network(s: &str) -> anyhow::Result<NetworkId> {
    let (kind, suffix) = match s.split_once('-') {
        Some((k, s)) => (k, Some(s.parse::<u8>().context("invalid network suffix")?)),
        None => (s, None),
    };
    let network_type = match kind {
        "mainnet" => NetworkType::Mainnet,
        "testnet" => NetworkType::Testnet,
        "devnet" => NetworkType::Devnet,
        "simnet" => NetworkType::Simnet,
        other => return Err(anyhow!("unknown network type: {other}")),
    };
    Ok(match suffix {
        Some(s) => NetworkId::with_suffix(network_type, s as u32),
        None => NetworkId::try_new(network_type)
            .map_err(|e| anyhow!("invalid network id {s}: {e}"))?,
    })
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    let cfg = RelayerConfig::load(&cli.config)?;

    // Validate the Solana recipient before touching the wallet.
    payload::decode_solana_address(&cli.sol).map_err(|e| anyhow!(e.to_string()))?;
    let bridge_address = keryx_addresses::Address::try_from(cfg.keryx.bridge_address.as_str())
        .map_err(|e| anyhow!("invalid bridge address: {e}"))?;
    let network_id = parse_network(&cfg.keryx.network)?;

    let deposit_payload =
        format!("keryx-bridge:{{\"v\":1,\"op\":\"deposit\",\"sol\":\"{}\"}}", cli.sol);

    let wallet = Arc::new(
        Wallet::try_new(Wallet::local_store()?, None, Some(network_id))
            .context("creating wallet")?,
    );
    wallet.clone().start().await.context("starting wallet")?;
    wallet
        .clone()
        .connect(Some(cfg.keryx.wrpc_address()), &network_id)
        .await
        .context("connecting to keryxd wRPC")?;

    let secret = match std::env::var("KERYX_WALLET_SECRET") {
        Ok(s) => s,
        Err(_) => rpassword::prompt_password("Wallet secret: ").context("reading secret")?,
    };
    let secret = Secret::from(secret.as_str());

    let descriptors = wallet
        .clone()
        .wallet_open(secret.clone(), cli.wallet_file.clone(), true, false)
        .await
        .context("opening wallet")?
        .ok_or_else(|| anyhow!("wallet open returned no accounts"))?;

    if descriptors.is_empty() {
        return Err(anyhow!("wallet has no accounts — create one with keryx-cli first"));
    }
    for (i, d) in descriptors.iter().enumerate() {
        println!(
            "  account #{i}: {} (receive: {})",
            d.account_name.as_deref().unwrap_or("<unnamed>"),
            d.receive_address
                .as_ref()
                .map(|a| a.to_string())
                .unwrap_or_else(|| "?".into())
        );
    }
    let account = descriptors
        .get(cli.account)
        .ok_or_else(|| anyhow!("no account at index {}", cli.account))?;
    wallet
        .clone()
        .accounts_activate(Some(vec![account.account_id]))
        .await
        .context("activating account")?;

    // Give the account a moment to sync its UTXOs before generating.
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;

    let destination = PaymentDestination::PaymentOutputs(PaymentOutputs {
        outputs: vec![PaymentOutput {
            address: bridge_address,
            amount: cli.amount,
        }],
    });

    let summary = wallet
        .accounts_send_call(AccountsSendRequest {
            account_id: account.account_id,
            wallet_secret: secret,
            payment_secret: None,
            destination,
            fee_rate: None,
            priority_fee_sompi: Fees::None,
            payload: Some(deposit_payload.clone().into_bytes()),
        })
        .await
        .context("send failed")?;

    println!("deposit sent!");
    println!("  amount:   {} sompi", cli.amount);
    println!("  to:       {}", cfg.keryx.bridge_address);
    println!("  payload:  {deposit_payload}");
    println!("  summary:  {summary:?}");
    Ok(())
}
