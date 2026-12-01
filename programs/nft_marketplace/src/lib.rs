use anchor_lang::prelude::*;
use anchor_lang::system_program::{transfer as sol_transfer, Transfer as SolTransfer};
use anchor_spl::{
    associated_token::AssociatedToken,
    token::{
        close_account, transfer as token_transfer, CloseAccount, Mint, Token, TokenAccount,
        Transfer as TokenTransfer,
    },
};
use mpl_token_metadata::{accounts::Metadata, ID as METADATA_PROGRAM_ID};

declare_id!("Fg6PaFpoGXkYsidMpWTK6W2BeZ7FEfcYkg476zPFsLnS");

/// Распределяет роялти создателям и возвращает сумму, которая фактически ушла на роялти
fn distribute_royalties<'info>(
    metadata_account: &AccountInfo<'info>,
    mint_key: &Pubkey,
    total_price: u64,
    payer: &AccountInfo<'info>,
    payer_is_pda: bool,
    remaining_accounts: &[AccountInfo<'info>],
    system_program: &AccountInfo<'info>,
) -> Result<u64> {
    // 1. Проверяем, что переданный аккаунт действительно является PDA метаданных этого NFT
    let (expected_metadata_pda, _) = Pubkey::find_program_address(
        &[b"metadata", METADATA_PROGRAM_ID.as_ref(), mint_key.as_ref()],
        &METADATA_PROGRAM_ID,
    );
    require_keys_eq!(
        metadata_account.key(),
        expected_metadata_pda,
        MarketError::InvalidMetadataAccount
    );
    require_keys_eq!(
        *metadata_account.owner,
        METADATA_PROGRAM_ID,
        MarketError::InvalidMetadataAccount
    );

    // 2. Десериализуем данные метаданных Metaplex
    let metadata = Metadata::try_from(metadata_account)
        .map_err(|_| error!(MarketError::InvalidMetadataAccount))?;

    let fee_bps = metadata.seller_fee_basis_points as u128;
    if fee_bps == 0 {
        return Ok(0);
    }

    // Общая сумма роялти в лампортах (используем u128 во избежание переполнения)
    let total_royalty = (total_price as u128)
        .checked_mul(fee_bps)
        .unwrap()
        .checked_div(10_000)
        .unwrap() as u64;

    if total_royalty == 0 {
        return Ok(0);
    }

    let mut paid_royalty: u64 = 0;

    // 3. Переводим долю каждому создателю из списка
    if let Some(creators) = metadata.creators {
        require!(
            remaining_accounts.len() >= creators.len(),
            MarketError::MissingCreatorAccounts
        );

        for (i, creator) in creators.iter().enumerate() {
            if creator.share == 0 {
                continue;
            }

            let creator_acc = &remaining_accounts[i];
            require_keys_eq!(
                creator_acc.key(),
                creator.address,
                MarketError::InvalidCreatorAccount
            );

            let creator_payout = (total_royalty as u128)
                .checked_mul(creator.share as u128)
                .unwrap()
                .checked_div(100)
                .unwrap() as u64;

            if creator_payout > 0 {
                if payer_is_pda {
                    // Для аукциона списываем лампорты напрямую с PDA sol_escrow
                    **payer.try_borrow_mut_lamports()? -= creator_payout;
                    **creator_acc.try_borrow_mut_lamports()? += creator_payout;
                } else {
                    // Для прямой покупки переводим от покупателя через System Program
                    let cpi_ctx = CpiContext::new(
                        system_program.clone(),
                        SolTransfer {
                            from: payer.clone(),
                            to: creator_acc.clone(),
                        },
                    );
                    sol_transfer(cpi_ctx, creator_payout)?;
                }
                paid_royalty += creator_payout;
            }
        }
    }

    Ok(paid_royalty)
}

#[program]
pub mod nft_marketplace {
    use super::*;

    // =========================================================================
    // БЛОК 1: ПРЯМАЯ ПРОДАЖА (МАРКЕТПЛЕЙС)
    // =========================================================================

    /// 1. Выставить NFT на продажу (блокируем NFT в эскроу)
    pub fn list_nft(ctx: Context<ListNFT>, price: u64) -> Result<()> {
        require!(price > 0, MarketError::InvalidPrice);

        let sale = &mut ctx.accounts.sale;
        sale.owner = ctx.accounts.owner.key();
        sale.mint = ctx.accounts.mint.key();
        sale.price = price;
        sale.bump = ctx.bumps.sale;

        let cpi_ctx = CpiContext::new(
            ctx.accounts.token_program.to_account_info(),
            TokenTransfer {
                from: ctx.accounts.owner_nft_account.to_account_info(),
                to: ctx.accounts.escrow_nft_account.to_account_info(),
                authority: ctx.accounts.owner.to_account_info(),
            },
        );
        token_transfer(cpi_ctx, 1)?;
        Ok(())
    }

    /// 2. Купить NFT (выплата роялти создателям, остаток продавцу, NFT покупателю)
    pub fn buy_nft<'info>(ctx: Context<'_, '_, '_, 'info, BuyNFT<'info>>) -> Result<()> {
        let sale = &ctx.accounts.sale;

        // 1. Выплачиваем роялти создателям
        let royalty_paid = distribute_royalties(
            &ctx.accounts.metadata.to_account_info(),
            &sale.mint,
            sale.price,
            &ctx.accounts.buyer.to_account_info(),
            false,
            ctx.remaining_accounts,
            &ctx.accounts.system_program.to_account_info(),
        )?;

        // 2. Оставшуюся сумму переводим продавцу
        let seller_amount = sale.price.saturating_sub(royalty_paid);
        if seller_amount > 0 {
            let sol_cpi_ctx = CpiContext::new(
                ctx.accounts.system_program.to_account_info(),
                SolTransfer {
                    from: ctx.accounts.buyer.to_account_info(),
                    to: ctx.accounts.owner.to_account_info(),
                },
            );
            sol_transfer(sol_cpi_ctx, seller_amount)?;
        }

        // 3. Переводим NFT из эскроу покупателю
        let mint_key = sale.mint;
        let seeds = &[b"sale", mint_key.as_ref(), &[sale.bump]];
        let signer_seeds = &[&seeds[..]];

        let token_cpi_ctx = CpiContext::new_with_signer(
            ctx.accounts.token_program.to_account_info(),
            TokenTransfer {
                from: ctx.accounts.escrow_nft_account.to_account_info(),
                to: ctx.accounts.buyer_nft_account.to_account_info(),
                authority: ctx.accounts.sale.to_account_info(),
            },
            signer_seeds,
        );
        token_transfer(token_cpi_ctx, 1)?;

        // 4. Закрываем аккаунт эскроу и возвращаем rent продавцу
        let close_ctx = CpiContext::new_with_signer(
            ctx.accounts.token_program.to_account_info(),
            CloseAccount {
                account: ctx.accounts.escrow_nft_account.to_account_info(),
                destination: ctx.accounts.owner.to_account_info(),
                authority: ctx.accounts.sale.to_account_info(),
            },
            signer_seeds,
        );
        close_account(close_ctx)?;
        Ok(())
    }

    /// 3. Отмена прямой продажи (возврат NFT продавцу из эскроу)
    pub fn cancel_listing(ctx: Context<CancelListing>) -> Result<()> {
        let sale = &ctx.accounts.sale;
        let mint_key = sale.mint;
        let seeds = &[b"sale", mint_key.as_ref(), &[sale.bump]];
        let signer_seeds = &[&seeds[..]];

        let transfer_ctx = CpiContext::new_with_signer(
            ctx.accounts.token_program.to_account_info(),
            TokenTransfer {
                from: ctx.accounts.escrow_nft_account.to_account_info(),
                to: ctx.accounts.owner_nft_account.to_account_info(),
                authority: ctx.accounts.sale.to_account_info(),
            },
            signer_seeds,
        );
        token_transfer(transfer_ctx, 1)?;

        let close_ctx = CpiContext::new_with_signer(
            ctx.accounts.token_program.to_account_info(),
            CloseAccount {
                account: ctx.accounts.escrow_nft_account.to_account_info(),
                destination: ctx.accounts.owner.to_account_info(),
                authority: ctx.accounts.sale.to_account_info(),
            },
            signer_seeds,
        );
        close_account(close_ctx)?;
        Ok(())
    }

    // =========================================================================
    // БЛОК 2: АУКЦИОН С ЭСКРОУ ДЛЯ SOL И NFT
    // =========================================================================

    /// 4. Запуск аукциона (блокируем NFT в эскроу)
    pub fn start_auction(
        ctx: Context<StartAuction>,
        min_bid: u64,
        duration_seconds: i64,
    ) -> Result<()> {
        let clock = Clock::get()?;
        let auction = &mut ctx.accounts.auction;

        auction.owner = ctx.accounts.owner.key();
        auction.mint = ctx.accounts.mint.key();
        auction.min_bid = min_bid;
        auction.highest_bid = 0;
        auction.highest_bidder = None;
        auction.end_time = clock.unix_timestamp + duration_seconds;
        auction.bump = ctx.bumps.auction;
        auction.escrow_bump = ctx.bumps.sol_escrow;

        let cpi_ctx = CpiContext::new(
            ctx.accounts.token_program.to_account_info(),
            TokenTransfer {
                from: ctx.accounts.owner_nft_account.to_account_info(),
                to: ctx.accounts.escrow_nft_account.to_account_info(),
                authority: ctx.accounts.owner.to_account_info(),
            },
        );
        token_transfer(cpi_ctx, 1)?;
        Ok(())
    }

    /// 5. Сделать ставку (блокируем SOL в эскроу и возвращаем деньги прошлому лидеру)
    pub fn place_bid(ctx: Context<PlaceBid>, bid_amount: u64) -> Result<()> {
        let clock = Clock::get()?;
        let auction = &mut ctx.accounts.auction;

        require!(clock.unix_timestamp < auction.end_time, MarketError::AuctionEnded);
        require!(bid_amount >= auction.min_bid, MarketError::BidTooLow);
        require!(bid_amount > auction.highest_bid, MarketError::BidTooLow);
if let Some(prev_bidder_key) = auction.highest_bidder {
let prev_bidder_acc = ctx.accounts.previous_bidder.to_account_info();
require_keys_eq!(
prev_bidder_acc.key(),
prev_bidder_key,
MarketError::InvalidPreviousBidder
);
**ctx.accounts.sol_escrow.to_account_info().try_borrow_mut_lamports()? -=
auction.highest_bid;
**prev_bidder_acc.try_borrow_mut_lamports()? += auction.highest_bid;
}
let cpi_ctx = CpiContext::new(
ctx.accounts.system_program.to_account_info(),
SolTransfer {
from: ctx.accounts.bidder.to_account_info(),
to: ctx.accounts.sol_escrow.to_account_info(),
},
);
sol_transfer(cpi_ctx, bid_amount)?;
auction.highest_bid = bid_amount;
auction.highest_bidder = Some(ctx.accounts.bidder.key());
Ok(())
}
/// 6. Отмена аукциона (разрешена, только если еще не было ставок)
pub fn cancel_auction(ctx: Context<CancelAuction>) -> Result<()> {
let auction = &ctx.accounts.auction;
require!(auction.highest_bid == 0, MarketError::BidsAlreadyPlaced);
require!(auction.highest_bidder.is_none(), MarketError::BidsAlreadyPlaced);
let mint_key = auction.mint;
let seeds = &[b"auction", mint_key.as_ref(), &[auction.bump]];
let signer_seeds = &[&seeds[..]];
let transfer_ctx = CpiContext::new_with_signer(
ctx.accounts.token_program.to_account_info(),
TokenTransfer {
from: ctx.accounts.escrow_nft_account.to_account_info(),
to: ctx.accounts.owner_nft_account.to_account_info(),
authority: ctx.accounts.auction.to_account_info(),
},
signer_seeds,
);
token_transfer(transfer_ctx, 1)?;
let close_ctx = CpiContext::new_with_signer(
ctx.accounts.token_program.to_account_info(),
CloseAccount {
account: ctx.accounts.escrow_nft_account.to_account_info(),
destination: ctx.accounts.owner.to_account_info(),
authority: ctx.accounts.auction.to_account_info(),
},
signer_seeds,
);
close_account(close_ctx)?;
Ok(())
}
/// 7. Завершить аукцион (выплата роялти и остатка продавцу, перевод NFT победителю)
pub fn end_auction<'info>(ctx: Context<'_, '_, '_, 'info, EndAuction<'info>>) -> Result<()> {
let clock = Clock::get()?;
let auction = &ctx.accounts.auction;
require!(clock.unix_timestamp >= auction.end_time, MarketError::AuctionStillActive);
let winner_key = auction.highest_bidder.ok_or(MarketError::NoBids)?;
require_keys_eq!(ctx.accounts.winner.key(), winner_key, MarketError::InvalidWinner);
let total_bid = auction.highest_bid;
// 1. Выплачиваем роялти создателям из PDA sol_escrow
let royalty_paid = distribute_royalties(
&ctx.accounts.metadata.to_account_info(),
&auction.mint,
total_bid,
&ctx.accounts.sol_escrow.to_account_info(),
true,
ctx.remaining_accounts,
&ctx.accounts.system_program.to_account_info(),
)?;
// 2. Остаток из sol_escrow переводим продавцу
let seller_amount = total_bid.saturating_sub(royalty_paid);
if seller_amount > 0 {
**ctx.accounts.sol_escrow.to_account_info().try_borrow_mut_lamports()? -= seller_amount;
**ctx.accounts.owner.to_account_info().try_borrow_mut_lamports()? += seller_amount;
}
// 3. Переводим NFT победителю
let mint_key = auction.mint;
let seeds = &[b"auction", mint_key.as_ref(), &[auction.bump]];
let signer_seeds = &[&seeds[..]];
let token_cpi_ctx = CpiContext::new_with_signer(
ctx.accounts.token_program.to_account_info(),
TokenTransfer {
from: ctx.accounts.escrow_nft_account.to_account_info(),
to: ctx.accounts.winner_nft_account.to_account_info(),
authority: ctx.accounts.auction.to_account_info(),
},
signer_seeds,
);
token_transfer(token_cpi_ctx, 1)?;
// 4. Закрываем аккаунт эскроу NFT
let close_ctx = CpiContext::new_with_signer(
ctx.accounts.token_program.to_account_info(),
CloseAccount {
account: ctx.accounts.escrow_nft_account.to_account_info(),
destination: ctx.accounts.owner.to_account_info(),
authority: ctx.accounts.auction.to_account_info(),
},
signer_seeds,
);
close_account(close_ctx)?;
Ok(())
}
}
// =============================================================================
// СТРУКТУРЫ ДАННЫХ И КОНТЕКСТЫ АККАУНТОВ
// =============================================================================
#[account]
pub struct Sale {
pub owner: Pubkey,
pub mint: Pubkey,
pub price: u64,
pub bump: u8,
}
#[account]
pub struct Auction {
pub owner: Pubkey,
pub mint: Pubkey,
pub min_bid: u64,
pub highest_bid: u64,
pub highest_bidder: Option<Pubkey>,
pub end_time: i64,
pub bump: u8,
pub escrow_bump: u8,
}
#[derive(Accounts)]
pub struct ListNFT<'info> {
#[account(mut)]
pub owner: Signer<'info>,
pub mint: Account<'info, Mint>,
#[account(
mut,
associated_token::mint = mint,
associated_token::authority = owner
)]
pub owner_nft_account: Account<'info, TokenAccount>,
#[account(
init,
payer = owner,
space = 8 + 32 + 32 + 8 + 1,
seeds = [b"sale", mint.key().as_ref()],
bump
)]
pub sale: Account<'info, Sale>,
#[account(
init,
payer = owner,
associated_token::mint = mint,
associated_token::authority = sale
)]
pub escrow_nft_account: Account<'info, TokenAccount>,
pub token_program: Program<'info, Token>,
pub associated_token_program: Program<'info, AssociatedToken>,
pub system_program: Program<'info, System>,
}
#[derive(Accounts)]
pub struct BuyNFT<'info> {
#[account(mut)]
pub buyer: Signer<'info>,
/// CHECK: Адрес продавца проверяется через поле sale.owner
#[account(mut, address = sale.owner)]
pub owner: UncheckedAccount<'info>,
pub mint: Account<'info, Mint>,
#[account(
mut,
close = owner,
seeds = [b"sale", mint.key().as_ref()],
bump = sale.bump
)]
pub sale: Account<'info, Sale>,
#[account(
mut,
associated_token::mint = mint,
associated_token::authority = sale
)]
pub escrow_nft_account: Account<'info, TokenAccount>,
#[account(
init_if_needed,
payer = buyer,
associated_token::mint = mint,
associated_token::authority = buyer
)]
pub buyer_nft_account: Account<'info, TokenAccount>,
/// CHECK: PDA метаданных Metaplex, проверяется внутри distribute_royalties
pub metadata: UncheckedAccount<'info>,
pub token_program: Program<'info, Token>,
pub associated_token_program: Program<'info, AssociatedToken>,
pub system_program: Program<'info, System>,
}
#[derive(Accounts)]
pub struct CancelListing<'info> {
#[account(mut)]
pub owner: Signer<'info>,
pub mint: Account<'info, Mint>,
#[account(
mut,
has_one = owner,
has_one = mint,
close = owner,
seeds = [b"sale", mint.key().as_ref()],
bump = sale.bump
)]
pub sale: Account<'info, Sale>,
#[account(
mut,
associated_token::mint = mint,
associated_token::authority = sale
)]
pub escrow_nft_account: Account<'info, TokenAccount>,
#[account(
init_if_needed,
payer = owner,
associated_token::mint = mint,
associated_token::authority = owner
)]
pub owner_nft_account: Account<'info, TokenAccount>,
pub token_program: Program<'info, Token>,
pub associated_token_program: Program<'info, AssociatedToken>,
pub system_program: Program<'info, System>,
}
#[derive(Accounts)]
pub struct StartAuction<'info> {
#[account(mut)]
pub owner: Signer<'info>,
pub mint: Account<'info, Mint>,
#[account(
mut,
associated_token::mint = mint,
associated_token::authority = owner
)]
pub owner_nft_account: Account<'info, TokenAccount>,
#[account(
init,
payer = owner,
space = 8 + 32 + 32 + 8 + 8 + 33 + 8 + 1 + 1,
seeds = [b"auction", mint.key().as_ref()],
bump
)]
pub auction: Account<'info, Auction>,
/// CHECK: Пустой PDA-аккаунт, используемый как сейф для хранения SOL
#[account(
mut,
seeds = [b"sol_escrow", mint.key().as_ref()],
bump
)]
pub sol_escrow: UncheckedAccount<'info>,
#[account(
init,
payer = owner,
associated_token::mint = mint,
associated_token::authority = auction
)]
pub escrow_nft_account: Account<'info, TokenAccount>,
pub token_program: Program<'info, Token>,
pub associated_token_program: Program<'info, AssociatedToken>,
pub system_program: Program<'info, System>,
}
#[derive(Accounts)]
pub struct PlaceBid<'info> {
#[account(mut)]
pub bidder: Signer<'info>,
pub mint: Account<'info, Mint>,
#[account(
mut,
seeds = [b"auction", mint.key().as_ref()],
bump = auction.bump
)]
pub auction: Account<'info, Auction>,
/// CHECK: PDA-сейф для хранения SOL
#[account(
mut,
seeds = [b"sol_escrow", mint.key().as_ref()],
bump = auction.escrow_bump
)]
pub sol_escrow: UncheckedAccount<'info>,
/// CHECK: Кошелек предыдущего лидера для возврата ставки
#[account(mut)]
pub previous_bidder: UncheckedAccount<'info>,
pub system_program: Program<'info, System>,
}
#[derive(Accounts)]
pub struct CancelAuction<'info> {
#[account(mut)]
pub owner: Signer<'info>,
pub mint: Account<'info, Mint>,
#[account(
mut,
has_one = owner,
has_one = mint,
close = owner,
seeds = [b"auction", mint.key().as_ref()],
bump = auction.bump
)]
pub auction: Account<'info, Auction>,
#[account(
mut,
associated_token::mint = mint,
associated_token::authority = auction
)]
pub escrow_nft_account: Account<'info, TokenAccount>,
#[account(
init_if_needed,
payer = owner,
associated_token::mint = mint,
associated_token::authority = owner
)]
pub owner_nft_account: Account<'info, TokenAccount>,
pub token_program: Program<'info, Token>,
pub associated_token_program: Program<'info, AssociatedToken>,
pub system_program: Program<'info, System>,
}
#[derive(Accounts)]
pub struct EndAuction<'info> {
#[account(mut)]
pub caller: Signer<'info>,
/// CHECK: Владелец NFT, получает SOL
#[account(mut, address = auction.owner)]
pub owner: UncheckedAccount<'info>,
/// CHECK: Победитель аукциона, получает NFT
#[account(mut)]
pub winner: UncheckedAccount<'info>,
pub mint: Account<'info, Mint>,
#[account(
mut,
close = owner,
seeds = [b"auction", mint.key().as_ref()],
bump = auction.bump
)]
pub auction: Account<'info, Auction>,
/// CHECK: PDA-сейф с заблокированными SOL
#[account(
mut,
seeds = [b"sol_escrow", mint.key().as_ref()],
bump = auction.escrow_bump
)]
pub sol_escrow: UncheckedAccount<'info>,
#[account(
mut,
associated_token::mint = mint,
associated_token::authority = auction
)]
pub escrow_nft_account: Account<'info, TokenAccount>,
#[account(
init_if_needed,
payer = caller,
associated_token::mint = mint,
associated_token::authority = winner
)]
pub winner_nft_account: Account<'info, TokenAccount>,
/// CHECK: PDA метаданных Metaplex, проверяется внутри distribute_royalties
pub metadata: UncheckedAccount<'info>,
pub token_program: Program<'info, Token>,
pub associated_token_program: Program<'info, AssociatedToken>,
pub system_program: Program<'info, System>,
}
#[error_code]
pub enum MarketError {
#[msg("Цена должна быть больше нуля")]
InvalidPrice,
#[msg("Ставка ниже минимальной или текущей максимальной")]
BidTooLow,
#[msg("Аукцион уже завершен")]
AuctionEnded,
#[msg("Аукцион еще не закончился")]
AuctionStillActive,
#[msg("На аукционе не было ставок")]
NoBids,
#[msg("Передан неверный аккаунт предыдущего лидера")]
InvalidPreviousBidder,
#[msg("Передан неверный аккаунт победителя")]
InvalidWinner,
#[msg("Нельзя отменить аукцион, на который уже сделаны ставки")]
BidsAlreadyPlaced,
#[msg("Передан некорректный аккаунт метаданных Metaplex")]
InvalidMetadataAccount,
#[msg("В remaining_accounts переданы не все кошельки создателей")]
MissingCreatorAccounts,
#[msg("Адрес создателя не совпадает с метаданными NFT")]
InvalidCreatorAccount,
}
