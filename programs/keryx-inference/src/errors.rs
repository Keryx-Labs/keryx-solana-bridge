use anchor_lang::prelude::*;

#[error_code]
pub enum InferenceError {
    #[msg("model name too long")]
    ModelTooLong,
    #[msg("prompt too long")]
    PromptTooLong,
    #[msg("answer too long")]
    AnswerTooLong,
    #[msg("transaction id must be 64 hex characters")]
    BadTxId,
    #[msg("accepting block must be 64 hex characters")]
    BadBlockHash,
    #[msg("escrow must cover the request")]
    EscrowTooSmall,
    #[msg("request is not open")]
    NotOpen,
    #[msg("request is not a decision request")]
    NotDecisionRequest,
    #[msg("invalid decision options")]
    BadOptions,
    #[msg("receipt cost exceeds the escrowed amount")]
    CostExceedsEscrow,
    #[msg("request has not expired yet")]
    NotExpired,
    #[msg("only the agent may cancel")]
    Unauthorized,
    #[msg("receipt transaction ids must differ")]
    DuplicateTxIds,
}
