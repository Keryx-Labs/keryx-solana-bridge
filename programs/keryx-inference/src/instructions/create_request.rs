use crate::errors::InferenceError;
use crate::state::*;
use anchor_lang::prelude::*;
use anchor_lang::system_program::{transfer, Transfer};

#[derive(Accounts)]
#[instruction(model: String, prompt: String)]
pub struct CreateRequest<'info> {
    /// Agent opening the request (signs, pays escrow).
    #[account(mut)]
    pub agent: Signer<'info>,

    /// Request PDA. Seed includes the prompt hash so the same agent can run
    /// many concurrent requests; relayers filter accounts by agent.
    #[account(
        init,
        payer = agent,
        space = InferenceRequest::SPACE,
        seeds = [
            InferenceRequest::SEED,
            agent.key().as_ref(),
            &anchor_lang::solana_program::hash::hash(model.as_bytes()).to_bytes(),
            &anchor_lang::solana_program::hash::hash(prompt.as_bytes()).to_bytes(),
        ],
        bump,
    )]
    pub request: Account<'info, InferenceRequest>,

    pub system_program: Program<'info, System>,
}

pub fn handler(
    ctx: Context<CreateRequest>,
    model: String,
    prompt: String,
    escrow_lamports: u64,
    kind: RequestKind,
) -> Result<()> {
    require!(model.len() <= MAX_MODEL_LEN, InferenceError::ModelTooLong);
    require!(prompt.len() <= MAX_PROMPT_LEN, InferenceError::PromptTooLong);
    require!(escrow_lamports > 0, InferenceError::EscrowTooSmall);

    let request = &mut ctx.accounts.request;
    request.agent = ctx.accounts.agent.key();
    request.model = model;
    request.prompt = prompt;
    request.escrow_lamports = escrow_lamports;
    request.created_slot = Clock::get()?.slot;
    request.status = RequestStatus::Open;
    request.kind = kind;
    request.answer = None;
    request.decision = None;
    request.bump = ctx.bumps.request;

    // Move the escrow into the request PDA.
    transfer(
        CpiContext::new(
            ctx.accounts.system_program.to_account_info(),
            Transfer {
                from: ctx.accounts.agent.to_account_info(),
                to: ctx.accounts.request.to_account_info(),
            },
        ),
        escrow_lamports,
    )?;

    msg!(
        "inference request opened by {} for {} lamports",
        ctx.accounts.agent.key(),
        escrow_lamports
    );
    Ok(())
}
