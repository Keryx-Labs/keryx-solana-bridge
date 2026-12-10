//! Attestation message reconstruction and guardian signature verification.
//!
//! The message layout MUST be byte-identical to `crates/attestation`:
//! `domain(32) || version(1) || body...`

use crate::errors::BridgeError;
use crate::state::*;
use anchor_lang::prelude::*;
use anchor_lang::solana_program::sysvar::instructions::{
    load_current_index_checked, load_instruction_at_checked,
};

/// The native ed25519 signature verification program.
pub mod ed25519_program {
    anchor_lang::declare_id!("Ed25519SigVerify111111111111111111111111111");
}

/// One guardian signature passed in the instruction args.
#[derive(AnchorSerialize, AnchorDeserialize, Clone)]
pub struct GuardianSig {
    pub guardian_index: u8,
    pub signature: [u8; 64],
}

/// Build the canonical deposit attestation message.
/// body = keryx_tx_id(32) || output_index(4 LE) || amount_sompi(8 LE) || solana_recipient(32)
pub fn deposit_message(
    keryx_tx_id: &[u8; 32],
    output_index: u32,
    amount_sompi: u64,
    solana_recipient: &Pubkey,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(32 + 1 + 32 + 4 + 8 + 32);
    out.extend_from_slice(&DOMAIN_DEPOSIT);
    out.push(PROTOCOL_VERSION);
    out.extend_from_slice(keryx_tx_id);
    out.extend_from_slice(&output_index.to_le_bytes());
    out.extend_from_slice(&amount_sompi.to_le_bytes());
    out.extend_from_slice(solana_recipient.as_ref());
    out
}

/// body = keryx_tx_id(32) || output_index(4) || metadata_hash(32) ||
///        uri_len(2 LE) || uri || name_len(1) || name || solana_recipient(32)
pub fn nft_deposit_message(
    keryx_tx_id: &[u8; 32],
    output_index: u32,
    metadata_hash: &[u8; 32],
    metadata_uri: &str,
    name: &str,
    solana_recipient: &Pubkey,
) -> Result<Vec<u8>> {
    require!(name.len() <= MAX_NFT_NAME_LEN, BridgeError::NameTooLong);
    require!(metadata_uri.len() <= MAX_NFT_URI_LEN, BridgeError::UriTooLong);
    let mut out = Vec::with_capacity(32 + 1 + 32 + 4 + 32 + 2 + metadata_uri.len() + 1 + name.len() + 32);
    out.extend_from_slice(&DOMAIN_NFT_DEPOSIT);
    out.push(PROTOCOL_VERSION);
    out.extend_from_slice(keryx_tx_id);
    out.extend_from_slice(&output_index.to_le_bytes());
    out.extend_from_slice(metadata_hash);
    out.extend_from_slice(&(metadata_uri.len() as u16).to_le_bytes());
    out.extend_from_slice(metadata_uri.as_bytes());
    out.push(name.len() as u8);
    out.extend_from_slice(name.as_bytes());
    out.extend_from_slice(solana_recipient.as_ref());
    Ok(out)
}

/// Verify M-of-N guardian signatures over `message` using ed25519 signature
/// instructions that MUST precede the current instruction in this tx.
///
/// Pattern: the relayer packs one ed25519-program instruction per guardian
/// signature immediately before this program's instruction; here we walk the
/// preceding instructions and match them against the expected guardian keys
/// and message.
pub fn verify_guardian_signatures(
    instructions_sysvar: &AccountInfo,
    config: &BridgeConfig,
    message: &[u8],
    sigs: &[GuardianSig],
) -> Result<()> {
    let current_idx = load_current_index_checked(instructions_sysvar)?;
    require!(
        sigs.len() >= config.threshold as usize,
        BridgeError::BelowThreshold
    );
    // Each guardian signature must have its own ed25519 instruction placed
    // immediately before this program's instruction, in the same order as
    // `sigs`.
    let base = current_idx
        .checked_sub(sigs.len() as u16)
        .ok_or(BridgeError::MissingEd25519Instruction)?;

    let mut seen = [false; MAX_GUARDIANS];
    let mut valid: u8 = 0;

    for (i, gs) in sigs.iter().enumerate() {
        let idx = gs.guardian_index as usize;
        require!(
            idx < config.guardians.len(),
            BridgeError::GuardianIndexOutOfBounds
        );
        require!(!seen[idx], BridgeError::DuplicateGuardian);
        seen[idx] = true;

        let ix = load_instruction_at_checked((base + i as u16) as usize, instructions_sysvar)
            .map_err(|_| BridgeError::MissingEd25519Instruction)?;
        require!(
            ix.program_id == ed25519_program::ID,
            BridgeError::MissingEd25519Instruction
        );

        let expected_pubkey = &config.guardians[idx];
        check_ed25519_instruction(&ix.data, expected_pubkey, &gs.signature, message)?;

        valid += 1;
        if valid >= config.threshold {
            return Ok(());
        }
    }

    err!(BridgeError::BelowThreshold)
}

/// Parse and check a serialized ed25519-program instruction's data.
///
/// Layout (per Solana docs):
///   num_signatures: u8, padding: u8
///   signature_offset: u16, signature_instruction_index: u16
///   public_key_offset: u16, public_key_instruction_index: u16
///   message_data_offset: u16, message_data_size: u16
///   message_instruction_index: u16
///   [public_key(32), signature(64), message...]
fn check_ed25519_instruction(
    data: &[u8],
    expected_pubkey: &[u8; 32],
    expected_sig: &[u8; 64],
    expected_message: &[u8],
) -> Result<()> {
    require!(data.len() >= 16, BridgeError::MissingEd25519Instruction);
    let num_signatures = data[0];
    require!(num_signatures == 1, BridgeError::MissingEd25519Instruction);

    let sig_offset = u16::from_le_bytes([data[2], data[3]]) as usize;
    let sig_ix_idx = u16::from_le_bytes([data[4], data[5]]);
    let pk_offset = u16::from_le_bytes([data[6], data[7]]) as usize;
    let pk_ix_idx = u16::from_le_bytes([data[8], data[9]]);
    let msg_offset = u16::from_le_bytes([data[10], data[11]]) as usize;
    let msg_size = u16::from_le_bytes([data[12], data[13]]) as usize;
    let msg_ix_idx = u16::from_le_bytes([data[14], data[15]]);

    // All data must be inlined in the ed25519 instruction itself (u16::MAX).
    require!(
        sig_ix_idx == u16::MAX && pk_ix_idx == u16::MAX && msg_ix_idx == u16::MAX,
        BridgeError::MissingEd25519Instruction
    );
    require!(msg_size == expected_message.len(), BridgeError::MessageMismatch);

    let pk = data
        .get(pk_offset..pk_offset + 32)
        .ok_or(BridgeError::MissingEd25519Instruction)?;
    let sig = data
        .get(sig_offset..sig_offset + 64)
        .ok_or(BridgeError::MissingEd25519Instruction)?;
    let msg = data
        .get(msg_offset..msg_offset + msg_size)
        .ok_or(BridgeError::MissingEd25519Instruction)?;

    require!(pk == expected_pubkey, BridgeError::MissingEd25519Instruction);
    require!(sig == expected_sig, BridgeError::MissingEd25519Instruction);
    require!(msg == expected_message, BridgeError::MessageMismatch);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deposit_message_layout_matches_relayer() {
        let msg = deposit_message(
            &[0x11; 32],
            0,
            1_000_000_000,
            &Pubkey::new_from_array([0x22; 32]),
        );
        assert_eq!(&msg[..32], &DOMAIN_DEPOSIT);
        assert_eq!(msg[32], PROTOCOL_VERSION);
        assert_eq!(&msg[33..65], &[0x11; 32]);
        assert_eq!(&msg[65..69], &0u32.to_le_bytes());
        assert_eq!(&msg[69..77], &1_000_000_000u64.to_le_bytes());
        assert_eq!(&msg[77..109], &[0x22; 32]);
        assert_eq!(msg.len(), 109);
    }

    #[test]
    fn nft_message_layout() {
        let msg = nft_deposit_message(
            &[0x11; 32],
            2,
            &[0x33; 32],
            "ipfs://bafy",
            "Test NFT",
            &Pubkey::new_from_array([0x22; 32]),
        )
        .unwrap();
        assert_eq!(&msg[..32], &DOMAIN_NFT_DEPOSIT);
        let uri_len = u16::from_le_bytes([msg[101], msg[102]]) as usize;
        assert_eq!(uri_len, 11);
        assert_eq!(&msg[103..114], b"ipfs://bafy");
        assert_eq!(msg[114], 8u8); // "Test NFT".len()
    }
}
