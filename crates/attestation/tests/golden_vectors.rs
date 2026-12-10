//! Cross-side encoding golden tests.
//!
//! These vectors pin the canonical attestation encoding so the Rust relayer
//! (crates/attestation) and the Solana program (programs/keryx-bridge) stay
//! byte-identical. The same vectors are asserted in verify.rs on the Solana
//! side — if you change one, change both.

use attestation::{Attestation, DepositAttestation, NftDepositAttestation, PROTOCOL_VERSION};

#[test]
fn deposit_message_golden() {
    let d = DepositAttestation {
        version: PROTOCOL_VERSION,
        keryx_tx_id: [0x11; 32],
        output_index: 0,
        amount_sompi: 1_000_000_000,
        solana_recipient: [0x22; 32],
    };
    let msg = d.message().unwrap();

    assert_eq!(&msg[..32], b"keryx-bridge-deposit-v1\0\0\0\0\0\0\0\0\0");
    assert_eq!(msg[32], PROTOCOL_VERSION);
    assert_eq!(&msg[33..65], &[0x11; 32]);
    assert_eq!(&msg[65..69], &0u32.to_le_bytes());
    assert_eq!(&msg[69..77], &1_000_000_000u64.to_le_bytes());
    assert_eq!(&msg[77..109], &[0x22; 32]);
    assert_eq!(msg.len(), 109);
}

#[test]
fn nft_deposit_message_golden() {
    let n = NftDepositAttestation {
        version: PROTOCOL_VERSION,
        keryx_tx_id: [0x11; 32],
        output_index: 2,
        metadata_hash: [0x33; 32],
        metadata_uri: "ipfs://bafy".to_string(),
        name: "Test NFT".to_string(),
        solana_recipient: [0x22; 32],
    };
    let msg = n.message().unwrap();

    assert_eq!(&msg[..32], b"keryx-bridge-nftdep-v1\0\0\0\0\0\0\0\0\0\0");
    assert_eq!(msg[32], PROTOCOL_VERSION);
    // tx_id at 33..65, output_index at 65..69, metadata_hash at 69..101
    assert_eq!(&msg[65..69], &2u32.to_le_bytes());
    assert_eq!(&msg[69..101], &[0x33; 32]);
    let uri_len = u16::from_le_bytes([msg[101], msg[102]]) as usize;
    assert_eq!(uri_len, 11);
    assert_eq!(&msg[103..114], b"ipfs://bafy");
    assert_eq!(msg[114], 8u8);
    assert_eq!(&msg[115..123], b"Test NFT");
    assert_eq!(&msg[123..155], &[0x22; 32]);
}
