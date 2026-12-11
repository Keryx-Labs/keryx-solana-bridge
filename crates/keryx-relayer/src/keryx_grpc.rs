//! Production Keryx watcher: connects to keryxd over gRPC and scans the
//! selected chain for deposits paying the bridge address.
//!
//! Strategy (polling; notification subscriptions can replace the sleep
//! later):
//! 1. Keep a cursor on the virtual selected chain (starts at the current
//!    sink — the watcher never backfills history before startup, so send
//!    deposits only while the relayer is running).
//! 2. Each tick, `get_virtual_chain_from_block(cursor)` reports chain blocks
//!    added/removed since the cursor.
//! 3. Each added block is fetched with transactions; outputs paying the
//!    bridge address become [`Deposit`]s carrying the tx payload, tagged with
//!    the block's blue score.
//! 4. A deposit matures once the sink's blue score is
//!    `required_confirmations` above the accepting block's. Deposits whose
//!    accepting block is removed by a reorg are dropped (loudly).
//!
//! Known limitation: only transactions in selected-chain blocks are seen.
//! A deposit whose block stays red (but is accepted) would be missed until
//! it enters the selected chain — acceptable on testnet; revisit with the
//! UTXO-index path for mainnet.

use crate::config::KeryxConfig;
use crate::keryx::{Deposit, KeryxWatcher, WatchError};
use crate::payload::parse_payload;
use keryx_addresses::Address;
use keryx_grpc_client::GrpcClient;
use keryx_rpc_core::api::rpc::RpcApi;
use keryx_rpc_core::notify::mode::NotificationMode;
use keryx_rpc_core::RpcHash;
use std::collections::VecDeque;
use tokio::time::Duration;

pub struct GrpcWatcher {
    client: GrpcClient,
    bridge_address: Address,
    required_confirmations: u64,
    poll_interval: Duration,
    /// Last processed selected-chain block hash.
    cursor: Option<RpcHash>,
    /// Deposits awaiting confirmation depth.
    pending: Vec<PendingDeposit>,
    /// Matured deposits awaiting consumption.
    ready: VecDeque<Deposit>,
}

struct PendingDeposit {
    deposit: Deposit,
    accepting_block: RpcHash,
    accepting_blue_score: u64,
}

impl GrpcWatcher {
    /// Connect to a keryxd gRPC endpoint (e.g. `192.168.4.204:22210`).
    pub async fn connect(cfg: &KeryxConfig) -> Result<Self, WatchError> {
        let url = format!("grpc://{}", cfg.rpc_address);
        let client = GrpcClient::connect_with_args(
            NotificationMode::Direct,
            url,
            None,
            false,
            None,
            false,
            Some(500_000),
            Default::default(),
        )
        .await
        .map_err(|e| WatchError::Connection(e.to_string()))?;

        let info = client
            .get_server_info()
            .await
            .map_err(|e| WatchError::Rpc(e.to_string()))?;
        if !info.is_synced {
            tracing::warn!("keryxd reports it is not fully synced — deposits may be delayed");
        }
        if !info.has_utxo_index {
            tracing::warn!("keryxd has no UTXO index — fine for block scanning, needed for payouts");
        }
        let network = info.network_id.to_string();
        if network != cfg.network {
            return Err(WatchError::Connection(format!(
                "network mismatch: node is {network}, config expects {}",
                cfg.network
            )));
        }

        let bridge_address = Address::try_from(cfg.bridge_address.as_str())
            .map_err(|e| WatchError::Connection(format!("invalid bridge address: {e}")))?;

        tracing::info!(
            network = %network,
            server = %info.server_version,
            bridge = %cfg.bridge_address,
            "connected to keryxd"
        );

        Ok(Self {
            client,
            bridge_address,
            required_confirmations: cfg.required_confirmations,
            poll_interval: Duration::from_secs(cfg.poll_interval_secs.max(1)),
            cursor: None,
            pending: Vec::new(),
            ready: VecDeque::new(),
        })
    }

    async fn poll_once(&mut self) -> Result<(), WatchError> {
        let dag = self
            .client
            .get_block_dag_info()
            .await
            .map_err(|e| WatchError::Rpc(e.to_string()))?;

        // Initialize the cursor at the current sink: watch new deposits only.
        // (Starting at the pruning point would mean scanning ~2 days of
        // blocks on first boot.)
        let cursor = *self.cursor.get_or_insert(dag.sink);

        let resp = self
            .client
            .get_virtual_chain_from_block(cursor, false, None)
            .await
            .map_err(|e| WatchError::Rpc(e.to_string()))?;

        // Reorg handling: drop deposits whose accepting block left the
        // selected chain.
        if !resp.removed_chain_block_hashes.is_empty() {
            let removed = &resp.removed_chain_block_hashes;
            let before = self.pending.len();
            self.pending.retain(|p| {
                let keep = !removed.contains(&p.accepting_block);
                if !keep {
                    tracing::warn!(
                        tx = hex::encode(p.deposit.tx_id),
                        "deposit's accepting block reorged out — dropping (will re-detect if re-accepted)"
                    );
                }
                keep
            });
            if self.pending.len() < before {
                tracing::warn!(
                    dropped = before - self.pending.len(),
                    "reorg dropped pending deposits"
                );
            }
        }

        // Sink blue score is our confirmation yardstick.
        let sink = self
            .client
            .get_block(dag.sink, false)
            .await
            .map_err(|e| WatchError::Rpc(e.to_string()))?;
        let sink_blue = sink
            .verbose_data
            .map(|v| v.blue_score)
            .unwrap_or_default();

        for hash in &resp.added_chain_block_hashes {
            self.scan_block(*hash, sink_blue).await?;
            self.cursor = Some(*hash);
        }

        // Mature pending deposits.
        let required = self.required_confirmations;
        let (ready, still_pending): (Vec<_>, Vec<_>) = self
            .pending
            .drain(..)
            .partition(|p| sink_blue.saturating_sub(p.accepting_blue_score) >= required);
        self.pending = still_pending;
        for p in ready {
            let mut d = p.deposit;
            d.confirmations = sink_blue - p.accepting_blue_score;
            tracing::info!(
                tx = hex::encode(d.tx_id),
                output = d.output_index,
                amount = d.amount_sompi,
                confirmations = d.confirmations,
                "deposit confirmed"
            );
            self.ready.push_back(d);
        }
        Ok(())
    }

    /// Scan one selected-chain block for outputs paying the bridge address.
    async fn scan_block(&mut self, hash: RpcHash, sink_blue: u64) -> Result<(), WatchError> {
        let block = self
            .client
            .get_block(hash, true)
            .await
            .map_err(|e| WatchError::Rpc(e.to_string()))?;
        let blue_score = block
            .verbose_data
            .map(|v| v.blue_score)
            .unwrap_or_default();

        for tx in &block.transactions {
            // Cheap pre-filter: only bridge payloads are interesting.
            if !tx.payload.starts_with(crate::payload::PAYLOAD_PREFIX.as_bytes()) {
                continue;
            }
            let Some(tx_verbose) = &tx.verbose_data else {
                tracing::warn!(block = %hash, "transaction missing verbose data, skipped");
                continue;
            };
            let tx_id = tx_verbose.transaction_id.as_bytes();

            for (i, out) in tx.outputs.iter().enumerate() {
                let pays_bridge = out
                    .verbose_data
                    .as_ref()
                    .map(|v| v.script_public_key_address == self.bridge_address)
                    .unwrap_or(false);
                if !pays_bridge {
                    continue;
                }
                match parse_payload(&tx.payload) {
                    Ok(op) => {
                        let confirmations = sink_blue.saturating_sub(blue_score);
                        let deposit = Deposit {
                            tx_id,
                            output_index: i as u32,
                            amount_sompi: out.value,
                            confirmations,
                            op,
                        };
                        if confirmations >= self.required_confirmations {
                            self.ready.push_back(deposit);
                        } else {
                            self.pending.push(PendingDeposit {
                                deposit,
                                accepting_block: hash,
                                accepting_blue_score: blue_score,
                            });
                        }
                    }
                    Err(e) => {
                        tracing::debug!(block = %hash, ?e, "ignoring malformed bridge payload");
                    }
                }
            }
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl KeryxWatcher for GrpcWatcher {
    async fn next_confirmed_deposit(&mut self) -> Result<Deposit, WatchError> {
        loop {
            if let Some(d) = self.ready.pop_front() {
                return Ok(d);
            }
            self.poll_once().await?;
            if let Some(d) = self.ready.pop_front() {
                return Ok(d);
            }
            tokio::time::sleep(self.poll_interval).await;
        }
    }
}

impl GrpcWatcher {
    pub fn required_confirmations(&self) -> u64 {
        self.required_confirmations
    }
}
