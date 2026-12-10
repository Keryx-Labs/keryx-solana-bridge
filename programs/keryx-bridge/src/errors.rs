use anchor_lang::prelude::*;

#[error_code]
pub enum BridgeError {
    #[msg("guardian set too large (max 16)")]
    TooManyGuardians,
    #[msg("threshold must be between 1 and the guardian count")]
    InvalidThreshold,
    #[msg("guardian signature index out of bounds")]
    GuardianIndexOutOfBounds,
    #[msg("duplicate guardian signature")]
    DuplicateGuardian,
    #[msg("not enough valid guardian signatures")]
    BelowThreshold,
    #[msg("ed25519 instruction missing or malformed")]
    MissingEd25519Instruction,
    #[msg("attestation message mismatch")]
    MessageMismatch,
    #[msg("attestation already processed (replay)")]
    AlreadyProcessed,
    #[msg("invalid attestation version")]
    UnsupportedVersion,
    #[msg("amount overflow")]
    Overflow,
    #[msg("keryx recipient address too long")]
    RecipientTooLong,
    #[msg("nft name too long (max 32 bytes)")]
    NameTooLong,
    #[msg("metadata uri too long (max 200 bytes)")]
    UriTooLong,
    #[msg("unauthorized")]
    Unauthorized,
}
