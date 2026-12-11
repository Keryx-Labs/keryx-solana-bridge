//! Watches the Keryx chain for deposits to the bridge address.
//!
//! The [`KeryxWatcher`] trait is the seam between the relayer core and the
//! keryxd node. The production implementation will connect over wRPC Borsh
//! (default testnet port 23210) and subscribe to virtual-chain / UTXO
//! notifications, or fall back to polling `get_utxos_by_addresses`.
//!
//! INTEGRATION POINT: the keryx-node repo exposes `kaspa-wrpc-client` /
//! `kaspa-grpc-client` crates; wire one of them in behind this trait once
//! the relayer is built inside (or alongside) that workspace.

use crate::payload::{parse_payload, BridgeOp};
use attestation::DepositAttestation;
use thiserror::Error;
use tokio::sync::mpsc;
use tokio::time::{interval, Duration, MissedTickBehavior};

/// A detected deposit (or NFT lock) to the bridge address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deposit {
    pub tx_id: [u8; 32],
    pub output_index: u32,
    pub amount_sompi: u64,
    /// How deep in the virtual chain this deposit currently sits.
    pub confirmations: u64,
    pub op: BridgeOp,
}

impl Deposit {
    /// Build the attestation guardians should sign for a fungible deposit.
    pub fn to_deposit_attestation(&self) -> Option<DepositAttestation> {
        match &self.op {
            BridgeOp::Deposit { solana_recipient } => Some(DepositAttestation {
                version: attestation::PROTOCOL_VERSION,
                keryx_tx_id: self.tx_id,
                output_index: self.output_index,
                amount_sompi: self.amount_sompi,
                solana_recipient: *solana_recipient,
            }),
            _ => None,
        }
    }
}

#[derive(Debug, Error)]
pub enum WatchError {
    #[error("node connection failed: {0}")]
    Connection(String),
    #[error("rpc error: {0}")]
    Rpc(String),
}

#[async_trait::async_trait]
pub trait KeryxWatcher: Send + Sync {
    /// Stream deposits as they reach `required_confirmations`.
    async fn next_confirmed_deposit(&mut self) -> Result<Deposit, WatchError>;
}

/// A raw observation of a payment to the bridge address, pushed by the node
/// adapter (wRPC subscription or REST poller) into the watcher.
#[derive(Debug, Clone)]
pub struct Observation {
    pub tx_id: [u8; 32],
    pub output_index: u32,
    pub amount_sompi: u64,
    pub payload: Vec<u8>,
}

/// Push-side handle for feeding [`Observation`]s into a [`PollingWatcher`].
/// Clone it for each producer.
#[derive(Clone)]
pub struct WatcherFeed {
    tx: mpsc::Sender<Observation>,
}

impl WatcherFeed {
    pub async fn send(&self, obs: Observation) -> Result<(), WatchError> {
        self.tx
            .send(obs)
            .await
            .map_err(|_| WatchError::Connection("watcher dropped".into()))
    }
}

/// Polling watcher skeleton — validates the full deposit→attestation flow
/// without a live node. Swap in the wRPC implementation for production.
pub struct PollingWatcher {
    pub bridge_address: String,
    pub required_confirmations: u64,
    /// Pending deposits keyed by (tx_id, output_index), awaiting depth.
    pending: Vec<Deposit>,
    rx: Option<mpsc::Receiver<Observation>>,
    poll_interval: Duration,
}

impl PollingWatcher {
    pub fn new(bridge_address: String, required_confirmations: u64) -> Self {
        Self {
            bridge_address,
            required_confirmations,
            pending: Vec::new(),
            rx: None,
            poll_interval: Duration::from_secs(5),
        }
    }

    /// Create a watcher plus its [`WatcherFeed`] handle. Producers (the wRPC
    /// adapter, a test harness, ...) push [`Observation`]s into the feed and
    /// the watcher emits deposits once they mature.
    pub fn with_feed(
        bridge_address: String,
        required_confirmations: u64,
        poll_interval_secs: u64,
        buffer: usize,
    ) -> (WatcherFeed, Self) {
        let (tx, rx) = mpsc::channel(buffer);
        (
            WatcherFeed { tx },
            Self {
                bridge_address,
                required_confirmations,
                pending: Vec::new(),
                rx: Some(rx),
                poll_interval: Duration::from_secs(poll_interval_secs.max(1)),
            },
        )
    }

    /// Feed a raw observation (tx paying the bridge address) into the
    /// watcher. Returns the parsed deposit if the payload is a valid bridge
    /// op; malformed payloads are logged and dropped (never halt the watcher
    /// on user-controlled input).
    pub fn observe(
        &mut self,
        tx_id: [u8; 32],
        output_index: u32,
        amount_sompi: u64,
        payload: &[u8],
    ) -> Option<usize> {
        match parse_payload(payload) {
            Ok(op) => {
                self.pending.push(Deposit {
                    tx_id,
                    output_index,
                    amount_sompi,
                    confirmations: 0,
                    op,
                });
                Some(self.pending.len() - 1)
            }
            Err(e) => {
                tracing::debug!(?e, "ignoring non-bridge payload");
                None
            }
        }
    }

    /// Advance confirmation counts; returns deposits that just crossed the
    /// confirmation threshold (and removes them from pending).
    pub fn tick(&mut self, chain_progressed: bool) -> Vec<Deposit> {
        if chain_progressed {
            for d in &mut self.pending {
                d.confirmations += 1;
            }
        }
        let required = self.required_confirmations;
        let (ready, still_pending) = self
            .pending
            .drain(..)
            .partition(|d| d.confirmations >= required);
        self.pending = still_pending;
        ready
    }
}

#[async_trait::async_trait]
impl KeryxWatcher for PollingWatcher {
    async fn next_confirmed_deposit(&mut self) -> Result<Deposit, WatchError> {
        let mut ticker = interval(self.poll_interval);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            if self.rx.is_some() {
                let rx = self.rx.as_mut().unwrap();
                tokio::select! {
                    obs = rx.recv() => {
                        match obs {
                            Some(o) => {
                                self.observe(o.tx_id, o.output_index, o.amount_sompi, &o.payload);
                            }
                            None => {
                                return Err(WatchError::Connection(
                                    "observation feed closed".into(),
                                ));
                            }
                        }
                    }
                    _ = ticker.tick() => {
                        if let Some(d) = self.tick(true).into_iter().next() {
                            return Ok(d);
                        }
                    }
                }
            } else {
                ticker.tick().await;
                if let Some(d) = self.tick(true).into_iter().next() {
                    return Ok(d);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SYSTEM_PROGRAM: &str = "11111111111111111111111111111111";

    fn deposit_payload() -> Vec<u8> {
        format!("keryx-bridge:{{\"v\":1,\"op\":\"deposit\",\"sol\":\"{SYSTEM_PROGRAM}\"}}")
            .into_bytes()
    }

    #[test]
    fn deposit_matures_after_required_confirmations() {
        let mut w = PollingWatcher::new("keryxtest:qqbridge".into(), 3);
        w.observe([1; 32], 0, 100, &deposit_payload()).unwrap();
        assert!(w.tick(true).is_empty());
        assert!(w.tick(true).is_empty());
        let ready = w.tick(true);
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].amount_sompi, 100);
        // Attestation conversion works for fungible deposits.
        assert!(ready[0].to_deposit_attestation().is_some());
    }

    #[test]
    fn malformed_payload_is_dropped_not_fatal() {
        let mut w = PollingWatcher::new("keryxtest:qqbridge".into(), 1);
        assert!(w.observe([2; 32], 0, 100, b"not bridge data").is_none());
        assert!(w.tick(true).is_empty());
    }

    #[test]
    fn no_progress_means_no_new_confirmations() {
        let mut w = PollingWatcher::new("keryxtest:qqbridge".into(), 2);
        w.observe([3; 32], 0, 100, &deposit_payload()).unwrap();
        assert!(w.tick(false).is_empty());
        assert!(w.tick(false).is_empty());
        assert_eq!(w.tick(true).len(), 0);
        assert_eq!(w.tick(true).len(), 1);
    }

    #[tokio::test]
    async fn feed_driven_watcher_streams_matured_deposits() {
        let (feed, mut w) = PollingWatcher::with_feed("keryxtest:qqbridge".into(), 1, 1, 8);
        feed.send(Observation {
            tx_id: [4; 32],
            output_index: 0,
            amount_sompi: 777,
            payload: deposit_payload(),
        })
        .await
        .unwrap();
        let d = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            w.next_confirmed_deposit(),
        )
        .await
        .expect("deposit should mature within a few poll ticks")
        .unwrap();
        assert_eq!(d.tx_id, [4; 32]);
        assert_eq!(d.amount_sompi, 777);
    }

    #[tokio::test]
    async fn closed_feed_is_a_connection_error() {
        let (feed, mut w) = PollingWatcher::with_feed("keryxtest:qqbridge".into(), 1, 1, 8);
        drop(feed);
        assert!(matches!(
            w.next_confirmed_deposit().await,
            Err(WatchError::Connection(_))
        ));
    }
}
