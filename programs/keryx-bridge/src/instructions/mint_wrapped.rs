use crate::errors::BridgeError;
use crate::state::*;
use crate::verify::{deposit_message, verify_guardian_signatures, GuardianSig};
use anchor_lang::prelude::*;
use anchor_spl::associated_token::AssociatedToken;
use anchor_spl::token::{mint_to, Mint, MintTo, Token, TokenAccount};

#[derive(AnchorSerialize, AnchorDeserialize, Clone)]
pub struct MintWrappedArgs {
    /// Keryx transaction id of the deposit.
    pub keryx_tx_id: [u8; 32],
    /// Index of the locked output in the deposit transaction.
    pub output_index: u32,
    pub amount_sompi: u64,
    /// Blake2b-256 attestation id (from the relayer crate), used for the
    /// replay-protection PDA seed.
    pub attestation_id: [u8; 32],
    /// M-of-N guardian signatures over the canonical deposit message.
    /// Boxed to stay within the SBF 4096-byte stack frame limit.
    pub signatures: Box<Vec<GuardianSig>>,
}

#[derive(Accounts)]
#[instruction(args: MintWrappedArgs)]
pub struct MintWrapped<'info> {
    /// Pays for the replay-protection PDA + ATA rent (the relayer).
    #[account(mut)]
    pub payer: Signer<'info>,

    #[account(
        seeds = [BridgeConfig::SEED],
        bump = config.bump,
    )]
    pub config: Box<Account<'info, BridgeConfig>>,

    #[account(
        mut,
        seeds = [b"mint"],
        bump,
        constraint = mint.key() == config.mint,
    )]
    pub mint: Box<Account<'info, Mint>>,

    /// CHECK: recipient of the minted wKERX, taken from the attestation
    /// itself (guardian-signed), so no constraint beyond message integrity.
    pub recipient: UncheckedAccount<'info>,

    #[account(
        init_if_needed,
        payer = payer,
        associated_token::mint = mint,
        associated_token::authority = recipient,
    )]
    pub recipient_ata: Box<Account<'info, TokenAccount>>,

    /// Replay protection: created once per attestation id.
    #[account(
        init,
        payer = payer,
        space = ProcessedAttestation::SPACE,
        seeds = [ProcessedAttestation::SEED, &args.attestation_id],
        bump,
    )]
    pub processed: Box<Account<'info, ProcessedAttestation>>,

    /// CHECK: instructions sysvar, for ed25519 signature introspection.
    #[account(address = anchor_lang::solana_program::sysvar::instructions::ID)]
    pub instructions_sysvar: UncheckedAccount<'info>,

    pub token_program: Program<'info, Token>,
    pub associated_token_program: Program<'info, AssociatedToken>,
    pub system_program: Program<'info, System>,
}

pub fn handler(ctx: Context<MintWrapped>, args: MintWrappedArgs) -> Result<()> {
    let config = &ctx.accounts.config;

    let message = deposit_message(
        &args.keryx_tx_id,
        args.output_index,
        args.amount_sompi,
        &ctx.accounts.recipient.key(),
    );
    verify_guardian_signatures(
        &ctx.accounts.instructions_sysvar,
        config,
        &message,
        &args.signatures,
    )?;

    // Record replay protection.
    let processed = &mut ctx.accounts.processed;
    processed.attestation_id = args.attestation_id;
    processed.slot = Clock::get()?.slot;
    processed.bump = ctx.bumps.processed;

    // Mint wKERX signed by the config PDA.
    let bump = [config.bump];
    let seeds: &[&[u8]] = &[BridgeConfig::SEED, &bump];
    let signer_seeds = &[seeds];
    mint_to(
        CpiContext::new_with_signer(
            ctx.accounts.token_program.to_account_info(),
            MintTo {
                mint: ctx.accounts.mint.to_account_info(),
                to: ctx.accounts.recipient_ata.to_account_info(),
                authority: ctx.accounts.config.to_account_info(),
            },
            signer_seeds,
        ),
        args.amount_sompi,
    )?;

    ctx.accounts.config.supply_sompi = ctx
        .accounts
        .config
        .supply_sompi
        .checked_add(args.amount_sompi)
        .ok_or(BridgeError::Overflow)?;

    msg!(
        "minted {} wKERX (sompi) to {} for keryx deposit {}",
        args.amount_sompi,
        ctx.accounts.recipient.key(),
        hex::encode(args.keryx_tx_id)
    );
    Ok(())
}

// Tiny hex helper to avoid pulling the hex crate into the SBF build.
mod hex {
    pub fn encode(bytes: [u8; 32]) -> String {
        let mut s = String::with_capacity(64);
        for b in bytes {
            s.push_str(&format!("{b:02x}"));
        }
        s
    }
}
