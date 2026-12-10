use crate::errors::InferenceError;
use crate::state::*;
use anchor_lang::prelude::*;

#[derive(Accounts)]
pub struct CancelRequest<'info> {
    /// Agent that opened the request. Receives the escrow back.
    #[account(mut)]
    pub agent: Signer<'info>,

    #[account(
        mut,
        close = agent,
        seeds = [
            InferenceRequest::SEED,
            agent.key().as_ref(),
            &anchor_lang::solana_program::hash::hash(request.model.as_bytes()).to_bytes(),
            &anchor_lang::solana_program::hash::hash(request.prompt.as_bytes()).to_bytes(),
        ],
        bump = request.bump,
        constraint = request.agent == agent.key() @ InferenceError::Unauthorized,
        constraint = request.status == RequestStatus::Open @ InferenceError::NotOpen,
    )]
    pub request: Account<'info, InferenceRequest>,

    pub system_program: Program<'info, System>,
}

pub fn handler(ctx: Context<CancelRequest>) -> Result<()> {
    let clock = Clock::get()?;
    require!(
        clock.slot >= ctx.accounts.request.created_slot + REQUEST_EXPIRY_SLOTS,
        InferenceError::NotExpired
    );

    let request = &mut ctx.accounts.request;
    request.status = RequestStatus::Cancelled;

    // `close = agent` transfers the full lamport balance (escrow + rent)
    // back to the agent and zeroes the account.
    msg!(
        "inference request cancelled by {}, escrow refunded",
        ctx.accounts.agent.key()
    );
    Ok(())
}
