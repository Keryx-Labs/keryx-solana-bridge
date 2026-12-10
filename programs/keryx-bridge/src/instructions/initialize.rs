use crate::errors::BridgeError;
use crate::state::*;
use anchor_lang::prelude::*;
use anchor_spl::token::{Mint, Token};

#[derive(Accounts)]
pub struct Initialize<'info> {
    #[account(mut)]
    pub admin: Signer<'info>,

    #[account(
        init,
        payer = admin,
        space = BridgeConfig::space(MAX_GUARDIANS),
        seeds = [BridgeConfig::SEED],
        bump,
    )]
    pub config: Account<'info, BridgeConfig>,

    /// The wKERX mint. Authority is the config PDA — only this program can
    /// mint, and only against valid guardian attestations.
    #[account(
        init,
        payer = admin,
        mint::decimals = WKERX_DECIMALS,
        mint::authority = config,
        seeds = [b"mint"],
        bump,
    )]
    pub mint: Account<'info, Mint>,

    pub token_program: Program<'info, Token>,
    pub system_program: Program<'info, System>,
}

pub fn handler(
    ctx: Context<Initialize>,
    guardians: Vec<[u8; 32]>,
    threshold: u8,
) -> Result<()> {
    require!(
        !guardians.is_empty() && guardians.len() <= MAX_GUARDIANS,
        BridgeError::TooManyGuardians
    );
    require!(
        threshold >= 1 && threshold as usize <= guardians.len(),
        BridgeError::InvalidThreshold
    );

    let config = &mut ctx.accounts.config;
    config.admin = ctx.accounts.admin.key();
    config.mint = ctx.accounts.mint.key();
    config.guardians = guardians;
    config.threshold = threshold;
    config.supply_sompi = 0;
    config.bump = ctx.bumps.config;
    Ok(())
}
