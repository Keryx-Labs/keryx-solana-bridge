//! Submits guardian attestations to the Solana bridge program.
//!
//! The production implementation will use `solana-client` + the Anchor
//! client bindings generated from `programs/keryx-bridge`. Kept behind a
//! trait so the relayer core is testable without a devnet connection.

use attestation::{DepositAttestation, SignatureSet};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum SubmitError {
    #[error("solana rpc error: {0}")]
    Rpc(String),
    #[error("attestation already processed (replay)")]
    AlreadyProcessed,
}

#[async_trait::async_trait]
pub trait SolanaSubmitter: Send + Sync {
    /// Mint wKERX according to a fully-signed deposit attestation.
    /// Returns the Solana transaction signature (base58).
    async fn mint_wrapped(
        &self,
        attestation: &DepositAttestation,
        signatures: &SignatureSet,
    ) -> Result<String, SubmitError>;

    /// Check whether an attestation id was already processed on-chain
    /// (replay-protection PDA exists).
    async fn is_processed(&self, attestation_id: &[u8; 32]) -> Result<bool, SubmitError>;
}

/// Derives the replay-protection PDA address for an attestation id.
/// Seeds must match the Anchor program exactly:
/// `["processed", attestation_id]` under the program id.
pub fn processed_pda_seeds(attestation_id: &[u8; 32]) -> [&[u8]; 2] {
    [b"processed", attestation_id]
}

/// Dry-run submitter: logs the mint it *would* submit and reports success.
/// Used by `keryx-relayer run` until the Anchor client bindings are wired in.
pub struct LoggingSubmitter;

#[async_trait::async_trait]
impl SolanaSubmitter for LoggingSubmitter {
    async fn mint_wrapped(
        &self,
        attestation: &DepositAttestation,
        signatures: &SignatureSet,
    ) -> Result<String, SubmitError> {
        let id = attestation::Attestation::attestation_id(attestation)
            .map_err(|e| SubmitError::Rpc(e.to_string()))?;
        tracing::warn!(
            id = hex::encode(id),
            amount_sompi = attestation.amount_sompi,
            recipient = bs58::encode(attestation.solana_recipient).into_string(),
            sigs = signatures.signatures.len(),
            "DRY RUN: would submit mint_wrapped (production Anchor submitter not wired)"
        );
        Ok(format!("dry-run:{}", hex::encode(id)))
    }

    async fn is_processed(&self, _attestation_id: &[u8; 32]) -> Result<bool, SubmitError> {
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockSubmitter {
        processed: std::sync::Mutex<std::collections::HashSet<[u8; 32]>>,
    }

    #[async_trait::async_trait]
    impl SolanaSubmitter for MockSubmitter {
        async fn mint_wrapped(
            &self,
            attestation: &DepositAttestation,
            _sigs: &SignatureSet,
        ) -> Result<String, SubmitError> {
            let id = attestation::Attestation::attestation_id(attestation)
                .map_err(|e| SubmitError::Rpc(e.to_string()))?;
            let mut set = self.processed.lock().unwrap();
            if !set.insert(id) {
                return Err(SubmitError::AlreadyProcessed);
            }
            Ok("mock-signature".into())
        }

        async fn is_processed(&self, attestation_id: &[u8; 32]) -> Result<bool, SubmitError> {
            Ok(self.processed.lock().unwrap().contains(attestation_id))
        }
    }

    #[tokio::test]
    async fn replay_is_rejected() {
        let sub = MockSubmitter {
            processed: Default::default(),
        };
        let d = DepositAttestation {
            version: attestation::PROTOCOL_VERSION,
            keryx_tx_id: [1; 32],
            output_index: 0,
            amount_sompi: 100,
            solana_recipient: [2; 32],
        };
        let sigs = SignatureSet {
            signatures: vec![],
        };
        assert!(sub.mint_wrapped(&d, &sigs).await.is_ok());
        assert!(matches!(
            sub.mint_wrapped(&d, &sigs).await,
            Err(SubmitError::AlreadyProcessed)
        ));
        let id = attestation::Attestation::attestation_id(&d).unwrap();
        assert!(sub.is_processed(&id).await.unwrap());
    }
}
