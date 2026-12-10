//! Canonical bridge attestation format.
//!
//! Guardians sign attestations attesting that an event happened on one chain
//! and should be acted upon on the other. The Solana program verifies
//! M-of-N ed25519 signatures over the canonical byte encoding produced here.
//!
//! IMPORTANT: this encoding must stay byte-for-byte identical to the one in
//! `programs/keryx-bridge` (Solana side). Any change is a breaking protocol
//! change and must bump `PROTOCOL_VERSION`.

use blake2::{Blake2b512, Digest};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Bumped on any breaking change to the attestation wire format.
pub const PROTOCOL_VERSION: u8 = 1;

/// Domain separator so bridge signatures can never be replayed as any other
/// kind of ed25519 signature (Keryx tx sigs, Solana tx sigs, etc.).
pub const DOMAIN_DEPOSIT: &[u8; 32] = b"keryx-bridge-deposit-v1\0\0\0\0\0\0\0\0\0";
pub const DOMAIN_REDEMPTION: &[u8; 32] = b"keryx-bridge-redeem-v1\0\0\0\0\0\0\0\0\0\0";
pub const DOMAIN_NFT_DEPOSIT: &[u8; 32] = b"keryx-bridge-nftdep-v1\0\0\0\0\0\0\0\0\0\0";
pub const DOMAIN_NFT_REDEMPTION: &[u8; 32] = b"keryx-bridge-nftred-v1\0\0\0\0\0\0\0\0\0\0";

/// Claim that KERX was locked on Keryx and wKERX should be minted on Solana.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DepositAttestation {
    pub version: u8,
    /// Keryx transaction id of the deposit (32 bytes).
    pub keryx_tx_id: [u8; 32],
    /// Index of the locked output within the deposit transaction.
    pub output_index: u32,
    /// Amount in sompi (1 KERX = 10^8 sompi).
    pub amount_sompi: u64,
    /// Solana recipient public key (32 bytes).
    pub solana_recipient: [u8; 32],
}

/// Claim that wKERX was burned on Solana and KERX should be released.
#[serde_with::serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedemptionAttestation {
    pub version: u8,
    /// Solana signature of the burn transaction (64 bytes).
    #[serde_as(as = "[_; 64]")]
    pub solana_tx_sig: [u8; 64],
    pub amount_sompi: u64,
    /// Keryx address the funds should be released to (raw payload bytes).
    pub keryx_recipient: Vec<u8>,
}

/// Claim that a Keryx inscription (NFT) was locked; mint a Metaplex NFT.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NftDepositAttestation {
    pub version: u8,
    /// Inscription id = (tx_id, output_index) of the minting transaction.
    pub keryx_tx_id: [u8; 32],
    pub output_index: u32,
    /// Blake2b-256 hash of the metadata (usually an IPFS/Arweave CID).
    pub metadata_hash: [u8; 32],
    /// Metadata URI (max ~200 bytes; usually ipfs://CID).
    pub metadata_uri: String,
    /// UTF-8 NFT name (max 32 bytes per Metaplex limits).
    pub name: String,
    /// Solana recipient public key.
    pub solana_recipient: [u8; 32],
}

/// Claim that a bridged Metaplex NFT was escrowed/burned on Solana and the
/// underlying Keryx inscription should be released.
#[serde_with::serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NftRedemptionAttestation {
    pub version: u8,
    /// Original inscription id (the locked Keryx UTXO).
    pub keryx_tx_id: [u8; 32],
    pub output_index: u32,
    /// Solana signature of the burn/escrow transaction.
    #[serde_as(as = "[_; 64]")]
    pub solana_tx_sig: [u8; 64],
    /// Keryx address receiving the inscription.
    pub keryx_recipient: Vec<u8>,
}

#[derive(Debug, Error)]
pub enum AttestationError {
    #[error("unsupported protocol version {0}")]
    UnsupportedVersion(u8),
    #[error("invalid signature: {0}")]
    InvalidSignature(String),
    #[error("field too long: {0}")]
    FieldTooLong(&'static str),
}

pub trait Attestation {
    fn domain(&self) -> &'static [u8; 32];
    fn version(&self) -> u8;
    /// Serialize the attestation body (without domain) in canonical form.
    fn encode_body(&self, out: &mut Vec<u8>);

    /// Canonical message that guardians sign: domain || body.
    fn message(&self) -> Result<Vec<u8>, AttestationError> {
        if self.version() != PROTOCOL_VERSION {
            return Err(AttestationError::UnsupportedVersion(self.version()));
        }
        let mut out = Vec::with_capacity(128);
        out.extend_from_slice(self.domain());
        self.encode_body(&mut out);
        Ok(out)
    }

    /// Stable identifier for replay protection / dedup.
    fn attestation_id(&self) -> Result<[u8; 32], AttestationError> {
        let msg = self.message()?;
        let mut hasher = Blake2b512::new();
        hasher.update(&msg);
        let digest = hasher.finalize();
        let mut id = [0u8; 32];
        id.copy_from_slice(&digest[..32]);
        Ok(id)
    }
}

impl Attestation for DepositAttestation {
    fn domain(&self) -> &'static [u8; 32] {
        DOMAIN_DEPOSIT
    }
    fn version(&self) -> u8 {
        self.version
    }
    fn encode_body(&self, out: &mut Vec<u8>) {
        out.push(self.version);
        out.extend_from_slice(&self.keryx_tx_id);
        out.extend_from_slice(&self.output_index.to_le_bytes());
        out.extend_from_slice(&self.amount_sompi.to_le_bytes());
        out.extend_from_slice(&self.solana_recipient);
    }
}

impl Attestation for RedemptionAttestation {
    fn domain(&self) -> &'static [u8; 32] {
        DOMAIN_REDEMPTION
    }
    fn version(&self) -> u8 {
        self.version
    }
    fn encode_body(&self, out: &mut Vec<u8>) {
        out.push(self.version);
        out.extend_from_slice(&self.solana_tx_sig);
        out.extend_from_slice(&self.amount_sompi.to_le_bytes());
        out.extend_from_slice(&(self.keryx_recipient.len() as u16).to_le_bytes());
        out.extend_from_slice(&self.keryx_recipient);
    }
}

impl Attestation for NftDepositAttestation {
    fn domain(&self) -> &'static [u8; 32] {
        DOMAIN_NFT_DEPOSIT
    }
    fn version(&self) -> u8 {
        self.version
    }
    fn encode_body(&self, out: &mut Vec<u8>) {
        out.push(self.version);
        out.extend_from_slice(&self.keryx_tx_id);
        out.extend_from_slice(&self.output_index.to_le_bytes());
        out.extend_from_slice(&self.metadata_hash);
        out.extend_from_slice(&(self.metadata_uri.len() as u16).to_le_bytes());
        out.extend_from_slice(self.metadata_uri.as_bytes());
        out.extend_from_slice(&(self.name.len() as u8).to_le_bytes());
        out.extend_from_slice(self.name.as_bytes());
        out.extend_from_slice(&self.solana_recipient);
    }
}

impl Attestation for NftRedemptionAttestation {
    fn domain(&self) -> &'static [u8; 32] {
        DOMAIN_NFT_REDEMPTION
    }
    fn version(&self) -> u8 {
        self.version
    }
    fn encode_body(&self, out: &mut Vec<u8>) {
        out.push(self.version);
        out.extend_from_slice(&self.keryx_tx_id);
        out.extend_from_slice(&self.output_index.to_le_bytes());
        out.extend_from_slice(&self.solana_tx_sig);
        out.extend_from_slice(&(self.keryx_recipient.len() as u16).to_le_bytes());
        out.extend_from_slice(&self.keryx_recipient);
    }
}

/// One guardian's signature over an attestation message.
#[serde_with::serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardianSignature {
    /// Index into the guardian set configured in the Solana program.
    pub guardian_index: u8,
    #[serde_as(as = "[_; 64]")]
    pub signature: [u8; 64],
}

/// A bundle of guardian signatures over a single attestation message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignatureSet {
    pub signatures: Vec<GuardianSignature>,
}

impl SignatureSet {
    /// Verify that at least `threshold` distinct guardians from `guardian_keys`
    /// signed `message`. Guardian indices must be in-bounds and unique.
    pub fn verify_threshold(
        &self,
        message: &[u8],
        guardian_keys: &[[u8; 32]],
        threshold: u8,
    ) -> Result<u8, AttestationError> {
        let mut seen = [false; 64];
        let mut valid: u8 = 0;
        for gs in &self.signatures {
            let idx = gs.guardian_index as usize;
            let key_bytes = guardian_keys
                .get(idx)
                .ok_or_else(|| AttestationError::InvalidSignature("guardian index out of bounds".into()))?;
            if idx >= seen.len() || seen[idx] {
                return Err(AttestationError::InvalidSignature("duplicate guardian".into()));
            }
            seen[idx] = true;
            let key = VerifyingKey::from_bytes(key_bytes)
                .map_err(|e| AttestationError::InvalidSignature(e.to_string()))?;
            let sig = Signature::from_bytes(&gs.signature);
            key.verify(message, &sig)
                .map_err(|e| AttestationError::InvalidSignature(e.to_string()))?;
            valid += 1;
            if valid >= threshold {
                return Ok(valid);
            }
        }
        Err(AttestationError::InvalidSignature(format!(
            "only {valid} valid signatures, threshold is {threshold}"
        )))
    }
}

/// Sign an attestation as guardian `guardian_index`.
pub fn sign<A: Attestation>(
    attestation: &A,
    guardian_index: u8,
    signing_key: &SigningKey,
) -> Result<GuardianSignature, AttestationError> {
    let msg = attestation.message()?;
    let sig = signing_key.sign(&msg);
    Ok(GuardianSignature {
        guardian_index,
        signature: sig.to_bytes(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_deposit() -> DepositAttestation {
        DepositAttestation {
            version: PROTOCOL_VERSION,
            keryx_tx_id: [0x11; 32],
            output_index: 0,
            amount_sompi: 1_000_000_000,
            solana_recipient: [0x22; 32],
        }
    }

    fn guardian_keys(n: usize) -> Vec<SigningKey> {
        (0..n)
            .map(|i| SigningKey::from_bytes(&[i as u8 + 1; 32]))
            .collect()
    }

    #[test]
    fn message_is_deterministic() {
        let d = sample_deposit();
        assert_eq!(d.message().unwrap(), d.message().unwrap());
        assert!(d.message().unwrap().starts_with(DOMAIN_DEPOSIT));
    }

    #[test]
    fn id_differs_between_domains() {
        let d = sample_deposit();
        let r = RedemptionAttestation {
            version: PROTOCOL_VERSION,
            solana_tx_sig: [0x33; 64],
            amount_sompi: 1_000_000_000,
            keryx_recipient: b"keryxtest:qq...".to_vec(),
        };
        assert_ne!(d.attestation_id().unwrap(), r.attestation_id().unwrap());
    }

    #[test]
    fn threshold_verification_succeeds_with_m_of_n() {
        let keys = guardian_keys(5);
        let pub_keys: Vec<[u8; 32]> = keys.iter().map(|k| k.verifying_key().to_bytes()).collect();
        let d = sample_deposit();
        let msg = d.message().unwrap();
        let set = SignatureSet {
            signatures: vec![
                sign(&d, 0, &keys[0]).unwrap(),
                sign(&d, 2, &keys[2]).unwrap(),
                sign(&d, 4, &keys[4]).unwrap(),
            ],
        };
        assert_eq!(set.verify_threshold(&msg, &pub_keys, 3).unwrap(), 3);
    }

    #[test]
    fn threshold_verification_rejects_below_threshold() {
        let keys = guardian_keys(5);
        let pub_keys: Vec<[u8; 32]> = keys.iter().map(|k| k.verifying_key().to_bytes()).collect();
        let d = sample_deposit();
        let msg = d.message().unwrap();
        let set = SignatureSet {
            signatures: vec![sign(&d, 0, &keys[0]).unwrap(), sign(&d, 1, &keys[1]).unwrap()],
        };
        assert!(set.verify_threshold(&msg, &pub_keys, 3).is_err());
    }

    #[test]
    fn duplicate_guardian_rejected() {
        let keys = guardian_keys(3);
        let pub_keys: Vec<[u8; 32]> = keys.iter().map(|k| k.verifying_key().to_bytes()).collect();
        let d = sample_deposit();
        let msg = d.message().unwrap();
        let set = SignatureSet {
            signatures: vec![sign(&d, 0, &keys[0]).unwrap(), sign(&d, 0, &keys[0]).unwrap()],
        };
        assert!(set.verify_threshold(&msg, &pub_keys, 2).is_err());
    }

    #[test]
    fn wrong_version_rejected() {
        let mut d = sample_deposit();
        d.version = 99;
        assert!(matches!(
            d.message(),
            Err(AttestationError::UnsupportedVersion(99))
        ));
    }

    #[test]
    fn tampered_message_fails_verification() {
        let keys = guardian_keys(3);
        let pub_keys: Vec<[u8; 32]> = keys.iter().map(|k| k.verifying_key().to_bytes()).collect();
        let d = sample_deposit();
        let mut msg = d.message().unwrap();
        let set = SignatureSet {
            signatures: vec![sign(&d, 0, &keys[0]).unwrap()],
        };
        // Tamper with the amount inside the message.
        let n = msg.len();
        msg[n - 32 - 8] ^= 0xFF;
        assert!(set.verify_threshold(&msg, &pub_keys, 1).is_err());
    }
}
