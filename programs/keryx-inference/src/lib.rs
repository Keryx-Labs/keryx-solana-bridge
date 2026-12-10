use anchor_lang::prelude::*;

pub mod errors;
pub mod instructions;
pub mod state;

use instructions::*;
use state::{DecisionOutcome, RequestAnswer, RequestKind};

declare_id!("D6CrzrxiQLUKNBhL9DFqDXGDwKN6JLSDZpwX7H27YcYD");

/// Keryx inference oracle: Solana agents submit requests with a lamport
/// escrow; a relayer fulfills them by calling the Keryx gateway and posting
/// the answer with the on-chain receipt. The relayer verifies the receipt
/// against the Keryx chain off-chain before submitting.
#[program]
pub mod keryx_inference {
    use super::*;

    /// Open a request: escrow lamports, record model + prompt.
    pub fn create_request(
        ctx: Context<CreateRequest>,
        model: String,
        prompt: String,
        escrow_lamports: u64,
        kind: RequestKind,
    ) -> Result<()> {
        instructions::create_request::handler(ctx, model, prompt, escrow_lamports, kind)
    }

    /// Relayer fulfills with the gateway's answer + Keryx receipt.
    pub fn fulfill_request(ctx: Context<FulfillRequest>, answer: RequestAnswer) -> Result<()> {
        instructions::fulfill_request::handler(ctx, answer)
    }

    /// Relayer fulfills a decision request with the selected outcome + receipt.
    pub fn fulfill_decision(
        ctx: Context<FulfillDecision>,
        outcome: DecisionOutcome,
        receipt_model_id: String,
        request_transaction_id: String,
        response_transaction_id: String,
        accepting_block: String,
        cost_sompi: u64,
    ) -> Result<()> {
        instructions::fulfill_decision::handler(
            ctx,
            outcome,
            receipt_model_id,
            request_transaction_id,
            response_transaction_id,
            accepting_block,
            cost_sompi,
        )
    }

    /// Agent cancels an expired, unfulfilled request for a full refund.
    pub fn cancel_request(ctx: Context<CancelRequest>) -> Result<()> {
        instructions::cancel_request::handler(ctx)
    }
}
