//! Core bridge orchestration: deposit → attestation → M-of-N aggregation →
//! mint submission.
//!
//! [`Bridge`] drives the flow end to end. Deposits arrive from a
//! [`KeryxWatcher`], are converted to [`DepositAttestation`]s, signed by this
//! guardian, and collected in a [`SignatureAggregator`] until the on-chain
//! threshold is met — at which point the bundle is submitted via a
//! [`SolanaSubmitter`].
//!
//! Replay protection is layered: a local [`ProcessedStore`] (persisted across
//! restarts) short-circuits known attestations, the on-chain processed-PDA is
//! consulted for anything unknown, and the program itself is the final
//! authority.
//!
//! Peer guardian signatures arrive out-of-band today (see
//! [`Bridge::add_guardian_signature`]); the P2P guardian swarm will plug into
//! that seam.

use crate::keryx::{Deposit, KeryxWatcher, WatchError};
use crate::keys::GuardianSigner;
use crate::solana::{SolanaSubmitter, SubmitError};
use attestation::{Attestation, AttestationError, DepositAttestation, GuardianSignature, SignatureSet};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum BridgeError {
    #[error("watcher error: {0}")]
    Watch(#[from] WatchError),
    #[error("attestation error: {0}")]
    Attestation(#[from] AttestationError),
    #[error("submit error: {0}")]
    Submit(#[from] SubmitError),
    #[error("state store error: {0}")]
    Store(#[from] std::io::Error),
}

// ---------------------------------------------------------------------------
// Signature aggregation
// ---------------------------------------------------------------------------

/// Collects verified guardian signatures over one attestation message until
/// the M-of-N threshold is met. Every added signature is verified against the
/// configured guardian set; duplicates and out-of-bounds indices are rejected.
pub struct SignatureAggregator {
    message: Vec<u8>,
    guardian_keys: Vec<[u8; 32]>,
    threshold: u8,
    signatures: Vec<GuardianSignature>,
    seen: HashSet<u8>,
}

impl SignatureAggregator {
    pub fn new(message: Vec<u8>, guardian_keys: Vec<[u8; 32]>, threshold: u8) -> Self {
        Self {
            message,
            guardian_keys,
            threshold,
            signatures: Vec::new(),
            seen: HashSet::new(),
        }
    }

    /// Verify and record one guardian's signature. Returns `true` when this
    /// addition reaches the threshold.
    pub fn add(&mut self, sig: GuardianSignature) -> Result<bool, AttestationError> {
        let idx = sig.guardian_index;
        let key_bytes = self.guardian_keys.get(idx as usize).ok_or_else(|| {
            AttestationError::InvalidSignature(format!("guardian index {idx} out of bounds"))
        })?;
        if !self.seen.insert(idx) {
            return Err(AttestationError::InvalidSignature(format!(
                "duplicate signature from guardian {idx}"
            )));
        }
        let key = VerifyingKey::from_bytes(key_bytes)
            .map_err(|e| AttestationError::InvalidSignature(e.to_string()))?;
        key.verify(&self.message, &Signature::from_bytes(&sig.signature))
            .map_err(|e| {
                self.seen.remove(&idx);
                AttestationError::InvalidSignature(e.to_string())
            })?;
        self.signatures.push(sig);
        Ok(self.signatures.len() >= self.threshold as usize)
    }

    pub fn is_complete(&self) -> bool {
        self.signatures.len() >= self.threshold as usize
    }

    pub fn signature_set(&self) -> SignatureSet {
        SignatureSet {
            signatures: self.signatures.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// Processed-attestation store
// ---------------------------------------------------------------------------

/// Records attestation ids that have been minted, so restarts and duplicate
/// watcher events never resubmit.
pub trait ProcessedStore: Send {
    fn contains(&self, id: &[u8; 32]) -> bool;
    fn insert(&mut self, id: [u8; 32]) -> std::io::Result<()>;
}

/// In-memory store (tests / ephemeral runs).
#[derive(Default)]
pub struct MemoryStore {
    set: HashSet<[u8; 32]>,
}

impl ProcessedStore for MemoryStore {
    fn contains(&self, id: &[u8; 32]) -> bool {
        self.set.contains(id)
    }
    fn insert(&mut self, id: [u8; 32]) -> std::io::Result<()> {
        self.set.insert(id);
        Ok(())
    }
}

/// Append-only file of hex attestation ids, one per line. Survives restarts.
pub struct FileStore {
    path: PathBuf,
    set: HashSet<[u8; 32]>,
}

impl FileStore {
    pub fn load(path: &Path) -> std::io::Result<Self> {
        let mut set = HashSet::new();
        match std::fs::read_to_string(path) {
            Ok(text) => {
                for line in text.lines() {
                    let line = line.trim();
                    if line.is_empty() {
                        continue;
                    }
                    match hex::decode(line) {
                        Ok(bytes) if bytes.len() == 32 => {
                            let mut id = [0u8; 32];
                            id.copy_from_slice(&bytes);
                            set.insert(id);
                        }
                        _ => tracing::warn!(line, "ignoring malformed state line"),
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        Ok(Self {
            path: path.to_path_buf(),
            set,
        })
    }
}

impl ProcessedStore for FileStore {
    fn contains(&self, id: &[u8; 32]) -> bool {
        self.set.contains(id)
    }
    fn insert(&mut self, id: [u8; 32]) -> std::io::Result<()> {
        if self.set.insert(id) {
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)?;
            writeln!(f, "{}", hex::encode(id))?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Bridge orchestrator
// ---------------------------------------------------------------------------

struct PendingAttestation {
    attestation: DepositAttestation,
    aggregator: SignatureAggregator,
    attempts: u32,
}

/// Drives one direction of the bridge: Keryx deposits → Solana mints.
pub struct Bridge<W, S, P> {
    watcher: W,
    submitter: S,
    signer: GuardianSigner,
    guardian_keys: Vec<[u8; 32]>,
    threshold: u8,
    store: P,
    /// Attestations awaiting more guardian signatures (or a submit retry).
    pending: HashMap<[u8; 32], PendingAttestation>,
}

impl<W, S, P> Bridge<W, S, P>
where
    W: KeryxWatcher,
    S: SolanaSubmitter,
    P: ProcessedStore,
{
    pub fn new(
        watcher: W,
        submitter: S,
        signer: GuardianSigner,
        guardian_keys: Vec<[u8; 32]>,
        threshold: u8,
        store: P,
    ) -> Self {
        Self {
            watcher,
            submitter,
            signer,
            guardian_keys,
            threshold,
            store,
            pending: HashMap::new(),
        }
    }

    /// Run forever: consume confirmed deposits and service pending
    /// attestations. Returns only on watcher failure.
    pub async fn run(&mut self) -> Result<(), BridgeError> {
        loop {
            let deposit = self.watcher.next_confirmed_deposit().await?;
            if let Err(e) = self.handle_deposit(deposit).await {
                tracing::error!(?e, "failed to handle deposit");
            }
            if let Err(e) = self.retry_ready().await {
                tracing::error!(?e, "failed to persist processed attestation");
            }
        }
    }

    /// Process one confirmed deposit: dedupe, sign, aggregate, and mint when
    /// the threshold is met. Returns the Solana tx signature if a mint was
    /// submitted.
    pub async fn handle_deposit(
        &mut self,
        deposit: Deposit,
    ) -> Result<Option<String>, BridgeError> {
        let Some(attestation) = deposit.to_deposit_attestation() else {
            tracing::info!(op = ?deposit.op, "non-fungible op — handled by the NFT lane, skipping");
            return Ok(None);
        };
        let id = attestation.attestation_id()?;
        if self.store.contains(&id) || self.pending.contains_key(&id) {
            tracing::debug!(id = hex::encode(id), "attestation already known, skipping");
            return Ok(None);
        }
        if self.submitter.is_processed(&id).await? {
            tracing::info!(id = hex::encode(id), "already processed on-chain, recording");
            self.store.insert(id)?;
            return Ok(None);
        }

        let message = attestation.message()?;
        let local_sig = self.signer.sign_attestation(&attestation)?;
        let mut aggregator =
            SignatureAggregator::new(message, self.guardian_keys.clone(), self.threshold);
        let complete = aggregator.add(local_sig)?;
        tracing::info!(
            id = hex::encode(id),
            amount_sompi = attestation.amount_sompi,
            "attested deposit ({}/{})",
            if complete { self.threshold } else { 1 },
            self.threshold
        );

        if complete {
            return self.finalize(id, attestation, aggregator).await.map(Some);
        }
        self.pending.insert(
            id,
            PendingAttestation {
                attestation,
                aggregator,
                attempts: 0,
            },
        );
        Ok(None)
    }

    /// Feed a peer guardian's signature for a pending attestation. Mints as
    /// soon as the threshold is met. Returns the Solana tx signature if so.
    pub async fn add_guardian_signature(
        &mut self,
        attestation_id: [u8; 32],
        sig: GuardianSignature,
    ) -> Result<Option<String>, BridgeError> {
        let Some(entry) = self.pending.get_mut(&attestation_id) else {
            tracing::debug!(
                id = hex::encode(attestation_id),
                "signature for unknown/completed attestation, dropping"
            );
            return Ok(None);
        };
        let complete = entry.aggregator.add(sig)?;
        tracing::info!(
            id = hex::encode(attestation_id),
            "guardian signature accepted (threshold {})",
            if complete { "met" } else { "pending" }
        );
        if !complete {
            return Ok(None);
        }
        let entry = self.pending.remove(&attestation_id).expect("checked above");
        self.finalize(attestation_id, entry.attestation, entry.aggregator)
            .await
            .map(Some)
    }

    /// Number of attestations awaiting signatures or submit retries.
    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    /// Submit a fully-signed attestation and record it as processed.
    async fn finalize(
        &mut self,
        id: [u8; 32],
        attestation: DepositAttestation,
        aggregator: SignatureAggregator,
    ) -> Result<String, BridgeError> {
        match self
            .submitter
            .mint_wrapped(&attestation, &aggregator.signature_set())
            .await
        {
            Ok(sig) => {
                self.store.insert(id)?;
                tracing::info!(id = hex::encode(id), solana_sig = sig, "minted wKERX");
                Ok(sig)
            }
            Err(SubmitError::AlreadyProcessed) => {
                self.store.insert(id)?;
                tracing::info!(id = hex::encode(id), "mint raced another guardian, recorded");
                Ok(String::new())
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Retry submissions for threshold-complete attestations whose last
    /// attempt failed (e.g. transient Solana RPC errors).
    async fn retry_ready(&mut self) -> Result<(), BridgeError> {
        let ready: Vec<[u8; 32]> = self
            .pending
            .iter()
            .filter(|(_, p)| p.aggregator.is_complete())
            .map(|(id, _)| *id)
            .collect();
        for id in ready {
            let entry = self.pending.remove(&id).expect("collected above");
            let attestation = entry.attestation.clone();
            let sig_set = entry.aggregator.signature_set();
            match self.submitter.mint_wrapped(&attestation, &sig_set).await {
                Ok(sig) => {
                    self.store.insert(id)?;
                    tracing::info!(id = hex::encode(id), solana_sig = sig, "minted wKERX on retry");
                }
                Err(SubmitError::AlreadyProcessed) => {
                    self.store.insert(id)?;
                    tracing::info!(id = hex::encode(id), "mint raced another guardian, recorded");
                }
                Err(e) => {
                    let attempts = entry.attempts + 1;
                    tracing::warn!(id = hex::encode(id), attempts, ?e, "mint submit failed, will retry");
                    self.pending.insert(
                        id,
                        PendingAttestation {
                            attestation: entry.attestation,
                            aggregator: entry.aggregator,
                            attempts,
                        },
                    );
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::payload::BridgeOp;
    use ed25519_dalek::SigningKey;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    const SYSTEM_PROGRAM: &str = "11111111111111111111111111111111";

    fn guardian_keys(n: usize) -> Vec<SigningKey> {
        (0..n).map(|i| SigningKey::from_bytes(&[i as u8 + 1; 32])).collect()
    }

    fn pubkeys(keys: &[SigningKey]) -> Vec<[u8; 32]> {
        keys.iter().map(|k| k.verifying_key().to_bytes()).collect()
    }

    fn deposit(seed: u8, amount: u64) -> Deposit {
        Deposit {
            tx_id: [seed; 32],
            output_index: 0,
            amount_sompi: amount,
            confirmations: 20,
            op: BridgeOp::Deposit {
                solana_recipient: crate::payload::decode_solana_address(SYSTEM_PROGRAM).unwrap(),
            },
        }
    }

    struct VecWatcher {
        deposits: VecDeque<Deposit>,
    }

    #[async_trait::async_trait]
    impl KeryxWatcher for VecWatcher {
        async fn next_confirmed_deposit(&mut self) -> Result<Deposit, WatchError> {
            self.deposits
                .pop_front()
                .ok_or_else(|| WatchError::Connection("exhausted".into()))
        }
    }

    struct MockSubmitter {
        processed: Mutex<HashSet<[u8; 32]>>,
        mint_calls: Mutex<u32>,
    }

    impl MockSubmitter {
        fn new() -> Self {
            Self {
                processed: Mutex::new(HashSet::new()),
                mint_calls: Mutex::new(0),
            }
        }
        fn mint_count(&self) -> u32 {
            *self.mint_calls.lock().unwrap()
        }
    }

    #[async_trait::async_trait]
    impl SolanaSubmitter for MockSubmitter {
        async fn mint_wrapped(
            &self,
            attestation: &DepositAttestation,
            _sigs: &SignatureSet,
        ) -> Result<String, SubmitError> {
            *self.mint_calls.lock().unwrap() += 1;
            let id = attestation.attestation_id().unwrap();
            if !self.processed.lock().unwrap().insert(id) {
                return Err(SubmitError::AlreadyProcessed);
            }
            Ok(format!("sig-{}", hex::encode(id)))
        }
        async fn is_processed(&self, id: &[u8; 32]) -> Result<bool, SubmitError> {
            Ok(self.processed.lock().unwrap().contains(id))
        }
    }

    fn make_bridge(
        keys: &[SigningKey],
        threshold: u8,
    ) -> Bridge<VecWatcher, MockSubmitter, MemoryStore> {
        let signer = GuardianSigner::from_signing_key(0, keys[0].clone());
        Bridge::new(
            VecWatcher {
                deposits: VecDeque::new(),
            },
            MockSubmitter::new(),
            signer,
            pubkeys(keys),
            threshold,
            MemoryStore::default(),
        )
    }

    #[tokio::test]
    async fn single_guardian_mints_end_to_end() {
        let keys = guardian_keys(1);
        let mut bridge = make_bridge(&keys, 1);
        let sig = bridge.handle_deposit(deposit(1, 100)).await.unwrap();
        assert!(sig.unwrap().starts_with("sig-"));
        assert_eq!(bridge.submitter.mint_count(), 1);
        assert_eq!(bridge.pending_count(), 0);
    }

    #[tokio::test]
    async fn duplicate_deposit_is_not_minted_twice() {
        let keys = guardian_keys(1);
        let mut bridge = make_bridge(&keys, 1);
        bridge.handle_deposit(deposit(1, 100)).await.unwrap();
        let second = bridge.handle_deposit(deposit(1, 100)).await.unwrap();
        assert!(second.is_none());
        assert_eq!(bridge.submitter.mint_count(), 1);
    }

    #[tokio::test]
    async fn multi_guardian_waits_for_threshold_then_mints() {
        let keys = guardian_keys(3);
        let mut bridge = make_bridge(&keys, 2);
        // Local signature only: below threshold, parked as pending.
        assert!(bridge.handle_deposit(deposit(7, 500)).await.unwrap().is_none());
        assert_eq!(bridge.pending_count(), 1);
        assert_eq!(bridge.submitter.mint_count(), 0);

        // Peer signature completes the threshold.
        let att = deposit(7, 500).to_deposit_attestation().unwrap();
        let id = att.attestation_id().unwrap();
        let peer_sig = attestation::sign(&att, 1, &keys[1]).unwrap();
        let sig = bridge.add_guardian_signature(id, peer_sig).await.unwrap();
        assert!(sig.is_some());
        assert_eq!(bridge.submitter.mint_count(), 1);
        assert_eq!(bridge.pending_count(), 0);
    }

    #[tokio::test]
    async fn aggregator_rejects_duplicate_and_forged_signatures() {
        let keys = guardian_keys(3);
        let pubs = pubkeys(&keys);
        let att = deposit(9, 1).to_deposit_attestation().unwrap();
        let msg = att.message().unwrap();
        let mut agg = SignatureAggregator::new(msg, pubs, 2);

        let s0 = attestation::sign(&att, 0, &keys[0]).unwrap();
        assert!(!agg.add(s0.clone()).unwrap());
        assert!(agg.add(s0).is_err(), "duplicate guardian must be rejected");

        // Signature from a key outside the guardian set.
        let outsider = SigningKey::from_bytes(&[0xEE; 32]);
        let forged = attestation::sign(&att, 2, &outsider).unwrap();
        assert!(agg.add(forged).is_err());

        // Out-of-bounds index.
        let oob = attestation::sign(&att, 9, &keys[0]).unwrap();
        assert!(agg.add(oob).is_err());
    }

    #[tokio::test]
    async fn already_processed_on_chain_is_recorded_not_resubmitted() {
        let keys = guardian_keys(1);
        let mut bridge = make_bridge(&keys, 1);
        // Pre-mark the attestation as processed on-chain (as if another
        // guardian beat us to it before we restarted).
        let att = deposit(3, 42).to_deposit_attestation().unwrap();
        let id = att.attestation_id().unwrap();
        bridge.submitter.processed.lock().unwrap().insert(id);

        assert!(bridge.handle_deposit(deposit(3, 42)).await.unwrap().is_none());
        assert_eq!(bridge.submitter.mint_count(), 0);
        assert!(bridge.store.contains(&id));
    }

    #[tokio::test]
    async fn file_store_persists_across_reloads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.txt");
        let mut store = FileStore::load(&path).unwrap();
        store.insert([0xAB; 32]).unwrap();
        drop(store);

        let reloaded = FileStore::load(&path).unwrap();
        assert!(reloaded.contains(&[0xAB; 32]));
        assert!(!reloaded.contains(&[0xCD; 32]));
    }
}
