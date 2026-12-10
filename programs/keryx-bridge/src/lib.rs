use anchor_lang::prelude::*;

pub mod errors;
pub mod instructions;
pub mod state;
pub mod verify;

use instructions::*;

declare_id!("3qsABVeh878TsLiLcixjGHbinv7byFnDsGtHDwsuzYrG");

#[program]
pub mod keryx_bridge {
    use super::*;

    /// Set up the bridge: guardian set, threshold, wKERX mint.
    pub fn initialize(
        ctx: Context<Initialize>,
        guardians: Vec<[u8; 32]>,
        threshold: u8,
    ) -> Result<()> {
        instructions::initialize::handler(ctx, guardians, threshold)
    }

    /// Mint wKERX against a guardian-attested Keryx deposit.
    pub fn mint_wrapped(
        ctx: Context<MintWrapped>,
        args: MintWrappedArgs,
    ) -> Result<()> {
        instructions::mint_wrapped::handler(ctx, args)
    }

    /// Burn wKERX to request a KERX payout on the Keryx side.
    pub fn burn_wrapped(
        ctx: Context<BurnWrapped>,
        amount_sompi: u64,
        keryx_recipient: String,
    ) -> Result<()> {
        instructions::burn_wrapped::handler(ctx, amount_sompi, keryx_recipient)
    }

    /// Mint a Metaplex-style NFT against a guardian-attested Keryx
    /// inscription deposit.
    pub fn mint_wrapped_nft(
        ctx: Context<MintWrappedNft>,
        args: MintWrappedNftArgs,
    ) -> Result<()> {
        instructions::mint_wrapped_nft::handler(ctx, args)
    }
}
