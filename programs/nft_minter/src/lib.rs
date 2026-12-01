use anchor_lang::prelude::*;
use anchor_spl::{
    associated_token::AssociatedToken,
    token::{mint_to, Mint, MintTo, Token, TokenAccount},
};
use mpl_token_metadata::{
    instructions::{CreateMasterEditionV3CpiBuilder, CreateMetadataAccountV3CpiBuilder},
    types::{Creator, DataV2},
};

declare_id!("NFTPrgm111111111111111111111111111111111111");

#[program]
pub mod nft_minter {
    use super::*;

    /// 1. Инициализация контракта и прав доступа (только админ)
    pub fn initialize(ctx: Context<Initialize>, public_mint_enabled: bool) -> Result<()> {
        let config = &mut ctx.accounts.config;
        config.admin = ctx.accounts.admin.key();
        config.public_mint_enabled = public_mint_enabled;
        Ok(())
    }

    /// 2. Добавление кошелька в Whitelist (защита от ботов)
    pub fn add_to_whitelist(ctx: Context<AddToWhitelist>, user: Pubkey) -> Result<()> {
        let entry = &mut ctx.accounts.whitelist_entry;
        entry.user = user;
        entry.is_whitelisted = true;
        entry.has_minted = false;
        Ok(())
    }

    /// 3. Минт NFT с проверкой прав, роялти и метаданными Metaplex
    pub fn mint_nft(
        ctx: Context<MintNFT>,
        name: String,
        symbol: String,
        uri: String,
        seller_fee_basis_points: u16, // 500 = 5% роялти
    ) -> Result<()> {
        let config = &ctx.accounts.config;
        let payer_key = ctx.accounts.payer.key();

        // Проверка прав доступа: если минтит не админ и публичный минт выключен, проверяем Whitelist
        if payer_key != config.admin && !config.public_mint_enabled {
            let wl = ctx
                .accounts
                .whitelist_entry
                .as_mut()
                .ok_or(CustomError::NotWhitelisted)?;
            require!(wl.is_whitelisted, CustomError::NotWhitelisted);
            require!(!wl.has_minted, CustomError::AlreadyMinted);

            // Помечаем, что лимит минта для этого кошелька исчерпан
            wl.has_minted = true;
        }

        // Выпускаем 1 токен на счет покупателя
        mint_to(
            CpiContext::new(
                ctx.accounts.token_program.to_account_info(),
                MintTo {
                    mint: ctx.accounts.mint.to_account_info(),
                    to: ctx.accounts.token_account.to_account_info(),
                    authority: ctx.accounts.payer.to_account_info(),
                },
            ),
            1,
        )?;

        // Настройка создателей и роялти (Creators)
        let creators = vec![Creator {
            address: config.admin,
            verified: false, // Для verified = true требуется подпись самого админа
            share: 100,      // 100% от суммы роялти
        }];

        let data = DataV2 {
            name,
            symbol,
            uri,
            seller_fee_basis_points,
            creators: Some(creators),
            collection: None,
            uses: None,
        };

        // Создание аккаунта метаданных Metaplex
        CreateMetadataAccountV3CpiBuilder::new(
            &ctx.accounts.token_metadata_program.to_account_info(),
        )
        .metadata(&ctx.accounts.metadata.to_account_info())
        .mint(&ctx.accounts.mint.to_account_info())
        .mint_authority(&ctx.accounts.payer.to_account_info())
        .payer(&ctx.accounts.payer.to_account_info())
        .update_authority(&ctx.accounts.payer.to_account_info(), true)
        .system_program(&ctx.accounts.system_program.to_account_info())
        .data(data)
        .is_mutable(true)
        .invoke()?;

        // Создание Master Edition (делает токен уникальным NFT с max_supply = 0)
        CreateMasterEditionV3CpiBuilder::new(
            &ctx.accounts.token_metadata_program.to_account_info(),
        )
        .edition(&ctx.accounts.master_edition.to_account_info())
        .mint(&ctx.accounts.mint.to_account_info())
        .update_authority(&ctx.accounts.payer.to_account_info())
        .mint_authority(&ctx.accounts.payer.to_account_info())
        .payer(&ctx.accounts.payer.to_account_info())
        .metadata(&ctx.accounts.metadata.to_account_info())
        .token_program(&ctx.accounts.token_program.to_account_info())
        .system_program(&ctx.accounts.system_program.to_account_info())
        .max_supply(0)
        .invoke()?;

        Ok(())
    }
}

// --- СТРУКТУРЫ ДАННЫХ И КОНТЕКСТЫ ---

#[account]
pub struct CollectionConfig {
    pub admin: Pubkey,
    pub public_mint_enabled: bool,
}

#[account]
pub struct WhitelistEntry {
    pub user: Pubkey,
    pub is_whitelisted: bool,
    pub has_minted: bool,
}

#[derive(Accounts)]
pub struct Initialize<'info> {
    #[account(mut)]
    pub admin: Signer<'info>,
    #[account(
        init,
        payer = admin,
        space = 8 + 32 + 1,
        seeds = [b"config"],
        bump
    )]
    pub config: Account<'info, CollectionConfig>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
#[instruction(user: Pubkey)]
pub struct AddToWhitelist<'info> {
    #[account(mut, address = config.admin)]
    pub admin: Signer<'info>,
    #[account(seeds = [b"config"], bump)]
    pub config: Account<'info, CollectionConfig>,
    #[account(
        init,
        payer = admin,
        space = 8 + 32 + 1 + 1,
        seeds = [b"whitelist", user.as_ref()],
        bump
    )]
    pub whitelist_entry: Account<'info, WhitelistEntry>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct MintNFT<'info> {
    #[account(mut)]
    pub payer: Signer<'info>,
    #[account(seeds = [b"config"], bump)]
    pub config: Account<'info, CollectionConfig>,
    #[account(
        mut,
        seeds = [b"whitelist", payer.key().as_ref()],
        bump
    )]
    pub whitelist_entry: Option<Account<'info, WhitelistEntry>>,
    #[account(
        init,
        payer = payer,
        mint::decimals = 0,
        mint::authority = payer,
        mint::freeze_authority = payer
    )]
    pub mint: Account<'info, Mint>,
    #[account(
        init_if_needed,
        payer = payer,
        associated_token::mint = mint,
        associated_token::authority = payer
    )]
    pub token_account: Account<'info, TokenAccount>,
    /// CHECK: Проверяется программой Metaplex
    #[account(mut)]
    pub metadata: UncheckedAccount<'info>,
    /// CHECK: Проверяется программой Metaplex
    #[account(mut)]
    pub master_edition: UncheckedAccount<'info>,
    pub token_program: Program<'info, Token>,
    pub associated_token_program: Program<'info, AssociatedToken>,
    /// CHECK: Адрес программы Metaplex Token Metadata
    pub token_metadata_program: UncheckedAccount<'info>,
    pub system_program: Program<'info, System>,
}

#[error_code]
pub enum CustomError {
    #[msg("Пользователь не находится в Whitelist")]
    NotWhitelisted,
    #[msg("Этот кошелек уже сминтил свой NFT")]
    AlreadyMinted,
}
