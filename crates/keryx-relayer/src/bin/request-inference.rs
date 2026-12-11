//! Dev tool: open an inference request on the local keryx-inference program.
//!
//! Usage: cargo run -p keryx-relayer --bin request-inference -- \
//!   --model keryx-t4 --prompt "..." --escrow 100000000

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

/// Request PDA: ["inference", agent, sha256(model), sha256(prompt)].
pub fn request_pda(program_id: &Pubkey, agent: &Pubkey, model: &str, prompt: &str) -> (Pubkey, u8) {
    let model_hash = Sha256::digest(model.as_bytes());
    let prompt_hash = Sha256::digest(prompt.as_bytes());
    Pubkey::find_program_address(
        &[
            b"inference",
            agent.as_ref(),
            model_hash.as_slice(),
            prompt_hash.as_slice(),
        ],
        program_id,
    )
}

#[derive(Parser)]
#[command(name = "request-inference", about = "Open a Keryx inference request on Solana (dev tool)")]
struct Cli {
    #[arg(long, env = "KERYX_BRIDGE_CONFIG", default_value = "relayer.yaml")]
    config: String,
    /// Gateway model name: chat tiers (keryx-t2..t7) or decision (keryx-t0/t1).
    #[arg(long)]
    model: String,
    /// Chat: the prompt text. Decision: a JSON spec
    /// ({"type":"yes_no","state":"...","instructions":"...","options":[...]}).
    #[arg(long)]
    prompt: String,
    /// Lamports to escrow (max the agent will pay).
    #[arg(long)]
    escrow: u64,
    /// Decision request (calls /v1/decide). Inferred from model when omitted.
    #[arg(long)]
    decision: bool,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let cfg = RelayerConfig::load(&cli.config)?;
    let gw = cfg
        .gateway
        .as_ref()
        .context("config is missing the [gateway] section")?;
    let program_id: Pubkey = gw
        .inference_program_id
        .parse()
        .context("invalid inference program id")?;
    let payer = solana_client::keypair_from_base58(&cfg.solana.fee_payer_keypair)?;

    let (request_pda, _) = request_pda(&program_id, &payer.pubkey(), &cli.model, &cli.prompt);

    let mut data = anchor_discriminator("create_request").to_vec();
    for s in [&cli.model, &cli.prompt] {
        data.extend_from_slice(&(s.len() as u32).to_le_bytes());
        data.extend_from_slice(s.as_bytes());
    }
    data.extend_from_slice(&cli.escrow.to_le_bytes());
    // RequestKind: 0 = Chat, 1 = Decision (borsh enum discriminant).
    let is_decision = cli.decision || matches!(cli.model.as_str(), "keryx-t0" | "keryx-t1");
    data.push(if is_decision { 1 } else { 0 });

    let ix = Instruction {
        program_id,
        accounts: vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(request_pda, false),
            AccountMeta::new_readonly(solana_client::SYSTEM_PROGRAM_ID, false),
        ],
        data,
    };

    let rpc = solana_rpc_client::nonblocking::rpc_client::RpcClient::new_with_commitment(
        cfg.solana.rpc_url.clone(),
        CommitmentConfig::confirmed(),
    );
    let blockhash = rpc.get_latest_blockhash().await?;
    let tx = Transaction::new_signed_with_payer(&[ix], Some(&payer.pubkey()), &[payer], blockhash);
    let sig = rpc.send_and_confirm_transaction(&tx).await?;

    println!("request opened: {sig}");
    println!("  request PDA: {request_pda}");
    println!("  escrow:      {} lamports", cli.escrow);
    println!("  model:       {}", cli.model);
    Ok(())
}
