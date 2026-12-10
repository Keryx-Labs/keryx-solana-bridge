//! Production Solana client: submits guardian attestations to the deployed
//! keryx-bridge Anchor program.
//!
//! Instructions are built by hand against the program's ABI (discriminators +
//! borsh layout in `programs/keryx-bridge`), so this module MUST be kept in
//! sync with the on-chain program — the golden-vector tests on both sides pin
//! the attestation message, and `main.rs dev-mint` verifies the full path
//! against devnet.
//!
//! Transaction layout for a mint (order matters — the program introspects the
//! instructions sysvar and requires the ed25519 verifies to sit immediately
//! before `mint_wrapped`, in the same order as the signature args):
//!
//! ```text
//! [0]      compute budget: set_compute_unit_limit
//! [1]      compute budget: set_compute_unit_price
//! [2..N]   one ed25519-program verify per guardian signature
//! [N+1]    mint_wrapped
//! ```

use attestation::{Attestation, DepositAttestation, SignatureSet};
use sha2::{Digest, Sha256};
use solana_rpc_client::nonblocking::rpc_client::RpcClient;
use solana_rpc_client_api::client_error::Error as RpcError;
use solana_commitment_config::CommitmentConfig;
use solana_compute_budget_interface::ComputeBudgetInstruction;
use solana_sdk::{
    instruction::{AccountMeta, Instruction},
    pubkey::Pubkey,
    signature::{Keypair, Signature},
    signer::Signer,
    transaction::Transaction,
};
use thiserror::Error;

/// Ed25519 signature verification program (native).
pub const ED25519_PROGRAM_ID: Pubkey =
    solana_sdk::pubkey!("Ed25519SigVerify111111111111111111111111111");

/// SPL Token program.
pub const TOKEN_PROGRAM_ID: Pubkey =
    solana_sdk::pubkey!("TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA");

/// SPL Associated Token Account program.
pub const ATA_PROGRAM_ID: Pubkey =
    solana_sdk::pubkey!("ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL");

/// System program.
pub const SYSTEM_PROGRAM_ID: Pubkey =
    solana_sdk::pubkey!("11111111111111111111111111111111");

const CONFIG_SEED: &[u8] = b"config";
const MINT_SEED: &[u8] = b"mint";
const PROCESSED_SEED: &[u8] = b"processed";

/// Conservative CU headroom for mint_wrapped + N ed25519 verifies.
const MINT_COMPUTE_UNITS: u32 = 400_000;

#[derive(Debug, Error)]
pub enum ClientError {
    #[error("solana rpc error: {0}")]
    Rpc(String),
    #[error("invalid program id: {0}")]
    InvalidProgramId(String),
    #[error("invalid guardian pubkey: {0}")]
    InvalidGuardianKey(String),
    #[error("invalid fee payer keypair: {0}")]
    InvalidKeypair(String),
    #[error("attestation error: {0}")]
    Attestation(#[from] attestation::AttestationError),
}

/// Client for the deployed keryx-bridge program.
pub struct BridgeClient {
    rpc: RpcClient,
    program_id: Pubkey,
    priority_fee_micro_lamports: u64,
}

impl BridgeClient {
    pub fn new(rpc_url: &str, program_id: &str, priority_fee_micro_lamports: u64) -> Result<Self, ClientError> {
        let program_id: Pubkey = program_id
            .parse()
            .map_err(|_| ClientError::InvalidProgramId(program_id.into()))?;
        Ok(Self {
            rpc: RpcClient::new_with_commitment(
                rpc_url.to_string(),
                CommitmentConfig::confirmed(),
            ),
            program_id,
            priority_fee_micro_lamports,
        })
    }

    pub fn program_id(&self) -> Pubkey {
        self.program_id
    }

    /// Config PDA: `["config"]`.
    pub fn config_pda(&self) -> (Pubkey, u8) {
        Pubkey::find_program_address(&[CONFIG_SEED], &self.program_id)
    }

    /// wKERX mint PDA: `["mint"]`.
    pub fn mint_pda(&self) -> (Pubkey, u8) {
        Pubkey::find_program_address(&[MINT_SEED], &self.program_id)
    }

    /// Replay-protection PDA: `["processed", attestation_id]`.
    pub fn processed_pda(&self, attestation_id: &[u8; 32]) -> (Pubkey, u8) {
        Pubkey::find_program_address(&[PROCESSED_SEED, attestation_id], &self.program_id)
    }

    /// True if the replay-protection PDA for `attestation_id` exists.
    pub async fn is_processed(&self, attestation_id: &[u8; 32]) -> Result<bool, RpcError> {
        let (pda, _) = self.processed_pda(attestation_id);
        match self.rpc.get_account(&pda).await {
            Ok(_) => Ok(true),
            Err(e) => {
                if e.to_string().contains("AccountNotFound") {
                    Ok(false)
                } else {
                    Err(e)
                }
            }
        }
    }

    /// Fetch the on-chain guardian set + threshold from the config PDA.
    /// Layout: disc(8) || admin(32) || mint(32) || guardians(vec<[u8;32]>) || threshold(1) || ...
    pub async fn fetch_config(&self) -> Result<(Vec<[u8; 32]>, u8), ClientError> {
        let (pda, _) = self.config_pda();
        let account = self
            .rpc
            .get_account(&pda)
            .await
            .map_err(|e| ClientError::Rpc(e.to_string()))?;
        let data = &account.data;
        if data.len() < 8 + 32 + 32 + 4 + 1 {
            return Err(ClientError::Rpc("config account too small".into()));
        }
        let mut off = 8 + 32 + 32;
        let n = u32::from_le_bytes(data[off..off + 4].try_into().unwrap()) as usize;
        off += 4;
        if data.len() < off + n * 32 + 1 {
            return Err(ClientError::Rpc("config account truncated guardians".into()));
        }
        let mut guardians = Vec::with_capacity(n);
        for i in 0..n {
            let mut pk = [0u8; 32];
            pk.copy_from_slice(&data[off + i * 32..off + (i + 1) * 32]);
            guardians.push(pk);
        }
        let threshold = data[off + n * 32];
        Ok((guardians, threshold))
    }

    /// `initialize(guardians, threshold)` — creates the config PDA and the
    /// wKERX mint. `admin` signs and pays; it becomes the config admin.
    pub async fn initialize(
        &self,
        admin: &Keypair,
        guardians: &[[u8; 32]],
        threshold: u8,
    ) -> Result<Signature, ClientError> {
        let mut data = anchor_discriminator("initialize").to_vec();
        // Vec<[u8;32]> then u8.
        data.extend_from_slice(&(guardians.len() as u32).to_le_bytes());
        for g in guardians {
            data.extend_from_slice(g);
        }
        data.push(threshold);

        let (config, _) = self.config_pda();
        let (mint, _) = self.mint_pda();
        let ix = Instruction {
            program_id: self.program_id,
            accounts: vec![
                AccountMeta::new(admin.pubkey(), true),
                AccountMeta::new(config, false),
                AccountMeta::new(mint, false),
                AccountMeta::new_readonly(TOKEN_PROGRAM_ID, false),
                AccountMeta::new_readonly(SYSTEM_PROGRAM_ID, false),
            ],
            data,
        };
        self.send(admin, vec![ix]).await
    }

    /// Build (but do not send) the full mint transaction instructions:
    /// budget + one ed25519 verify per guardian signature + `mint_wrapped`.
    pub fn mint_instructions(
        &self,
        payer: &Pubkey,
        attestation: &DepositAttestation,
        signatures: &SignatureSet,
        guardian_keys: &[[u8; 32]],
    ) -> Result<Vec<Instruction>, ClientError> {
        let message = attestation.message()?;
        let attestation_id = attestation.attestation_id()?;
        let recipient = Pubkey::new_from_array(attestation.solana_recipient);
        let (config, _) = self.config_pda();
        let (mint, _) = self.mint_pda();
        let (processed, _) = self.processed_pda(&attestation_id);
        let recipient_ata = associated_token_address(&recipient, &mint);

        let mut ixs = vec![
            ComputeBudgetInstruction::set_compute_unit_limit(MINT_COMPUTE_UNITS),
            ComputeBudgetInstruction::set_compute_unit_price(self.priority_fee_micro_lamports),
        ];
        for gs in &signatures.signatures {
            let pk = guardian_keys.get(gs.guardian_index as usize).ok_or_else(|| {
                ClientError::InvalidGuardianKey(format!(
                    "guardian index {} out of bounds",
                    gs.guardian_index
                ))
            })?;
            ixs.push(ed25519_verify_instruction(pk, &gs.signature, &message));
        }
        ixs.push(Instruction {
            program_id: self.program_id,
            accounts: vec![
                AccountMeta::new(*payer, true),
                AccountMeta::new_readonly(config, false),
                AccountMeta::new(mint, false),
                AccountMeta::new_readonly(recipient, false),
                AccountMeta::new(recipient_ata, false),
                AccountMeta::new(processed, false),
                AccountMeta::new_readonly(solana_sdk::sysvar::instructions::ID, false),
                AccountMeta::new_readonly(TOKEN_PROGRAM_ID, false),
                AccountMeta::new_readonly(ATA_PROGRAM_ID, false),
                AccountMeta::new_readonly(SYSTEM_PROGRAM_ID, false),
            ],
            data: mint_wrapped_data(attestation, &attestation_id, signatures)?,
        });
        Ok(ixs)
    }

    /// Submit a fully-signed mint. Returns the transaction signature.
    pub async fn mint_wrapped(
        &self,
        payer: &Keypair,
        attestation: &DepositAttestation,
        signatures: &SignatureSet,
        guardian_keys: &[[u8; 32]],
    ) -> Result<Signature, ClientError> {
        let ixs = self.mint_instructions(&payer.pubkey(), attestation, signatures, guardian_keys)?;
        self.send(payer, ixs).await
    }

    async fn send(&self, payer: &Keypair, ixs: Vec<Instruction>) -> Result<Signature, ClientError> {
        let blockhash = self
            .rpc
            .get_latest_blockhash()
            .await
            .map_err(|e| ClientError::Rpc(e.to_string()))?;
        let tx = Transaction::new_signed_with_payer(
            &ixs,
            Some(&payer.pubkey()),
            &[payer],
            blockhash,
        );
        self.rpc
            .send_and_confirm_transaction(&tx)
            .await
            .map_err(|e| ClientError::Rpc(e.to_string()))
    }
}

/// Derive the associated token account for `owner` + `mint`
/// (seeds: owner || token-program || mint under the ATA program).
pub fn associated_token_address(owner: &Pubkey, mint: &Pubkey) -> Pubkey {
    Pubkey::find_program_address(
        &[owner.as_ref(), TOKEN_PROGRAM_ID.as_ref(), mint.as_ref()],
        &ATA_PROGRAM_ID,
    )
    .0
}

/// Anchor instruction discriminator: sha256("global:<name>")[..8].
fn anchor_discriminator(name: &str) -> [u8; 8] {
    let hash = Sha256::digest(format!("global:{name}").as_bytes());
    let mut out = [0u8; 8];
    out.copy_from_slice(&hash[..8]);
    out
}

/// Serialize `mint_wrapped` args (must match `MintWrappedArgs` borsh layout).
fn mint_wrapped_data(
    attestation: &DepositAttestation,
    attestation_id: &[u8; 32],
    signatures: &SignatureSet,
) -> Result<Vec<u8>, ClientError> {
    let mut data = anchor_discriminator("mint_wrapped").to_vec();
    data.extend_from_slice(&attestation.keryx_tx_id);
    data.extend_from_slice(&attestation.output_index.to_le_bytes());
    data.extend_from_slice(&attestation.amount_sompi.to_le_bytes());
    data.extend_from_slice(attestation_id);
    data.extend_from_slice(&(signatures.signatures.len() as u32).to_le_bytes());
    for gs in &signatures.signatures {
        data.push(gs.guardian_index);
        data.extend_from_slice(&gs.signature);
    }
    Ok(data)
}

/// Build an ed25519-program verify instruction with all data inlined
/// (instruction index = 0xFFFF), matching the parser in `verify.rs`.
fn ed25519_verify_instruction(pubkey: &[u8; 32], signature: &[u8; 64], message: &[u8]) -> Instruction {
    let pk_offset = 16usize;
    let sig_offset = pk_offset + 32;
    let msg_offset = sig_offset + 64;
    let mut data = Vec::with_capacity(msg_offset + message.len());
    data.push(1u8); // num_signatures
    data.push(0u8); // padding
    data.extend_from_slice(&(sig_offset as u16).to_le_bytes());
    data.extend_from_slice(&u16::MAX.to_le_bytes());
    data.extend_from_slice(&(pk_offset as u16).to_le_bytes());
    data.extend_from_slice(&u16::MAX.to_le_bytes());
    data.extend_from_slice(&(msg_offset as u16).to_le_bytes());
    data.extend_from_slice(&(message.len() as u16).to_le_bytes());
    data.extend_from_slice(&u16::MAX.to_le_bytes());
    data.extend_from_slice(pubkey);
    data.extend_from_slice(signature);
    data.extend_from_slice(message);
    Instruction {
        program_id: ED25519_PROGRAM_ID,
        accounts: vec![],
        data,
    }
}

/// Parse a fee-payer keypair from the config's base58 string (64-byte secret).
pub fn keypair_from_base58(s: &str) -> Result<Keypair, ClientError> {
    Keypair::try_from_base58_string(s.trim()).map_err(|e| ClientError::InvalidKeypair(e.to_string()))
}

/// Production [`SolanaSubmitter`]: relays attestations to the deployed
/// keryx-bridge program, paying fees with `payer`.
pub struct AnchorSubmitter {
    client: BridgeClient,
    payer: Keypair,
    guardian_keys: Vec<[u8; 32]>,
}

impl AnchorSubmitter {
    pub fn new(client: BridgeClient, payer: Keypair, guardian_keys: Vec<[u8; 32]>) -> Self {
        Self {
            client,
            payer,
            guardian_keys,
        }
    }

    pub fn client(&self) -> &BridgeClient {
        &self.client
    }
}

#[async_trait::async_trait]
impl crate::solana::SolanaSubmitter for AnchorSubmitter {
    async fn mint_wrapped(
        &self,
        attestation: &DepositAttestation,
        signatures: &SignatureSet,
    ) -> Result<String, crate::solana::SubmitError> {
        use crate::solana::SubmitError;
        let id = attestation
            .attestation_id()
            .map_err(|e| SubmitError::Rpc(e.to_string()))?;
        match self.client.is_processed(&id).await {
            Ok(true) => return Err(SubmitError::AlreadyProcessed),
            Ok(false) => {}
            Err(e) => return Err(SubmitError::Rpc(e.to_string())),
        }
        self.client
            .mint_wrapped(&self.payer, attestation, signatures, &self.guardian_keys)
            .await
            .map(|sig| sig.to_string())
            .map_err(|e| match e {
                // Lost the race with another guardian's identical mint.
                ClientError::Rpc(msg) if msg.contains("already in use") => {
                    SubmitError::AlreadyProcessed
                }
                other => SubmitError::Rpc(other.to_string()),
            })
    }

    async fn is_processed(&self, attestation_id: &[u8; 32]) -> Result<bool, crate::solana::SubmitError> {
        self.client
            .is_processed(attestation_id)
            .await
            .map_err(|e| crate::solana::SubmitError::Rpc(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use attestation::{GuardianSignature, PROTOCOL_VERSION};

    #[test]
    fn discriminator_matches_anchor_convention() {
        // Independently computed: sha256("global:initialize")[..8].
        assert_eq!(
            anchor_discriminator("initialize"),
            [175, 175, 109, 31, 13, 152, 155, 237]
        );
    }

    #[test]
    fn ed25519_instruction_layout_matches_program_parser() {
        let pk = [1u8; 32];
        let sig = [2u8; 64];
        let msg = b"keryx-bridge-deposit-v1\0\0\0\0\0\0\0\0\0test";
        let ix = ed25519_verify_instruction(&pk, &sig, msg);
        assert_eq!(ix.program_id, ED25519_PROGRAM_ID);
        let d = &ix.data;
        assert_eq!(d[0], 1);
        // All offsets inlined.
        for pair in [4, 8, 14] {
            assert_eq!(&d[pair..pair + 2], &u16::MAX.to_le_bytes());
        }
        let pk_off = u16::from_le_bytes([d[6], d[7]]) as usize;
        let sig_off = u16::from_le_bytes([d[2], d[3]]) as usize;
        let msg_off = u16::from_le_bytes([d[10], d[11]]) as usize;
        let msg_len = u16::from_le_bytes([d[12], d[13]]) as usize;
        assert_eq!(&d[pk_off..pk_off + 32], &pk);
        assert_eq!(&d[sig_off..sig_off + 64], &sig);
        assert_eq!(&d[msg_off..msg_off + msg_len], msg.as_slice());
    }

    #[test]
    fn mint_wrapped_data_matches_borsh_layout() {
        let att = DepositAttestation {
            version: PROTOCOL_VERSION,
            keryx_tx_id: [7; 32],
            output_index: 3,
            amount_sompi: 42,
            solana_recipient: [8; 32],
        };
        let id = att.attestation_id().unwrap();
        let sigs = SignatureSet {
            signatures: vec![
                GuardianSignature {
                    guardian_index: 0,
                    signature: [9; 64],
                },
                GuardianSignature {
                    guardian_index: 2,
                    signature: [10; 64],
                },
            ],
        };
        let data = mint_wrapped_data(&att, &id, &sigs).unwrap();
        let mut off = 8;
        assert_eq!(&data[off..off + 32], &[7; 32]);
        off += 32;
        assert_eq!(&data[off..off + 4], &3u32.to_le_bytes());
        off += 4;
        assert_eq!(&data[off..off + 8], &42u64.to_le_bytes());
        off += 8;
        assert_eq!(&data[off..off + 32], &id);
        off += 32;
        assert_eq!(&data[off..off + 4], &2u32.to_le_bytes());
        off += 4;
        assert_eq!(data[off], 0);
        assert_eq!(&data[off + 1..off + 65], &[9; 64]);
        off += 65;
        assert_eq!(data[off], 2);
        assert_eq!(&data[off + 1..off + 65], &[10; 64]);
        assert_eq!(data.len(), off + 65);
    }

    #[test]
    fn keypair_from_base58_roundtrip() {
        let kp = Keypair::new();
        let parsed = keypair_from_base58(&kp.to_base58_string()).unwrap();
        assert_eq!(parsed.pubkey(), kp.pubkey());
        assert!(keypair_from_base58("not-base58!!!").is_err());
    }
}
