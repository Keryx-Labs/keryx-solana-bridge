//! Dev tool: cancel an expired, unfulfilled inference request and refund the escrow.

use anyhow::Context;
use clap::Parser;
use keryx_relayer::config::RelayerConfig;
use keryx_relayer::solana_client;
use sha2::{Digest, Sha256};
use solana_commitment_config::CommitmentConfig;
use solana_sdk::{
    instruction::{AccountMeta, Instruction},
    pubkey::Pubkey,
    signer::Signer,
    transaction::Transaction,
};

fn anchor_discriminator(name: &str) -> [u8; 8] {
    let hash = Sha256::digest(format!("global:{name}").as_bytes());
    let mut out = [0u8; 8];
    out.copy_from_slice(&hash[..8]);
    out
}

#[derive(Parser)]
#[command(name = "cancel-inference", about = "Cancel an expired inference request and refund its escrow")]
struct Cli {
    #[arg(long, env = "KERYX_BRIDGE_CONFIG", default_value = "relayer.yaml")]
    config: String,
    /// The request PDA to cancel.
    #[arg(long)]
    request: String,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let cfg = RelayerConfig::load(&cli.config)?;
    let gw = cfg.gateway.as_ref().context("config missing [gateway]")?;
    let program_id: Pubkey = gw.inference_program_id.parse().context("invalid program id")?;
    let payer = solana_client::keypair_from_base58(&cfg.solana.fee_payer_keypair)?;
    let request: Pubkey = cli.request.parse().context("invalid request address")?;

    let ix = Instruction {
        program_id,
        accounts: vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(request, false),
            AccountMeta::new_readonly(solana_client::SYSTEM_PROGRAM_ID, false),
        ],
        data: anchor_discriminator("cancel_request").to_vec(),
    };

    let rpc = solana_rpc_client::nonblocking::rpc_client::RpcClient::new_with_commitment(
        cfg.solana.rpc_url.clone(),
        CommitmentConfig::confirmed(),
    );
    let blockhash = rpc.get_latest_blockhash().await?;
    let tx = Transaction::new_signed_with_payer(&[ix], Some(&payer.pubkey()), &[payer], blockhash);
    let sig = rpc.send_and_confirm_transaction(&tx).await?;
    println!("cancelled {request}: {sig}");
    Ok(())
}
