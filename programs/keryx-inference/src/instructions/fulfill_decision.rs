use crate::errors::InferenceError;
use crate::state::*;
use anchor_lang::prelude::*;

#[derive(Accounts)]
pub struct FulfillDecision<'info> {
    /// Relayer submitting the gateway's decision. Receives the escrow.
    #[account(mut)]
    pub relayer: Signer<'info>,

    /// The open request being fulfilled. Must be a decision request.
    #[account(
        mut,
        seeds = [
            InferenceRequest::SEED,
            request.agent.as_ref(),
            &anchor_lang::solana_program::hash::hash(request.model.as_bytes()).to_bytes(),
            &anchor_lang::solana_program::hash::hash(request.prompt.as_bytes()).to_bytes(),
        ],
        bump = request.bump,
        constraint = request.status == RequestStatus::Open @ InferenceError::NotOpen,
        constraint = request.kind == RequestKind::Decision @ InferenceError::NotDecisionRequest,
    )]
    pub request: Account<'info, InferenceRequest>,

    pub system_program: Program<'info, System>,
}

fn is_tx_id(s: &str) -> bool {
    s.len() == TX_ID_HEX_LEN && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn handler(
    ctx: Context<FulfillDecision>,
    outcome: DecisionOutcome,
    receipt_model_id: String,
    request_transaction_id: String,
    response_transaction_id: String,
    accepting_block: String,
    cost_sompi: u64,
) -> Result<()> {
    require!(
        outcome.selected.len() <= MAX_SELECTED_LEN,
        InferenceError::AnswerTooLong
    );
    require!(
        !outcome.probabilities_bps.is_empty()
            && outcome.probabilities_bps.len() <= MAX_OPTIONS,
        InferenceError::BadOptions
    );
    require!(
        outcome
            .probabilities_bps
            .iter()
            .all(|p| *p <= 10_000),
        InferenceError::BadOptions
    );
    require!(receipt_model_id.len() <= MAX_MODEL_ID_LEN, InferenceError::AnswerTooLong);
    require!(is_tx_id(&request_transaction_id), InferenceError::BadTxId);
    require!(is_tx_id(&response_transaction_id), InferenceError::BadTxId);
    require!(is_tx_id(&accepting_block), InferenceError::BadBlockHash);
    require!(
        request_transaction_id != response_transaction_id,
        InferenceError::DuplicateTxIds
    );
    require!(
        cost_sompi <= ctx.accounts.request.escrow_lamports,
        InferenceError::CostExceedsEscrow
    );

    let escrow = ctx.accounts.request.escrow_lamports;
    let request = &mut ctx.accounts.request;
    request.decision = Some(outcome);
    // Record the receipt in the shared answer slot so consumers have one
    // place to read provenance regardless of request kind.
    request.answer = Some(RequestAnswer {
        answer: String::new(),
        model_id: receipt_model_id,
        request_transaction_id,
        response_transaction_id,
        accepting_block,
        cost_sompi,
        relayer: ctx.accounts.relayer.key(),
    });
    request.status = RequestStatus::Fulfilled;

    **request.to_account_info().try_borrow_mut_lamports()? -= escrow;
    **ctx.accounts.relayer.to_account_info().try_borrow_mut_lamports()? += escrow;

    msg!(
        "decision request fulfilled by {} (cost {} sompi, tx {})",
        ctx.accounts.relayer.key(),
        ctx.accounts
            .request
            .answer
            .as_ref()
            .unwrap()
            .cost_sompi,
        ctx.accounts
            .request
            .answer
            .as_ref()
            .unwrap()
            .request_transaction_id
    );
    Ok(())
}
