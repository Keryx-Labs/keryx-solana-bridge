//! Bridge deposit payload parsing.
//!
//! Users attach a small payload to their Keryx deposit transaction to tell
//! the bridge what to do and where the bridged asset should go. The payload
//! is UTF-8 JSON with a `keryx-bridge` prefix:
//!
//! ```text
//! keryx-bridge:{"v":1,"op":"deposit","sol":"<solana-pubkey-base58>"}
//! keryx-bridge:{"v":1,"op":"nft","sol":"<solana-pubkey-base58>","name":"...","uri":"ipfs://..."}
//! keryx-bridge:{"v":1,"op":"redeem","ker":"<keryx-address>"}
//! ```
//!
//! The prefix prevents collisions with other payload conventions (e.g. the
//! AI inference subnetworks in keryx-inference).

use serde::Deserialize;
use thiserror::Error;

pub const PAYLOAD_PREFIX: &str = "keryx-bridge:";
pub const MAX_PAYLOAD_LEN: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeOp {
    /// Lock KERX, mint wKERX to this Solana address.
    Deposit { solana_recipient: [u8; 32] },
    /// Lock a Keryx inscription, mint a Metaplex NFT.
    NftDeposit {
        solana_recipient: [u8; 32],
        name: String,
        uri: String,
    },
    /// Burn-side marker on Keryx for outbound flows (used by payouts).
    Redeem { keryx_recipient: String },
}

#[derive(Debug, Error)]
pub enum PayloadError {
    #[error("not a bridge payload")]
    NotBridgePayload,
    #[error("payload too large ({0} bytes)")]
    TooLarge(usize),
    #[error("malformed JSON: {0}")]
    Malformed(String),
    #[error("unsupported version {0}")]
    UnsupportedVersion(u8),
    #[error("invalid solana address: {0}")]
    InvalidSolanaAddress(String),
    #[error("invalid op: {0}")]
    InvalidOp(String),
}

#[derive(Deserialize)]
struct RawPayload<'a> {
    v: u8,
    op: &'a str,
    #[serde(default)]
    sol: Option<String>,
    #[serde(default)]
    ker: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    uri: Option<String>,
}

/// Decode a base58 Solana public key to 32 bytes.
pub fn decode_solana_address(s: &str) -> Result<[u8; 32], PayloadError> {
    let bytes = bs58::decode(s)
        .into_vec()
        .map_err(|e| PayloadError::InvalidSolanaAddress(e.to_string()))?;
    if bytes.len() != 32 {
        return Err(PayloadError::InvalidSolanaAddress(format!(
            "expected 32 bytes, got {}",
            bytes.len()
        )));
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&bytes);
    Ok(out)
}

/// Encode 32 bytes as a base58 Solana address.
pub fn encode_solana_address(bytes: &[u8; 32]) -> String {
    bs58::encode(bytes).into_string()
}

pub fn parse_payload(payload: &[u8]) -> Result<BridgeOp, PayloadError> {
    if payload.len() > MAX_PAYLOAD_LEN {
        return Err(PayloadError::TooLarge(payload.len()));
    }
    let text = std::str::from_utf8(payload).map_err(|_| PayloadError::NotBridgePayload)?;
    let json = text
        .strip_prefix(PAYLOAD_PREFIX)
        .ok_or(PayloadError::NotBridgePayload)?;
    let raw: RawPayload =
        serde_json::from_str(json).map_err(|e| PayloadError::Malformed(e.to_string()))?;
    if raw.v != 1 {
        return Err(PayloadError::UnsupportedVersion(raw.v));
    }
    match raw.op {
        "deposit" => {
            let sol = raw.sol.ok_or(PayloadError::InvalidOp("deposit missing 'sol'".into()))?;
            Ok(BridgeOp::Deposit {
                solana_recipient: decode_solana_address(&sol)?,
            })
        }
        "nft" => {
            let sol = raw.sol.ok_or(PayloadError::InvalidOp("nft missing 'sol'".into()))?;
            let name = raw.name.ok_or(PayloadError::InvalidOp("nft missing 'name'".into()))?;
            let uri = raw.uri.ok_or(PayloadError::InvalidOp("nft missing 'uri'".into()))?;
            if name.len() > 32 {
                return Err(PayloadError::TooLarge(name.len()));
            }
            Ok(BridgeOp::NftDeposit {
                solana_recipient: decode_solana_address(&sol)?,
                name,
                uri,
            })
        }
        "redeem" => {
            let ker = raw.ker.ok_or(PayloadError::InvalidOp("redeem missing 'ker'".into()))?;
            Ok(BridgeOp::Redeem {
                keryx_recipient: ker,
            })
        }
        other => Err(PayloadError::InvalidOp(other.into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Solana devnet/system program address in base58.
    const SYSTEM_PROGRAM: &str = "11111111111111111111111111111111";

    #[test]
    fn parses_deposit() {
        let payload = format!(
            "keryx-bridge:{{\"v\":1,\"op\":\"deposit\",\"sol\":\"{SYSTEM_PROGRAM}\"}}"
        );
        match parse_payload(payload.as_bytes()).unwrap() {
            BridgeOp::Deposit { solana_recipient } => {
                assert_eq!(solana_recipient, [0u8; 32]); // system program is all zeros
            }
            other => panic!("unexpected op: {other:?}"),
        }
    }

    #[test]
    fn parses_nft_deposit() {
        let payload = format!(
            "keryx-bridge:{{\"v\":1,\"op\":\"nft\",\"sol\":\"{SYSTEM_PROGRAM}\",\"name\":\"Keryx Inscription #1\",\"uri\":\"ipfs://bafy...\"}}"
        );
        match parse_payload(payload.as_bytes()).unwrap() {
            BridgeOp::NftDeposit { name, uri, .. } => {
                assert_eq!(name, "Keryx Inscription #1");
                assert_eq!(uri, "ipfs://bafy...");
            }
            other => panic!("unexpected op: {other:?}"),
        }
    }

    #[test]
    fn rejects_non_bridge_payload() {
        assert!(matches!(
            parse_payload(b"hello world"),
            Err(PayloadError::NotBridgePayload)
        ));
    }

    #[test]
    fn rejects_bad_version() {
        let payload = format!(
            "keryx-bridge:{{\"v\":9,\"op\":\"deposit\",\"sol\":\"{SYSTEM_PROGRAM}\"}}"
        );
        assert!(matches!(
            parse_payload(payload.as_bytes()),
            Err(PayloadError::UnsupportedVersion(9))
        ));
    }

    #[test]
    fn base58_roundtrip() {
        let key = [0xABu8; 32];
        let addr = encode_solana_address(&key);
        assert_eq!(decode_solana_address(&addr).unwrap(), key);
    }
}
