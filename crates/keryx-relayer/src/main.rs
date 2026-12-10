use anyhow::Context;
use clap::{Parser, Subcommand};
use keryx_relayer::{
    bridge::{Bridge, FileStore},
    config::{RelayerConfig, SolanaConfig},
    keryx::PollingWatcher,
    keryx_grpc::GrpcWatcher,
    keys::GuardianSigner,
    payload,
    solana::{LoggingSubmitter, SolanaSubmitter},
    solana_client,
};
use solana_sdk::signer::Signer;
use tracing_subscriber::EnvFilter;

/// Build the production Solana submitter from config.
fn build_submitter(
    cfg: &RelayerConfig,
) -> anyhow::Result<solana_client::AnchorSubmitter> {
    let SolanaConfig {
        rpc_url,
        program_id,
        fee_payer_keypair,
        priority_fee_micro_lamports,
    } = &cfg.solana;
    let client =
        solana_client::BridgeClient::new(rpc_url, program_id, *priority_fee_micro_lamports)?;
    let payer = solana_client::keypair_from_base58(fee_payer_keypair)?;
    Ok(solana_client::AnchorSubmitter::new(
        client,
        payer,
        cfg.guardian_key_bytes(),
    ))
}

/// gRPC probe of keryxd sync/network state (no wallet or bridge setup needed).
async fn node_info(rpc_address: &str) -> anyhow::Result<()> {
    use keryx_grpc_client::GrpcClient;
    use keryx_rpc_core::api::rpc::RpcApi;
    use keryx_rpc_core::notify::mode::NotificationMode;

    let client = GrpcClient::connect_with_args(
        NotificationMode::Direct,
        format!("grpc://{rpc_address}"),
        None,
        false,
        None,
        false,
        Some(500_000),
        Default::default(),
    )
    .await
    .context("connecting to keryxd gRPC")?;

    let info = client.get_server_info().await?;
    let dag = client.get_block_dag_info().await?;

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis() as u64;
    let lag_secs = now_ms.saturating_sub(dag.past_median_time) / 1000;

    println!("keryxd at {rpc_address}");
    println!("  server:        {}", info.server_version);
    println!("  network:       {}", info.network_id);
    println!("  is_synced:     {}", info.is_synced);
    println!("  has_utxoindex: {}", info.has_utxo_index);
    println!("  blocks:        {}", dag.block_count);
    println!("  headers:       {}", dag.header_count);
    println!("  virtual DAA:   {}", dag.virtual_daa_score);
    if info.is_synced {
        println!("  chain tip:     current (lag {lag_secs}s)");
    } else {
        println!(
            "  chain tip:     ~{}h {}m behind (past median)",
            lag_secs / 3600,
            (lag_secs % 3600) / 60
        );
    }
    Ok(())
}

#[derive(Parser)]
#[command(name = "keryx-relayer", version, about = "Keryx ⇄ Solana bridge guardian relayer")]
struct Cli {
    /// Path to the relayer config YAML.
    #[arg(long, env = "KERYX_BRIDGE_CONFIG", default_value = "relayer.yaml")]
    config: String,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the guardian relayer loop.
    Run {
        /// Log mints instead of submitting them (no Solana txs sent).
        #[arg(long)]
        dry_run: bool,
    },
    /// Generate a fresh guardian keypair and print its pubkey.
    Keygen {
        /// Output file for the 32-byte seed (hex).
        #[arg(long, default_value = "guardian.key")]
        out: String,
    },
    /// Validate config and print the derived guardian set.
    CheckConfig,
    /// Connect to the keryxd node and print sync/network status. Validates
    /// the keryx section of the config (address, network, connectivity).
    CheckNode,
    /// Print detailed sync info (is_synced, DAA scores, time lag).
    NodeInfo,
    /// Initialize the on-chain bridge (config PDA + wKERX mint) from the
    /// guardian set in the config file. Run once after `anchor deploy`.
    InitBridge,
    /// Dev tool: fabricate a deposit attestation, sign it with the local
    /// guardian key, and submit a real mint to Solana. Exercises the full
    /// submitter path without a Keryx node. Do not point at mainnet.
    DevMint {
        /// Amount in sompi to mint.
        #[arg(long, default_value = "100000000")]
        amount: u64,
        /// Solana recipient (base58). Defaults to the fee payer.
        #[arg(long)]
        recipient: Option<String>,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .init();

    let cli = Cli::parse();

    match cli.command {
        Command::Keygen { out } => {
            let mut seed = [0u8; 32];
            {
                use rand_core::{OsRng, RngCore};
                OsRng.fill_bytes(&mut seed);
            }
            let key = ed25519_dalek::SigningKey::from_bytes(&seed);
            std::fs::write(&out, hex::encode(seed))
                .with_context(|| format!("writing {out}"))?;
            println!("guardian pubkey: {}", hex::encode(key.verifying_key().to_bytes()));
            println!("seed written to {out} (keep it secret!)");
            Ok(())
        }
        Command::CheckConfig => {
            let cfg = RelayerConfig::load(&cli.config)?;
            println!("config OK");
            println!("  keryx: {} ({})", cfg.keryx.rpc_address, cfg.keryx.network);
            println!("  solana: {} program {}", cfg.solana.rpc_url, cfg.solana.program_id);
            println!(
                "  guardians: {}-of-{}, this guardian = #{}",
                cfg.guardian.threshold,
                cfg.guardian.guardian_pubkeys.len(),
                cfg.guardian.index
            );
            Ok(())
        }
        Command::Run { dry_run } => {
            let cfg = RelayerConfig::load(&cli.config)?;
            let signer = GuardianSigner::load(
                cfg.guardian.index,
                std::path::Path::new(&cfg.guardian.key_file),
            )?;
            tracing::info!(
                guardian = cfg.guardian.index,
                pubkey = hex::encode(signer.pubkey()),
                threshold = cfg.guardian.threshold,
                guardians = cfg.guardian.guardian_pubkeys.len(),
                "relayer starting"
            );

            let store = FileStore::load(std::path::Path::new(&cfg.state_file))?;
            if dry_run {
                tracing::warn!("--dry-run: polling watcher with no feed + logging submitter (offline mode)");
                let (_feed, watcher) = PollingWatcher::with_feed(
                    cfg.keryx.bridge_address.clone(),
                    cfg.keryx.required_confirmations,
                    cfg.keryx.poll_interval_secs,
                    256,
                );
                let mut bridge = Bridge::new(
                    watcher,
                    LoggingSubmitter,
                    signer,
                    cfg.guardian_key_bytes(),
                    cfg.guardian.threshold,
                    store,
                );
                bridge.run().await?;
            } else {
                let watcher = GrpcWatcher::connect(&cfg.keryx).await?;
                let submitter = build_submitter(&cfg)?;
                let mut bridge = Bridge::new(
                    watcher,
                    submitter,
                    signer,
                    cfg.guardian_key_bytes(),
                    cfg.guardian.threshold,
                    store,
                );
                bridge.run().await?;
            }
            Ok(())
        }
        Command::CheckNode => {
            let cfg = RelayerConfig::load(&cli.config)?;
            let watcher = GrpcWatcher::connect(&cfg.keryx).await?;
            println!("connected to keryxd at {}", cfg.keryx.rpc_address);
            println!("  bridge address: {}", cfg.keryx.bridge_address);
            println!("  required confirmations: {}", watcher.required_confirmations());
            Ok(())
        }
        Command::NodeInfo => {
            let cfg = RelayerConfig::load(&cli.config)?;
            node_info(&cfg.keryx.rpc_address).await
        }
        Command::InitBridge => {
            let cfg = RelayerConfig::load(&cli.config)?;
            let client = solana_client::BridgeClient::new(
                &cfg.solana.rpc_url,
                &cfg.solana.program_id,
                cfg.solana.priority_fee_micro_lamports,
            )?;
            let payer = solana_client::keypair_from_base58(&cfg.solana.fee_payer_keypair)?;
            let guardians = cfg.guardian_key_bytes();
            let sig = client
                .initialize(&payer, &guardians, cfg.guardian.threshold)
                .await?;
            println!("bridge initialized: {sig}");
            println!("  config PDA: {}", client.config_pda().0);
            println!("  mint PDA:   {}", client.mint_pda().0);
            println!("  guardians: {}-of-{}", cfg.guardian.threshold, guardians.len());
            Ok(())
        }
        Command::DevMint { amount, recipient } => {
            let cfg = RelayerConfig::load(&cli.config)?;
            let signer = GuardianSigner::load(
                cfg.guardian.index,
                std::path::Path::new(&cfg.guardian.key_file),
            )?;
            let payer = solana_client::keypair_from_base58(&cfg.solana.fee_payer_keypair)?;
            let recipient: [u8; 32] = match recipient {
                Some(r) => payload::decode_solana_address(&r)
                    .map_err(|e| anyhow::anyhow!(e.to_string()))?,
                None => payer.pubkey().to_bytes(),
            };

            // Fabricate a unique deposit so replays don't collide with the
            // on-chain processed PDA.
            let mut tx_id = [0u8; 32];
            {
                use rand_core::{OsRng, RngCore};
                OsRng.fill_bytes(&mut tx_id);
            }
            let attestation = attestation::DepositAttestation {
                version: attestation::PROTOCOL_VERSION,
                keryx_tx_id: tx_id,
                output_index: 0,
                amount_sompi: amount,
                solana_recipient: recipient,
            };
            let sig = signer.sign_attestation(&attestation)?;
            let sigs = attestation::SignatureSet {
                signatures: vec![sig],
            };

            let submitter = build_submitter(&cfg)?;
            let tx_sig = submitter.mint_wrapped(&attestation, &sigs).await?;
            println!("mint submitted: {tx_sig}");
            println!(
                "  {} sompi -> {}",
                amount,
                payload::encode_solana_address(&recipient)
            );
            Ok(())
        }
    }
}
