#[cfg(test)]
mod tests {
    use anchor_client::{
        solana_sdk::{
            commitment_config::CommitmentConfig,
            instruction::AccountMeta,
            native_token::LAMPORTS_PER_SOL,
            pubkey::Pubkey,
            signature::{Keypair, Signer},
            system_program,
        },
        Client, Cluster, Program,
    };
    use anchor_spl::{
        associated_token::{get_associated_token_address, ID as ASSOCIATED_TOKEN_PROGRAM_ID},
        token::ID as TOKEN_PROGRAM_ID,
    };
    use mpl_token_metadata::ID as METADATA_PROGRAM_ID;
    use std::rc::Rc;
    use std::thread;
    use std::time::Duration;

    use nft_marketplace::{accounts as market_accounts, instruction as market_ix, Auction};
    use nft_minter::{accounts as minter_accounts, instruction as minter_ix};

    /// Вспомогательная функция для пополнения тестовых кошельков через airdrop
    fn airdrop(program: &Program<Rc<Keypair>>, pubkey: &Pubkey, amount_sol: u64) {
        let rpc = program.rpc();
        let sig = rpc
            .request_airdrop(pubkey, amount_sol * LAMPORTS_PER_SOL)
            .expect("Ошибка запроса airdrop");
        while !rpc.confirm_transaction(&sig).unwrap_or(false) {
            thread::sleep(Duration::from_millis(200));
        }
    }

    #[test]
    fn test_full_nft_lifecycle_with_royalties() -> anyhow::Result<()> {
        // 1. Инициализация участников:
        // admin — создатель коллекции (получает 5% роялти со всех продаж)
        // buyer1 — первый покупатель и продавец на аукционе
        // buyer2 — победитель аукциона
        let admin = Rc::new(Keypair::new());
        let buyer1 = Rc::new(Keypair::new());
        let buyer2 = Rc::new(Keypair::new());

        let minter_id = nft_minter::ID;
        let market_id = nft_marketplace::ID;

        let admin_client = Client::new_with_options(
            Cluster::Localnet,
            admin.clone(),
            CommitmentConfig::confirmed(),
        );
        let minter_prog = admin_client.program(minter_id)?;
        let market_prog_admin = admin_client.program(market_id)?;

        airdrop(&minter_prog, &admin.pubkey(), 10);
        airdrop(&minter_prog, &buyer1.pubkey(), 10);
        airdrop(&minter_prog, &buyer2.pubkey(), 10);

        // =====================================================================
        // ЭТАП 1: ИНИЦИАЛИЗАЦИЯ И МИНТ NFT С 5% РОЯЛТИ
        // =====================================================================
        let (config_pda, _) = Pubkey::find_program_address(&[b"config"], &minter_id);

        minter_prog
            .request()
            .accounts(minter_accounts::Initialize {
                admin: admin.pubkey(),
                config: config_pda,
                system_program: system_program::ID,
            })
            .args(minter_ix::Initialize {
                public_mint_enabled: false,
            })
            .send()?;

        let mint = Keypair::new();
        let admin_ata = get_associated_token_address(&admin.pubkey(), &mint.pubkey());

        let (metadata_pda, _) = Pubkey::find_program_address(
            &[b"metadata", METADATA_PROGRAM_ID.as_ref(), mint.pubkey().as_ref()],
            &METADATA_PROGRAM_ID,
        );
        let (master_edition_pda, _) = Pubkey::find_program_address(
            &[
                b"metadata",
                METADATA_PROGRAM_ID.as_ref(),
                mint.pubkey().as_ref(),
                b"edition",
            ],
            &METADATA_PROGRAM_ID,
        );

        minter_prog
            .request()
            .accounts(minter_accounts::MintNFT {
                payer: admin.pubkey(),
                config: config_pda,
                whitelist_entry: None,
                mint: mint.pubkey(),
                token_account: admin_ata,
                metadata: metadata_pda,
                master_edition: master_edition_pda,
                token_program: TOKEN_PROGRAM_ID,
                associated_token_program: ASSOCIATED_TOKEN_PROGRAM_ID,
                token_metadata_program: METADATA_PROGRAM_ID,
                system_program: system_program::ID,
            })
            .args(minter_ix::MintNft {
                name: "Cyber Rust #1".to_string(),
                symbol: "CRST".to_string(),
                uri: "https://example.com".to_string(),
                seller_fee_basis_points: 500, // 5% роялти для admin
            })
            .signer(&mint)
            .send()?;

        let balance = minter_prog.rpc().get_token_account_balance(&admin_ata)?;
        assert_eq!(balance.amount, "1");
        println!("✅ Этап 1 пройден: NFT сминчен с 5% роялти для {}", admin.pubkey());

        // =====================================================================
        // ЭТАП 2: ЛИСТИНГ И ОТМЕНА ЛОТА
        // =====================================================================
        let (sale_pda, _) =
            Pubkey::find_program_address(&[b"sale", mint.pubkey().as_ref()], &market_id);
        let sale_escrow_ata = get_associated_token_address(&sale_pda, &mint.pubkey());

        market_prog_admin
            .request()
            .accounts(market_accounts::ListNFT {
                owner: admin.pubkey(),
                mint: mint.pubkey(),
                owner_nft_account: admin_ata,
                sale: sale_pda,
                escrow_nft_account: sale_escrow_ata,
                token_program: TOKEN_PROGRAM_ID,
                associated_token_program: ASSOCIATED_TOKEN_PROGRAM_ID,
                system_program: system_program::ID,
            })
            .args(market_ix::ListNft {
                price: 2 * LAMPORTS_PER_SOL,
            })
            .send()?;

        market_prog_admin
            .request()
            .accounts(market_accounts::CancelListing {
                owner: admin.pubkey(),
                mint: mint.pubkey(),
                sale: sale_pda,
                escrow_nft_account: sale_escrow_ata,
                owner_nft_account: admin_ata,
                token_program: TOKEN_PROGRAM_ID,
                associated_token_program: ASSOCIATED_TOKEN_PROGRAM_ID,
                system_program: system_program::ID,
            })
            .args(market_ix::CancelListing {})
            .send()?;

        println!("✅ Этап 2 пройден: Листинг создан и отменен");

        // =====================================================================
        // ЭТАП 3: ПРЯМАЯ ПОКУПКА С ВЫПЛАТОЙ РОЯЛТИ
        // =====================================================================
        let sale_price = 2 * LAMPORTS_PER_SOL;
        market_prog_admin
            .request()
            .accounts(market_accounts::ListNFT {
                owner: admin.pubkey(),
                mint: mint.pubkey(),
                owner_nft_account: admin_ata,
                sale: sale_pda,
                escrow_nft_account: sale_escrow_ata,
                token_program: TOKEN_PROGRAM_ID,
                associated_token_program: ASSOCIATED_TOKEN_PROGRAM_ID,
                system_program: system_program::ID,
            })
            .args(market_ix::ListNft { price: sale_price })
            .send()?;

        let buyer1_client = Client::new_with_options(
            Cluster::Localnet,
            buyer1.clone(),
            CommitmentConfig::confirmed(),
        );
        let market_prog_b1 = buyer1_client.program(market_id)?;
        let buyer1_ata = get_associated_token_address(&buyer1.pubkey(), &mint.pubkey());

        let admin_sol_before_sale = market_prog_b1.rpc().get_balance(&admin.pubkey())?;

        // Передаем кошелек создателя (admin) в remaining_accounts
        let creator_accounts = vec![AccountMeta::new(admin.pubkey(), false)];

        market_prog_b1
            .request()
            .accounts(market_accounts::BuyNFT {
                buyer: buyer1.pubkey(),
                owner: admin.pubkey(),
                mint: mint.pubkey(),
                sale: sale_pda,
                escrow_nft_account: sale_escrow_ata,
                buyer_nft_account: buyer1_ata,
                metadata: metadata_pda,
                token_program: TOKEN_PROGRAM_ID,
                associated_token_program: ASSOCIATED_TOKEN_PROGRAM_ID,
                system_program: system_program::ID,
            })
            .accounts(creator_accounts.clone())
            .args(market_ix::BuyNft {})
            .send()?;

        let b1_nft_bal = market_prog_b1.rpc().get_token_account_balance(&buyer1_ata)?;
        assert_eq!(b1_nft_bal.amount, "1");

        let admin_sol_after_sale = market_prog_b1.rpc().get_balance(&admin.pubkey())?;
        assert!(admin_sol_after_sale >= admin_sol_before_sale + sale_price);
        println!("✅ Этап 3 пройден: Прямая покупка с проверкой роялти выполнена");

        // =====================================================================
        // ЭТАП 4: ВТОРИЧНЫЙ АУКЦИОН (BUYER 1 ПРОДАЕТ BUYER 2, ADMIN ПОЛУЧАЕТ 5% РОЯЛТИ)
        // =====================================================================
        let (auction_pda, _) =
            Pubkey::find_program_address(&[b"auction", mint.pubkey().as_ref()], &market_id);
        let (sol_escrow_pda, _) =
            Pubkey::find_program_address(&[b"sol_escrow", mint.pubkey().as_ref()], &market_id);
        let auction_escrow_ata = get_associated_token_address(&auction_pda, &mint.pubkey());

        // Buyer 1 выставляет купленный NFT на аукцион
        market_prog_b1
            .request()
            .accounts(market_accounts::StartAuction {
                owner: buyer1.pubkey(),
                mint: mint.pubkey(),
                owner_nft_account: buyer1_ata,
                auction: auction_pda,
                sol_escrow: sol_escrow_pda,
                escrow_nft_account: auction_escrow_ata,
                token_program: TOKEN_PROGRAM_ID,
                associated_token_program: ASSOCIATED_TOKEN_PROGRAM_ID,
                system_program: system_program::ID,
})
.args(market_ix::StartAuction {
min_bid: 1 * LAMPORTS_PER_SOL,
duration_seconds: 3,
})
.send()?;
// Buyer 2 делает победную ставку в размере 4 SOL
let buyer2_client = Client::new_with_options(
Cluster::Localnet,
buyer2.clone(),
CommitmentConfig::confirmed(),
);
let market_prog_b2 = buyer2_client.program(market_id)?;
let winning_bid = 4 * LAMPORTS_PER_SOL;
market_prog_b2
.request()
.accounts(market_accounts::PlaceBid {
bidder: buyer2.pubkey(),
mint: mint.pubkey(),
auction: auction_pda,
sol_escrow: sol_escrow_pda,
previous_bidder: buyer2.pubkey(),
system_program: system_program::ID,
})
.args(market_ix::PlaceBid {
bid_amount: winning_bid,
})
.send()?;
// Ждем завершения аукциона
thread::sleep(Duration::from_secs(4));
// Фиксируем балансы создателя (admin) и продавца (buyer1) до завершения аукциона
let creator_bal_before = market_prog_b2.rpc().get_balance(&admin.pubkey())?;
let seller_bal_before = market_prog_b2.rpc().get_balance(&buyer1.pubkey())?;
let buyer2_ata = get_associated_token_address(&buyer2.pubkey(), &mint.pubkey());
market_prog_b2
.request()
.accounts(market_accounts::EndAuction {
caller: buyer2.pubkey(),
owner: buyer1.pubkey(),
winner: buyer2.pubkey(),
mint: mint.pubkey(),
auction: auction_pda,
sol_escrow: sol_escrow_pda,
escrow_nft_account: auction_escrow_ata,
winner_nft_account: buyer2_ata,
metadata: metadata_pda,
token_program: TOKEN_PROGRAM_ID,
associated_token_program: ASSOCIATED_TOKEN_PROGRAM_ID,
system_program: system_program::ID,
})
.accounts(creator_accounts)
.args(market_ix::EndAuction {})
.send()?;
// 1. Проверяем, что NFT перешел к Buyer 2
let b2_nft_bal = market_prog_b2.rpc().get_token_account_balance(&buyer2_ata)?;
assert_eq!(b2_nft_bal.amount, "1");
// 2. Проверяем выплату 5% роялти создателю (admin): 5% от 4 SOL = 0.2 SOL
let expected_royalty = (winning_bid * 500) / 10_000;
let creator_bal_after = market_prog_b2.rpc().get_balance(&admin.pubkey())?;
assert_eq!(
creator_bal_after,
creator_bal_before + expected_royalty,
"Создатель должен получить ровно 5% роялти"
);
// 3. Проверяем выплату продавцу (buyer1): 95% от 4 SOL = 3.8 SOL + возврат rent
let expected_seller_payout = winning_bid - expected_royalty;
let seller_bal_after = market_prog_b2.rpc().get_balance(&buyer1.pubkey())?;
assert!(
seller_bal_after >= seller_bal_before + expected_seller_payout,
"Продавец должен получить 95% от ставки плюс rent"
);
// 4. Проверяем, что PDA аукциона закрыт
assert!(market_prog_b2.account::(auction_pda).is_err());
println!(
"✅ Этап 4 пройден: Создатель получил {:.2} SOL роялти, продавец получил {:.2} SOL",
expected_royalty as f64 / LAMPORTS_PER_SOL as f64,
expected_seller_payout as f64 / LAMPORTS_PER_SOL as f64
);
Ok(())
}
}
