//! keryx-relayer: guardian relayer service bridging Keryx and Solana.
//!
//! Flow (Keryx → Solana):
//! 1. [`keryx`] watches the bridge multisig address for deposits carrying a
//!    [`payload`] bridge op.
//! 2. Once a deposit reaches `required_confirmations`, [`bridge`] converts it
//!    to a [`attestation::DepositAttestation`] and this guardian signs it via
//!    [`keys::GuardianSigner`].
//! 3. Signatures are aggregated (M-of-N) and submitted by [`solana`] to the
//!    on-chain program, which mints wKERX.
//!
//! Flow (Solana → Keryx): symmetric — watch the Solana program for burn
//! events, co-sign the multisig payout on Keryx.

pub mod bridge;
pub mod config;
pub mod keryx;
pub mod keryx_grpc;
pub mod keys;
pub mod payload;
pub mod solana;
pub mod solana_client;
