use crate::state::*;
use crate::verify::{nft_deposit_message, verify_guardian_signatures, GuardianSig};
use anchor_lang::prelude::*;
use anchor_spl::associated_token::AssociatedToken;
use anchor_spl::token::{mint_to, Mint, MintTo, Token, TokenAccount};

#[derive(AnchorSerialize, AnchorDeserialize, Clone)]
pub struct MintWrappedNftArgs {
    /// Inscription id: (tx_id, output_index) of the Keryx mint transaction.
    pub keryx_tx_id: [u8; 32],
    pub output_index: u32,
    /// Blake2b-256 hash of the off-chain metadata (usually an IPFS CID).
    pub metadata_hash: [u8; 32],
    pub metadata_uri: String,
    pub name: String,
    /// Blake2b-256 attestation id for replay protection.
    pub attestation_id: [u8; 32],
    /// Boxed to stay within the SBF 4096-byte stack frame limit.
    pub signatures: Box<Vec<GuardianSig>>,
}

#[derive(Accounts)]
#[instruction(args: MintWrappedNftArgs)]
pub struct MintWrappedNft<'info> {
    #[account(mut)]
    pub payer: Signer<'info>,

    #[account(
        seeds = [BridgeConfig::SEED],
        bump = config.bump,
    )]
    pub config: Account<'info, BridgeConfig>,

    /// Fresh mint, one per bridged NFT. Supply 1, decimals 0, authority =
    /// config PDA. The Metaplex metadata account (created by a follow-up CPI
    /// to mpl-token-metadata) is keyed off this mint.
    /// Boxed to stay within the SBF 4096-byte stack frame limit.
    #[account(
        init,
        payer = payer,
        mint::decimals = 0,
        mint::authority = config,
        mint::freeze_authority = config,
    )]
    pub nft_mint: Box<Account<'info, Mint>>,

    /// CHECK: recipient from the guardian-signed attestation.
    pub recipient: UncheckedAccount<'info>,

    #[account(
        init_if_needed,
        payer = payer,
        associated_token::mint = nft_mint,
        associated_token::authority = recipient,
    )]
    pub recipient_ata: Box<Account<'info, TokenAccount>>,

    #[account(
        init,
        payer = payer,
        space = ProcessedAttestation::SPACE,
        seeds = [ProcessedAttestation::SEED, &args.attestation_id],
        bump,
    )]
    pub processed: Box<Account<'info, ProcessedAttestation>>,

    /// CHECK: instructions sysvar for ed25519 introspection.
    #[account(address = anchor_lang::solana_program::sysvar::instructions::ID)]
    pub instructions_sysvar: UncheckedAccount<'info>,

    pub token_program: Program<'info, Token>,
    pub associated_token_program: Program<'info, AssociatedToken>,
    pub system_program: Program<'info, System>,
}

pub fn handler(ctx: Context<MintWrappedNft>, args: MintWrappedNftArgs) -> Result<()> {
    let config = &ctx.accounts.config;

    let message = nft_deposit_message(
        &args.keryx_tx_id,
        args.output_index,
        &args.metadata_hash,
        &args.metadata_uri,
        &args.name,
        &ctx.accounts.recipient.key(),
    )?;
    verify_guardian_signatures(
        &ctx.accounts.instructions_sysvar,
        config,
        &message,
        &args.signatures,
    )?;

    let processed = &mut ctx.accounts.processed;
    processed.attestation_id = args.attestation_id;
    processed.slot = Clock::get()?.slot;
    processed.bump = ctx.bumps.processed;

    // Mint exactly 1 token — the NFT — signed by the config PDA.
    let bump = [config.bump];
    let seeds: &[&[u8]] = &[BridgeConfig::SEED, &bump];
    let signer_seeds = &[seeds];
    mint_to(
        CpiContext::new_with_signer(
            ctx.accounts.token_program.to_account_info(),
            MintTo {
                mint: ctx.accounts.nft_mint.to_account_info(),
                to: ctx.accounts.recipient_ata.to_account_info(),
                authority: ctx.accounts.config.to_account_info(),
            },
            signer_seeds,
        ),
        1,
    )?;

    // TODO(metaplex): CPI into mpl-token-metadata `create_metadata_accounts_v3`
    // with (name, symbol="KERX", uri=metadata_uri), signed by the config PDA,
    // then revoke mint authority so the NFT is immutable. For testnet the
    // relayer can attach metadata in a second transaction instead.
    msg!(
        "minted wrapped NFT {} (uri: {}) to {}",
        args.name,
        args.metadata_uri,
        ctx.accounts.recipient.key()
    );
    Ok(())
}
