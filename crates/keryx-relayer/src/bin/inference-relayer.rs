//! Solana ⇄ Keryx inference oracle relayer.
//!
//! Loop:
//! 1. Scan the `keryx-inference` program for `Open` request accounts.
//! 2. Call the keryx-gateway (`/v1/chat/completions`) with the request's
//!    model + prompt, paying KRX from the gateway's wallet.
//! 3. Verify the returned receipt: the quoted request/response tx ids must
//!    exist on the Keryx chain (checked via gRPC `get_block` on the accepting
//!    block) and the cost must fit the escrow.
//! 4. Submit `fulfill_request` on Solana; the escrow pays the relayer and the
//!    answer + receipt stay on-chain.
//!
//! Trust model: the relayer IS the verifier. On-chain checks are limited to
//! value (cost ≤ escrow) and format; receipt authenticity is vouched for by
//! the relayer's reputation. Light-client verification of Keryx on Solana is
//! the trust-minimized endgame, not this iteration.

use anyhow::{anyhow, Context};
use clap::Parser;
use keryx_grpc_client::GrpcClient;
use keryx_relayer::config::RelayerConfig;
use keryx_relayer::solana_client;
use keryx_rpc_core::api::rpc::RpcApi;
use keryx_rpc_core::notify::mode::NotificationMode;
use keryx_rpc_core::RpcHash;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use solana_commitment_config::CommitmentConfig;
use solana_sdk::{
    instruction::{AccountMeta, Instruction},
    pubkey::Pubkey,
    signature::Keypair,
    signer::Signer,
    transaction::Transaction,
};
use std::collections::HashSet;
use std::time::Duration;

/// Discriminator prefix of an `InferenceRequest` account: sha256("account:InferenceRequest")[..8].
fn request_account_discriminator() -> [u8; 8] {
    let hash = Sha256::digest(b"account:InferenceRequest");
    let mut out = [0u8; 8];
    out.copy_from_slice(&hash[..8]);
    out
}

fn anchor_discriminator(name: &str) -> [u8; 8] {
    let hash = Sha256::digest(format!("global:{name}").as_bytes());
    let mut out = [0u8; 8];
    out.copy_from_slice(&hash[..8]);
    out
}

/// Off-chain mirror of the on-chain account layout (borsh order must match
/// `state::InferenceRequest`).
#[derive(Debug)]
struct RequestAccount {
    pubkey: Pubkey,
    agent: Pubkey,
    model: String,
    prompt: String,
    escrow_lamports: u64,
    /// true = decision request (call /v1/decide), false = chat.
    is_decision: bool,
}

fn parse_request_account(pubkey: Pubkey, data: &[u8]) -> anyhow::Result<RequestAccount> {
    use anyhow::ensure;
    let disc = request_account_discriminator();
    ensure!(data.len() >= 8 && data[..8] == disc, "not an InferenceRequest account");
    let mut off = 8usize;
    let take = |off: &mut usize, n: usize| -> anyhow::Result<&[u8]> {
        ensure!(data.len() >= *off + n, "account truncated");
        let s = &data[*off..*off + n];
        *off += n;
        Ok(s)
    };
    let mut agent = [0u8; 32];
    agent.copy_from_slice(take(&mut off, 32)?);
    let read_str = |off: &mut usize| -> anyhow::Result<String> {
        let len = u32::from_le_bytes(take(off, 4)?.try_into().unwrap()) as usize;
        Ok(String::from_utf8(take(off, len)?.to_vec())?)
    };
    let model = read_str(&mut off)?;
    let prompt = read_str(&mut off)?;
    let escrow = u64::from_le_bytes(take(&mut off, 8)?.try_into().unwrap());
    let _created_slot = u64::from_le_bytes(take(&mut off, 8)?.try_into().unwrap());
    let status = take(&mut off, 1)?[0]; // 0 = Open
    ensure!(status == 0, "request not open");
    let kind = take(&mut off, 1)?[0]; // 0 = Chat, 1 = Decision
    Ok(RequestAccount {
        pubkey,
        agent: Pubkey::new_from_array(agent),
        model,
        prompt,
        escrow_lamports: escrow,
        is_decision: kind == 1,
    })
}

#[derive(Deserialize)]
struct ChatResponse {
    choices: Vec<serde_json::Value>,
    keryx: Receipt,
}

/// Decision-model response from /v1/decide.
#[derive(Deserialize)]
struct DecideResponse {
    selected: serde_json::Value,
    options: Vec<serde_json::Value>,
    keryx: Receipt,
}

#[derive(Deserialize, Serialize, Clone)]
struct Receipt {
    network: String,
    model_id: String,
    request_transaction_id: String,
    response_transaction_id: String,
    accepting_block: String,
    cost_sompi: u64,
}

async fn call_gateway(
    http: &reqwest::Client,
    url: &str,
    api_key: &str,
    model: &str,
    prompt: &str,
) -> anyhow::Result<(String, Receipt)> {
    let body = serde_json::json!({
        "model": model,
        "messages": [{"role": "user", "content": prompt}],
    });
    let resp = http
        .post(format!("{url}/v1/chat/completions"))
        .bearer_auth(api_key)
        .json(&body)
        .timeout(Duration::from_secs(360))
        .send()
        .await
        .context("gateway request failed")?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(anyhow!("gateway returned {status}: {text}"));
    }
    let chat: ChatResponse = resp.json().await.context("parsing gateway response")?;
    let text = chat
        .choices
        .first()
        .and_then(|c| c["message"]["content"].as_str())
        .unwrap_or_default()
        .to_string();
    Ok((text, chat.keryx))
}

/// Call /v1/decide. The request's prompt is a JSON decision spec
/// ({"type","state","instructions","options"}), passed through as-is.
/// Returns (selected option key, probabilities in bps, receipt).
async fn call_gateway_decide(
    http: &reqwest::Client,
    url: &str,
    api_key: &str,
    model: &str,
    spec_json: &str,
) -> anyhow::Result<(String, Vec<u16>, Receipt)> {
    let spec: serde_json::Value =
        serde_json::from_str(spec_json).context("request prompt is not a valid decision spec")?;
    let mut body = spec.clone();
    body["model"] = serde_json::Value::String(model.to_string());

    let resp = http
        .post(format!("{url}/v1/decide"))
        .bearer_auth(api_key)
        .json(&body)
        .timeout(Duration::from_secs(360))
        .send()
        .await
        .context("gateway decide request failed")?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(anyhow!("gateway returned {status}: {text}"));
    }
    let d: DecideResponse = resp.json().await.context("parsing decide response")?;

    let selected = d
        .selected
        .get("key")
        .and_then(|k| k.as_str())
        .or_else(|| d.selected.as_str())
        .context("decide response missing selected key")?
        .to_string();
    let probabilities = d
        .options
        .iter()
        .map(|o| {
            o.get("probability")
                .and_then(|p| p.as_f64())
                .map(|p| (p * 10_000.0).round() as u16)
                .unwrap_or(0)
        })
        .collect::<Vec<_>>();
    Ok((selected, probabilities, d.keryx))
}

/// Verify the receipt's response exists on the Keryx chain.
///
/// Match structurally: the accepting block must contain an AI_RESPONSE whose
/// payload begins with the request id (the response binds the request at
/// offset 0). We do NOT compare the response's on-chain tx id to the receipt's
/// `response_transaction_id` — the on-chain id differs from the requester-side
/// id the gateway reports.
async fn verify_receipt(client: &GrpcClient, receipt: &Receipt) -> anyhow::Result<bool> {
    let block_hash: RpcHash = receipt
        .accepting_block
        .parse()
        .context("invalid accepting block hash")?;
    let request_tx: RpcHash = receipt
        .request_transaction_id
        .parse()
        .context("invalid request tx id")?;
    let request_bytes = request_tx.as_bytes();

    let block = match client.get_block(block_hash, true).await {
        Ok(b) => b,
        Err(_) => return Ok(false),
    };
    for tx in &block.transactions {
        if tx.subnetwork_id == keryx_consensus_core::subnets::SUBNETWORK_ID_AI_RESPONSE
            && tx.payload.len() >= 32
            && &tx.payload[..32] == request_bytes
        {
            return Ok(true);
        }
    }
    // The response may be accepted a few blocks after the named accepting block.
    // Walk the selected chain forward a little.
    let start_hash = block.verbose_data.as_ref().map(|v| v.hash).unwrap_or(block_hash);
    let mut cursor = start_hash;
    for _ in 0..40 {
        let vc = match client.get_virtual_chain_from_block(cursor, false, None).await {
            Ok(v) => v,
            Err(_) => break,
        };
        if vc.added_chain_block_hashes.is_empty() {
            break;
        }
        let page = client
            .get_blocks(Some(cursor), true, true)
            .await
            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
        for blk in &page.blocks {
            for tx in &blk.transactions {
                if tx.subnetwork_id == keryx_consensus_core::subnets::SUBNETWORK_ID_AI_RESPONSE
                    && tx.payload.len() >= 32
                    && &tx.payload[..32] == request_bytes
                {
                    return Ok(true);
                }
            }
        }
        cursor = match vc.added_chain_block_hashes.last() {
            Some(h) => *h,
            None => break,
        };
    }
    Ok(false)
}

/// Borsh-serialize the fulfill_request args (RequestAnswer), matching the
/// on-chain layout field-for-field.
fn fulfill_args(answer_text: &str, receipt: &Receipt, relayer: &Pubkey) -> Vec<u8> {
    let mut data = anchor_discriminator("fulfill_request").to_vec();
    let push_str = |data: &mut Vec<u8>, s: &str| {
        data.extend_from_slice(&(s.len() as u32).to_le_bytes());
        data.extend_from_slice(s.as_bytes());
    };
    push_str(&mut data, answer_text);
    push_str(&mut data, &receipt.model_id);
    push_str(&mut data, &receipt.request_transaction_id);
    push_str(&mut data, &receipt.response_transaction_id);
    push_str(&mut data, &receipt.accepting_block);
    data.extend_from_slice(&receipt.cost_sompi.to_le_bytes());
    data.extend_from_slice(relayer.as_ref());
    data
}

/// Borsh-serialize fulfill_decision args: DecisionOutcome, then the receipt
/// scalars in the program's declared order.
fn fulfill_decision_args(
    selected: &str,
    probabilities_bps: &[u16],
    receipt: &Receipt,
) -> Vec<u8> {
    let mut data = anchor_discriminator("fulfill_decision").to_vec();
    let push_str = |data: &mut Vec<u8>, s: &str| {
        data.extend_from_slice(&(s.len() as u32).to_le_bytes());
        data.extend_from_slice(s.as_bytes());
    };
    // DecisionOutcome { selected, probabilities_bps }
    push_str(&mut data, selected);
    data.extend_from_slice(&(probabilities_bps.len() as u32).to_le_bytes());
    for p in probabilities_bps {
        data.extend_from_slice(&p.to_le_bytes());
    }
    // Receipt scalars (model_id, request_tx, response_tx, accepting_block, cost).
    push_str(&mut data, &receipt.model_id);
    push_str(&mut data, &receipt.request_transaction_id);
    push_str(&mut data, &receipt.response_transaction_id);
    push_str(&mut data, &receipt.accepting_block);
    data.extend_from_slice(&receipt.cost_sompi.to_le_bytes());
    data
}

#[derive(Parser)]
#[command(name = "inference-relayer", about = "Solana ⇄ Keryx inference oracle relayer")]
struct Cli {
    #[arg(long, env = "KERYX_BRIDGE_CONFIG", default_value = "relayer.yaml")]
    config: String,
    /// List open requests and exit (don't fulfill).
    #[arg(long)]
    list: bool,
    /// Skip requests for this model (repeatable), e.g. --skip-model keryx-t3.
    #[arg(long = "skip-model")]
    skip_model: Vec<String>,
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
    let gw = cfg
        .gateway
        .clone()
        .ok_or_else(|| anyhow!("config is missing the [gateway] section"))?;

    let program_id: Pubkey = gw
        .inference_program_id
        .parse()
        .context("invalid inference program id")?;
    let payer = solana_client::keypair_from_base58(&cfg.solana.fee_payer_keypair)?;
    let rpc = solana_rpc_client::nonblocking::rpc_client::RpcClient::new_with_commitment(
        cfg.solana.rpc_url.clone(),
        CommitmentConfig::confirmed(),
    );
    let http = reqwest::Client::new();

    // gRPC client for receipt verification against the Keryx chain.
    let grpc = GrpcClient::connect_with_args(
        NotificationMode::Direct,
        format!("grpc://{}", cfg.keryx.rpc_address),
        None,
        false,
        None,
        false,
        Some(500_000),
        Default::default(),
    )
    .await
    .context("connecting to keryxd gRPC")?;

    tracing::info!(
        program = %program_id,
        gateway = %gw.url,
        relayer = %payer.pubkey(),
        "inference relayer starting"
    );

    let mut in_flight: HashSet<Pubkey> = HashSet::new();
    // Requests that failed with a provider-side error (no miner available,
    // spending caps) are retried with backoff instead of every poll.
    let mut retry_after: std::collections::HashMap<Pubkey, std::time::Instant> =
        std::collections::HashMap::new();
    // Agent-side bad specs (400/422 from the gateway) can never fulfill;
    // don't keep retrying them.
    let mut dead: HashSet<Pubkey> = HashSet::new();
    let skip_models: HashSet<&str> = cli.skip_model.iter().map(String::as_str).collect();

    loop {
        // Fetch all InferenceRequest accounts.
        let accounts = rpc
            .get_program_accounts(&program_id)
            .await
            .context("scanning program accounts")?;

        for (pubkey, account) in accounts {
            if in_flight.contains(&pubkey) || dead.contains(&pubkey) {
                continue;
            }
            if let Some(at) = retry_after.get(&pubkey) {
                if std::time::Instant::now() < *at {
                    continue;
                }
            }
            let Ok(req) = parse_request_account(pubkey, &account.data) else {
                continue; // fulfilled/cancelled/foreign accounts
            };

            if cli.list {
                println!(
                    "{pubkey}  model={}  escrow={} lamports  agent={}",
                    req.model, req.escrow_lamports, req.agent
                );
                println!("  prompt: {}", req.prompt.chars().take(120).collect::<String>());
                continue;
            }

            // Skip models this run won't serve (e.g. no provider, or you only
            // want decision tiers). --skip-model can be repeated.
            if skip_models.contains(&req.model.as_str()) {
                continue;
            }

            in_flight.insert(pubkey);
            tracing::info!(
                request = %pubkey,
                model = %req.model,
                escrow = req.escrow_lamports,
                "fulfilling request"
            );

            let outcome = fulfill_one(
                &http, &gw, &req, &grpc, &rpc, &payer, &program_id,
            )
            .await;
            match outcome {
                Ok(sig) => {
                    tracing::info!(request = %pubkey, sig = %sig, "fulfilled");
                    retry_after.remove(&pubkey);
                }
                Err(e) => {
                    let msg = e.to_string();
                    if msg.contains("no_provider") || msg.contains("spending_limit") || msg.contains("preparation_failed") {
                        // Provider-side: miners/caps/wallet. Back off 60s.
                        tracing::warn!(request = %pubkey, %msg, "gateway not ready, backing off 60s");
                        retry_after.insert(pubkey, std::time::Instant::now() + Duration::from_secs(60));
                    } else if msg.contains("gateway returned 400") || msg.contains("gateway returned 422") {
                        // Agent-side bad spec: retrying won't fix it. Drop it.
                        tracing::error!(request = %pubkey, %msg, "unfulfillable request (bad spec), dropping");
                        dead.insert(pubkey);
                    } else {
                        tracing::error!(request = %pubkey, ?e, "fulfillment failed");
                        retry_after.insert(pubkey, std::time::Instant::now() + Duration::from_secs(30));
                    }
                }
            }
            in_flight.remove(&pubkey);
        }

        if cli.list {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_secs(gw.poll_interval_secs)).await;
    }
}

async fn fulfill_one(
    http: &reqwest::Client,
    gw: &keryx_relayer::config::GatewayConfig,
    req: &RequestAccount,
    grpc: &GrpcClient,
    rpc: &solana_rpc_client::nonblocking::rpc_client::RpcClient,
    payer: &Keypair,
    program_id: &Pubkey,
) -> anyhow::Result<solana_sdk::signature::Signature> {
    let (ix_data, receipt): (Vec<u8>, Receipt) = if req.is_decision {
        let (selected, probs, receipt) =
            call_gateway_decide(http, &gw.url, &gw.api_key, &req.model, &req.prompt).await?;
        (fulfill_decision_args(&selected, &probs, &receipt), receipt)
    } else {
        let (answer_text, receipt) =
            call_gateway(http, &gw.url, &gw.api_key, &req.model, &req.prompt).await?;
        (fulfill_args(&answer_text, &receipt, &payer.pubkey()), receipt)
    };

    anyhow::ensure!(
        verify_receipt(grpc, &receipt).await?,
        "receipt tx ids not found in accepting block {} — refusing to submit",
        receipt.accepting_block
    );
    anyhow::ensure!(
        receipt.cost_sompi <= req.escrow_lamports,
        "receipt cost {} exceeds escrow {}",
        receipt.cost_sompi,
        req.escrow_lamports
    );

    let ix = Instruction {
        program_id: *program_id,
        accounts: vec![
            AccountMeta::new(payer.pubkey(), true),
            AccountMeta::new(req.pubkey, false),
            AccountMeta::new_readonly(solana_client::SYSTEM_PROGRAM_ID, false),
        ],
        data: ix_data,
    };
    let blockhash = rpc.get_latest_blockhash().await?;
    let tx = Transaction::new_signed_with_payer(&[ix], Some(&payer.pubkey()), &[payer], blockhash);
    rpc.send_and_confirm_transaction(&tx).await.map_err(Into::into)
}
