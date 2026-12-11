//! This guardian's signing identity.

use attestation::{sign, Attestation, GuardianSignature};
use ed25519_dalek::SigningKey;
use std::path::Path;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum KeyError {
    #[error("failed to read key file: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid key material: {0}")]
    Invalid(String),
}

pub struct GuardianSigner {
    pub index: u8,
    key: SigningKey,
}

impl GuardianSigner {
    /// Load a 32-byte ed25519 seed from a file (hex-encoded or raw bytes).
    pub fn load(index: u8, path: &Path) -> Result<Self, KeyError> {
        let raw = std::fs::read(path)?;
        let seed: [u8; 32] = match raw.len() {
            32 => raw.as_slice().try_into().unwrap(),
            64 => {
                // Hex-encoded 32 bytes.
                let text = std::str::from_utf8(&raw)
                    .map_err(|e| KeyError::Invalid(e.to_string()))?
                    .trim();
                let decoded = hex::decode(text).map_err(|e| KeyError::Invalid(e.to_string()))?;
                decoded
                    .as_slice()
                    .try_into()
                    .map_err(|_| KeyError::Invalid("hex key is not 32 bytes".into()))?
            }
            n => return Err(KeyError::Invalid(format!("unexpected key length {n}"))),
        };
        Ok(Self {
            index,
            key: SigningKey::from_bytes(&seed),
        })
    }

    /// Generate a fresh key (testnet / local dev).
    pub fn generate(index: u8) -> Self {
        let mut seed = [0u8; 32];
        use rand_core::{OsRng, RngCore};
        OsRng.fill_bytes(&mut seed);
        Self {
            index,
            key: SigningKey::from_bytes(&seed),
        }
    }

    /// Wrap an existing ed25519 signing key.
    pub fn from_signing_key(index: u8, key: SigningKey) -> Self {
        Self { index, key }
    }

    pub fn pubkey(&self) -> [u8; 32] {
        self.key.verifying_key().to_bytes()
    }

    pub fn sign_attestation<A: Attestation>(
        &self,
        attestation: &A,
    ) -> Result<GuardianSignature, attestation::AttestationError> {
        sign(attestation, self.index, &self.key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use attestation::{DepositAttestation, PROTOCOL_VERSION};

    #[test]
    fn generated_key_signs_verifiable_attestations() {
        let signer = GuardianSigner::generate(0);
        let d = DepositAttestation {
            version: PROTOCOL_VERSION,
            keryx_tx_id: [7; 32],
            output_index: 1,
            amount_sompi: 42,
            solana_recipient: [8; 32],
        };
        let sig = signer.sign_attestation(&d).unwrap();
        let msg = d.message().unwrap();
        let set = attestation::SignatureSet {
            signatures: vec![sig],
        };
        assert_eq!(
            set.verify_threshold(&msg, &[signer.pubkey()], 1).unwrap(),
            1
        );
    }

    #[test]
    fn loads_hex_key_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("g.key");
        std::fs::write(&path, hex::encode([9u8; 32])).unwrap();
        let signer = GuardianSigner::load(1, &path).unwrap();
        assert_eq!(signer.index, 1);
        // Round-trip: pubkey matches what ed25519-dalek derives from seed [9;32].
        let expected = SigningKey::from_bytes(&[9u8; 32]).verifying_key().to_bytes();
        assert_eq!(signer.pubkey(), expected);
    }
}
