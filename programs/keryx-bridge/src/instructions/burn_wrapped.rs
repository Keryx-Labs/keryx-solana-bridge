use crate::errors::BridgeError;
use crate::state::*;
use anchor_lang::prelude::*;
use anchor_spl::token::{burn, Burn, Mint, Token, TokenAccount};

#[derive(Accounts)]
pub struct BurnWrapped<'info> {
    #[account(mut)]
    pub burner: Signer<'info>,

    #[account(
        mut,
        seeds = [BridgeConfig::SEED],
        bump = config.bump,
    )]
    pub config: Account<'info, BridgeConfig>,

    #[account(
        mut,
        seeds = [b"mint"],
        bump,
        constraint = mint.key() == config.mint,
    )]
    pub mint: Account<'info, Mint>,

    #[account(
        mut,
        associated_token::mint = mint,
        associated_token::authority = burner,
    )]
    pub burner_ata: Account<'info, TokenAccount>,

    pub token_program: Program<'info, Token>,
}

pub fn handler(
    ctx: Context<BurnWrapped>,
    amount_sompi: u64,
    keryx_recipient: String,
) -> Result<()> {
    require!(
        keryx_recipient.len() <= MAX_KERYX_RECIPIENT_LEN,
        BridgeError::RecipientTooLong
    );
    require!(amount_sompi > 0, BridgeError::Overflow);

    burn(
        CpiContext::new(
            ctx.accounts.token_program.to_account_info(),
            Burn {
                mint: ctx.accounts.mint.to_account_info(),
                from: ctx.accounts.burner_ata.to_account_info(),
                authority: ctx.accounts.burner.to_account_info(),
            },
        ),
        amount_sompi,
    )?;

    ctx.accounts.config.supply_sompi = ctx
        .accounts
        .config
        .supply_sompi
        .checked_sub(amount_sompi)
        .ok_or(BridgeError::Overflow)?;

    // Relayers watch for this event and co-sign the multisig payout on
    // Keryx. The tx signature of this burn (available off-chain from the
    // RPC) is the redemption attestation's `solana_tx_sig`.
    let clock = Clock::get()?;
    emit!(BurnEvent {
        burner: ctx.accounts.burner.key(),
        amount_sompi,
        keryx_recipient: keryx_recipient.clone(),
        solana_tx_sig_hint: clock.slot.to_le_bytes(),
    });

    msg!(
        "burned {} wKERX (sompi); payout to keryx address {}",
        amount_sompi,
        keryx_recipient
    );
    Ok(())
}
