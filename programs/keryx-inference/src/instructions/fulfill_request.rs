use crate::errors::InferenceError;
use crate::state::*;
use anchor_lang::prelude::*;

#[derive(Accounts)]
pub struct FulfillRequest<'info> {
    /// Relayer submitting the gateway's answer. Receives the escrow.
    /// The on-chain receipt verification (that the quoted tx ids exist on
    /// Keryx) is done off-chain by the relayer before submitting; this
    /// instruction enforces the value checks (cost ≤ escrow, format, state).
    #[account(mut)]
    pub relayer: Signer<'info>,

    /// The open request being fulfilled.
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
    )]
    pub request: Account<'info, InferenceRequest>,

    pub system_program: Program<'info, System>,
}

fn is_tx_id(s: &str) -> bool {
    s.len() == TX_ID_HEX_LEN && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn handler(ctx: Context<FulfillRequest>, answer: RequestAnswer) -> Result<()> {
    require!(answer.answer.len() <= MAX_ANSWER_LEN, InferenceError::AnswerTooLong);
    require!(answer.model_id.len() <= MAX_MODEL_ID_LEN, InferenceError::AnswerTooLong);
    require!(
        is_tx_id(&answer.request_transaction_id),
        InferenceError::BadTxId
    );
    require!(
        is_tx_id(&answer.response_transaction_id),
        InferenceError::BadTxId
    );
    require!(
        is_tx_id(&answer.accepting_block),
        InferenceError::BadBlockHash
    );
    require!(
        answer.request_transaction_id != answer.response_transaction_id,
        InferenceError::DuplicateTxIds
    );
    require!(
        answer.cost_sompi <= ctx.accounts.request.escrow_lamports,
        InferenceError::CostExceedsEscrow
    );

    let escrow = ctx.accounts.request.escrow_lamports;

    let request = &mut ctx.accounts.request;
    let mut answer = answer;
    answer.relayer = ctx.accounts.relayer.key();
    request.answer = Some(answer);
    request.status = RequestStatus::Fulfilled;

    // Pay the escrow out of the request PDA to the relayer. The account
    // holds escrow + rent-exempt minimum; moving `escrow` keeps the account
    // rent-exempt (it stays around as the on-chain record of the answer).
    **request.to_account_info().try_borrow_mut_lamports()? -= escrow;
    **ctx.accounts.relayer.to_account_info().try_borrow_mut_lamports()? += escrow;

    msg!(
        "inference request fulfilled by {} (cost {} sompi, tx {})",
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
