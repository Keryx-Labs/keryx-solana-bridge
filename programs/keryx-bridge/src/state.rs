use anchor_lang::prelude::*;

/// Maximum guardians supported (keeps account size + CU bounded).
pub const MAX_GUARDIANS: usize = 16;
/// Bumped on any breaking change to the attestation wire format.
pub const PROTOCOL_VERSION: u8 = 1;
/// wKERX decimals, matching KERX's 8 decimal places (sompi).
pub const WKERX_DECIMALS: u8 = 8;
pub const MAX_KERYX_RECIPIENT_LEN: usize = 80;
pub const MAX_NFT_NAME_LEN: usize = 32;
pub const MAX_NFT_URI_LEN: usize = 200;

/// Domain separators — MUST match crates/attestation on the relayer side.
pub const DOMAIN_DEPOSIT: [u8; 32] = *b"keryx-bridge-deposit-v1\0\0\0\0\0\0\0\0\0";
pub const DOMAIN_NFT_DEPOSIT: [u8; 32] = *b"keryx-bridge-nftdep-v1\0\0\0\0\0\0\0\0\0\0";

#[account]
pub struct BridgeConfig {
    /// Admin allowed to rotate the guardian set (multisig in production).
    pub admin: Pubkey,
    /// The wKERX mint, authority = this config PDA.
    pub mint: Pubkey,
    /// Guardian ed25519 public keys, in canonical index order.
    pub guardians: Vec<[u8; 32]>,
    /// M-of-N threshold.
    pub threshold: u8,
    /// Total wKERX minted (minus burned) — auditability.
    pub supply_sompi: u64,
    pub bump: u8,
}

impl BridgeConfig {
    pub const SEED: &'static [u8] = b"config";

    pub fn space(guardian_count: usize) -> usize {
        8 + 32 + 32 + 4 + guardian_count * 32 + 1 + 8 + 1
    }
}

/// Replay-protection marker. Exists => attestation already processed.
#[account]
pub struct ProcessedAttestation {
    /// Blake2b-256 id of the attestation (from the relayer crate).
    pub attestation_id: [u8; 32],
    /// When it was processed.
    pub slot: u64,
    pub bump: u8,
}

impl ProcessedAttestation {
    pub const SEED: &'static [u8] = b"processed";
    pub const SPACE: usize = 8 + 32 + 8 + 1;
}

/// Emitted on burn so relayers pick up redemption requests.
#[event]
pub struct BurnEvent {
    pub burner: Pubkey,
    pub amount_sompi: u64,
    pub keryx_recipient: String,
    pub solana_tx_sig_hint: [u8; 8],
}
