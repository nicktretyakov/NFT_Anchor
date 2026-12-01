use anchor_client::{
    solana_sdk::{
        commitment_config::CommitmentConfig,
        instruction::AccountMeta,
        native_token::LAMPORTS_PER_SOL,
        pubkey::Pubkey,
        signature::{read_keypair_file, Keypair, Signer},
        system_program,
    },
    Client, Cluster, Program,
};
use anchor_spl::{
    associated_token::{get_associated_token_address, ID as ASSOCIATED_TOKEN_PROGRAM_ID},
    token::ID as TOKEN_PROGRAM_ID,
};
use anyhow::{anyhow, Context, Result};
use dialoguer::{theme::ColorfulTheme, Confirm, Input, Select};
use mpl_token_metadata::{accounts::Metadata, ID as METADATA_PROGRAM_ID};
use std::rc::Rc;
use std::str::FromStr;

use nft_marketplace::{accounts as market_accounts, instruction as market_ix, Auction, Sale};
use nft_minter::{accounts as minter_accounts, instruction as minter_ix, CollectionConfig};

fn main() -> Result<()> {
    let theme = ColorfulTheme::default();

    // 1. Выбор кластера Solana
    let clusters = vec!["Localnet (http://127.0.0.1:8899)", "Devnet", "Mainnet"];
    let cluster_idx = Select::with_theme(&theme)
        .with_prompt("Выберите сеть Solana")
        .items(&clusters)
        .default(0)
        .interact()?;

    let cluster = match cluster_idx {
        0 => Cluster::Localnet,
        1 => Cluster::Devnet,
        _ => Cluster::Mainnet,
    };

    // 2. Загрузка локального кошелька
    let default_wallet = shellexpand::tilde("~/.config/solana/id.json").to_string();
    let wallet_path: String = Input::with_theme(&theme)
        .with_prompt("Путь к файлу кошелька (Keypair JSON)")
        .default(default_wallet)
        .interact_text()?;

    let payer = Rc::new(
        read_keypair_file(&wallet_path)
            .map_err(|e| anyhow!("Не удалось прочитать кошелек {}: {}", wallet_path, e))?,
    );

    // 3. Инициализация клиентов Anchor
    let client = Client::new_with_options(
        cluster,
        payer.clone(),
        CommitmentConfig::confirmed(),
    );

    let minter_prog = client.program(nft_minter::ID)?;
    let market_prog = client.program(nft_marketplace::ID)?;

    println!("\n🔑 Активный кошелек: {}", payer.pubkey());
    print_balance(&minter_prog, &payer.pubkey());

    // 4. Интерактивное меню
    let menu_items = vec![
        "1. [Admin] Инициализировать контракт минта",
        "2. [Admin] Добавить кошелек в Whitelist",
        "3. [Mint]  Сминтить новый NFT (Metaplex)",
        "4. [Shop]  Выставить NFT на продажу (List)",
        "5. [Shop]  Купить NFT с выплатой роялти (Buy)",
        "6. [Shop]  Отменить продажу NFT (Cancel Listing)",
        "7. [Auc]   Создать аукцион (Start Auction)",
        "8. [Auc]   Сделать ставку на аукционе (Place Bid)",
        "9. [Auc]   Отменить аукцион без ставок (Cancel Auction)",
        "10. [Auc]  Завершить аукцион с выплатой роялти (End Auction)",
        "11. Показать баланс SOL",
        "0. Выход",
    ];

    loop {
        println!("\n--------------------------------------------------");
        let selection = Select::with_theme(&theme)
            .with_prompt("Выберите действие")
            .items(&menu_items)
            .default(0)
            .interact()?;

        let res = match selection {
            0 => handle_initialize(&theme, &minter_prog, &payer),
            1 => handle_add_whitelist(&theme, &minter_prog, &payer),
            2 => handle_mint_nft(&theme, &minter_prog, &payer),
            3 => handle_list_nft(&theme, &market_prog, &payer),
            4 => handle_buy_nft(&theme, &market_prog, &payer),
            5 => handle_cancel_listing(&theme, &market_prog, &payer),
            6 => handle_start_auction(&theme, &market_prog, &payer),
            7 => handle_place_bid(&theme, &market_prog, &payer),
            8 => handle_cancel_auction(&theme, &market_prog, &payer),
            9 => handle_end_auction(&theme, &market_prog, &payer),
            10 => {
                print_balance(&minter_prog, &payer.pubkey());
                Ok(())
            }
            _ => {
                println!("Выход из CLI...");
                break;
            }
        };

        if let Err(err) = res {
            eprintln!("❌ Ошибка выполнения: {:#}", err);
        }
    }

    Ok(())
}

// =============================================================================
// ВСПОМОГАТЕЛЬНЫЕ ФУНКЦИИ
// =============================================================================

fn print_balance(prog: &Program<Rc<Keypair>>, pubkey: &Pubkey) {
    match prog.rpc().get_balance(pubkey) {
        Ok(lamports) => println!("💰 Баланс: {:.4} SOL", lamports as f64 / LAMPORTS_PER_SOL as f64),
        Err(e) => eprintln!("Не удалось получить баланс: {}", e),
    }
}

fn prompt_pubkey(theme: &ColorfulTheme, prompt: &str) -> Result<Pubkey> {
    let raw: String = Input::with_theme(theme).with_prompt(prompt).interact_text()?;
    Pubkey::from_str(raw.trim()).context("Некорректный формат Pubkey (Base58)")
}

fn sol_to_lamports(sol: f64) -> u64 {
    (sol * LAMPORTS_PER_SOL as f64).round() as u64
}

/// Извлекает кошельки создателей из PDA метаданных Metaplex для передачи в remaining_accounts
fn fetch_creator_metas(prog: &Program<Rc<Keypair>>, metadata_pda: &Pubkey) -> Result<Vec<AccountMeta>> {
    let metadata_account = prog
        .rpc()
        .get_account(metadata_pda)
        .context("Не найден аккаунт метаданных Metaplex")?;
    let metadata = Metadata::from_bytes(&metadata_account.data)
        .map_err(|e| anyhow!("Ошибка парсинга метаданных: {}", e))?;

    let mut metas = Vec::new();
    if let Some(creators) = metadata.creators {
        for creator in creators {
            metas.push(AccountMeta::new(creator.address, false));
        }
    }
    Ok(metas)
}

// =============================================================================
// ОБРАБОТЧИКИ КОМАНД МИНТА И WHITELIST
// =============================================================================

fn handle_initialize(theme: &ColorfulTheme, prog: &Program<Rc<Keypair>>, payer: &Keypair) -> Result<()> {
    let public_mint = Confirm::with_theme(theme)
        .with_prompt("Разрешить публичный минт (без Whitelist)?")
        .default(false)
        .interact()?;

    let (config_pda, _) = Pubkey::find_program_address(&[b"config"], &prog.id());

    let sig = prog
        .request()
        .accounts(minter_accounts::Initialize {
            admin: payer.pubkey(),
            config: config_pda,
            system_program: system_program::ID,
        })
        .args(minter_ix::Initialize {
            public_mint_enabled: public_mint,
        })
        .send()?;

    println!("✅ Контракт инициализирован! Config PDA: {}", config_pda);
    println!("🔗 Транзакция: {}", sig);
    Ok(())
}

fn handle_add_whitelist(theme: &ColorfulTheme, prog: &Program<Rc<Keypair>>, payer: &Keypair) -> Result<()> {
    let user_pubkey = prompt_pubkey(theme, "Введите адрес кошелька для добавления в Whitelist")?;
    let (config_pda, _) = Pubkey::find_program_address(&[b"config"], &prog.id());
    let (wl_pda, _) = Pubkey::find_program_address(&[b"whitelist", user_pubkey.as_ref()], &prog.id());

    let sig = prog
        .request()
        .accounts(minter_accounts::AddToWhitelist {
            admin: payer.pubkey(),
            config: config_pda,
            whitelist_entry: wl_pda,
            system_program: system_program::ID,
        })
        .args(minter_ix::AddToWhitelist { user: user_pubkey })
        .send()?;

    println!("✅ Адрес {} добавлен в Whitelist!", user_pubkey);
    println!("🔗 Транзакция: {}", sig);
    Ok(())
}

fn handle_mint_nft(theme: &ColorfulTheme, prog: &Program<Rc<Keypair>>, payer: &Keypair) -> Result<()> {
    let name: String = Input::with_theme(theme)
        .with_prompt("Название NFT")
        .default("Rust Artifact #1".into())
        .interact_text()?;

    let symbol: String = Input::with_theme(theme)
        .with_prompt("Символ коллекции")
        .default("RART".into())
        .interact_text()?;

    let uri: String = Input::with_theme(theme)
        .with_prompt("URI JSON-метаданных")
        .default("https://arweave.net".into())
        .interact_text()?;

    let royalty_pct: f64 = Input::with_theme(theme)
        .with_prompt("Роялти создателя в % (например, 5.0)")
        .default(5.0)
        .interact_text()?;
    let basis_points = (royalty_pct * 100.0).round() as u16;

    let (config_pda, _) = Pubkey::find_program_address(&[b"config"], &prog.id());
    let config_data: CollectionConfig = prog
        .account(config_pda)
        .context("Контракт еще не инициализирован (выполните пункт 1)")?;

    // Если минтит не админ, автоматически подставляем PDA записи в белом списке
    let whitelist_entry = if payer.pubkey() == config_data.admin {
        None
    } else {
        let (wl_pda, _) = Pubkey::find_program_address(&[b"whitelist", payer.pubkey().as_ref()], &prog.id());
        Some(wl_pda)
    };

    let mint = Keypair::new();
    let token_ata = get_associated_token_address(&payer.pubkey(), &mint.pubkey());

    let (metadata_pda, _) = Pubkey::find_program_address(
        &[b"metadata", METADATA_PROGRAM_ID.as_ref(), mint.pubkey().as_ref()],
        &METADATA_PROGRAM_ID,
    );
    let (master_edition_pda, _) = Pubkey::find_program_address(
        &[b"metadata", METADATA_PROGRAM_ID.as_ref(), mint.pubkey().as_ref(), b"edition"],
        &METADATA_PROGRAM_ID,
    );

    println!("⏳ Отправка транзакции минта...");
    let sig = prog
        .request()
        .accounts(minter_accounts::MintNFT {
            payer: payer.pubkey(),
            config: config_pda,
            whitelist_entry,
            mint: mint.pubkey(),
            token_account: token_ata,
            metadata: metadata_pda,
            master_edition: master_edition_pda,
            token_program: TOKEN_PROGRAM_ID,
            associated_token_program: ASSOCIATED_TOKEN_PROGRAM_ID,
            token_metadata_program: METADATA_PROGRAM_ID,
system_program: system_program::ID,
})
.args(minter_ix::MintNft {
name,
symbol,
uri,
seller_fee_basis_points: basis_points,
})
.signer(&mint)
.send()?;
println!("🎉 NFT успешно выпущен!");
println!("🆔 Mint Address: {}", mint.pubkey());
println!("🔗 Транзакция:   {}", sig);
Ok(())
}
// =============================================================================
// ОБРАБОТЧИКИ КОМАНД МАРКЕТПЛЕЙСА И АУКЦИОНА
// =============================================================================
fn handle_list_nft(theme: &ColorfulTheme, prog: &Program<Rc<Keypair>>, payer: &Keypair) -> Result<()> {
let mint = prompt_pubkey(theme, "Введите Mint Address вашего NFT")?;
let price_sol: f64 = Input::with_theme(theme).with_prompt("Цена продажи в SOL").interact_text()?;
let owner_ata = get_associated_token_address(&payer.pubkey(), &mint);
let (sale_pda, _) = Pubkey::find_program_address(&[b"sale", mint.as_ref()], &prog.id());
let escrow_ata = get_associated_token_address(&sale_pda, &mint);
let sig = prog
.request()
.accounts(market_accounts::ListNFT {
owner: payer.pubkey(),
mint,
owner_nft_account: owner_ata,
sale: sale_pda,
escrow_nft_account: escrow_ata,
token_program: TOKEN_PROGRAM_ID,
associated_token_program: ASSOCIATED_TOKEN_PROGRAM_ID,
system_program: system_program::ID,
})
.args(market_ix::ListNft {
price: sol_to_lamports(price_sol),
})
.send()?;
println!("✅ NFT выставлен на продажу за {} SOL!", price_sol);
println!("🔗 Транзакция: {}", sig);
Ok(())
}
fn handle_buy_nft(theme: &ColorfulTheme, prog: &Program<Rc<Keypair>>, payer: &Keypair) -> Result<()> {
let mint = prompt_pubkey(theme, "Введите Mint Address покупаемого NFT")?;
let (sale_pda, _) = Pubkey::find_program_address(&[b"sale", mint.as_ref()], &prog.id());
let sale_data: Sale = prog.account(sale_pda).context("Активный лот для этого NFT не найден")?;
let price_sol = sale_data.price as f64 / LAMPORTS_PER_SOL as f64;
let confirm = Confirm::with_theme(theme)
.with_prompt(format!("Купить NFT у {} за {:.4} SOL?", sale_data.owner, price_sol))
.default(true)
.interact()?;
if !confirm {
return Ok(());
}
let (metadata_pda, _) = Pubkey::find_program_address(
&[b"metadata", METADATA_PROGRAM_ID.as_ref(), mint.as_ref()],
&METADATA_PROGRAM_ID,
);
let creator_metas = fetch_creator_metas(prog, &metadata_pda)?;
let escrow_ata = get_associated_token_address(&sale_pda, &mint);
let buyer_ata = get_associated_token_address(&payer.pubkey(), &mint);
let sig = prog
.request()
.accounts(market_accounts::BuyNFT {
buyer: payer.pubkey(),
owner: sale_data.owner,
mint,
sale: sale_pda,
escrow_nft_account: escrow_ata,
buyer_nft_account: buyer_ata,
metadata: metadata_pda,
token_program: TOKEN_PROGRAM_ID,
associated_token_program: ASSOCIATED_TOKEN_PROGRAM_ID,
system_program: system_program::ID,
})
.accounts(creator_metas)
.args(market_ix::BuyNft {})
.send()?;
println!("🎉 Покупка успешно завершена! NFT и роялти распределены.");
println!("🔗 Транзакция: {}", sig);
Ok(())
}
fn handle_cancel_listing(theme: &ColorfulTheme, prog: &Program<Rc<Keypair>>, payer: &Keypair) -> Result<()> {
let mint = prompt_pubkey(theme, "Введите Mint Address лота для отмены")?;
let (sale_pda, _) = Pubkey::find_program_address(&[b"sale", mint.as_ref()], &prog.id());
let escrow_ata = get_associated_token_address(&sale_pda, &mint);
let owner_ata = get_associated_token_address(&payer.pubkey(), &mint);
let sig = prog
.request()
.accounts(market_accounts::CancelListing {
owner: payer.pubkey(),
mint,
sale: sale_pda,
escrow_nft_account: escrow_ata,
owner_nft_account: owner_ata,
token_program: TOKEN_PROGRAM_ID,
associated_token_program: ASSOCIATED_TOKEN_PROGRAM_ID,
system_program: system_program::ID,
})
.args(market_ix::CancelListing {})
.send()?;
println!("✅ Лот отменен, NFT возвращен на ваш кошелек!");
println!("🔗 Транзакция: {}", sig);
Ok(())
}
fn handle_start_auction(theme: &ColorfulTheme, prog: &Program<Rc<Keypair>>, payer: &Keypair) -> Result<()> {
let mint = prompt_pubkey(theme, "Введите Mint Address вашего NFT")?;
let min_bid_sol: f64 = Input::with_theme(theme).with_prompt("Минимальная начальная ставка (SOL)").interact_text()?;
let duration_sec: i64 = Input::with_theme(theme)
.with_prompt("Длительность аукциона в секундах")
.default(300)
.interact_text()?;
let owner_ata = get_associated_token_address(&payer.pubkey(), &mint);
let (auction_pda, _) = Pubkey::find_program_address(&[b"auction", mint.as_ref()], &prog.id());
let (sol_escrow_pda, _) = Pubkey::find_program_address(&[b"sol_escrow", mint.as_ref()], &prog.id());
let escrow_ata = get_associated_token_address(&auction_pda, &mint);
let sig = prog
.request()
.accounts(market_accounts::StartAuction {
owner: payer.pubkey(),
mint,
owner_nft_account: owner_ata,
auction: auction_pda,
sol_escrow: sol_escrow_pda,
escrow_nft_account: escrow_ata,
token_program: TOKEN_PROGRAM_ID,
associated_token_program: ASSOCIATED_TOKEN_PROGRAM_ID,
system_program: system_program::ID,
})
.args(market_ix::StartAuction {
min_bid: sol_to_lamports(min_bid_sol),
duration_seconds: duration_sec,
})
.send()?;
println!("✅ Аукцион запущен на {} сек! Мин. ставка: {} SOL", duration_sec, min_bid_sol);
println!("🔗 Транзакция: {}", sig);
Ok(())
}
fn handle_place_bid(theme: &ColorfulTheme, prog: &Program<Rc<Keypair>>, payer: &Keypair) -> Result<()> {
let mint = prompt_pubkey(theme, "Введите Mint Address NFT на аукционе")?;
let (auction_pda, _) = Pubkey::find_program_address(&[b"auction", mint.as_ref()], &prog.id());
let (sol_escrow_pda, _) = Pubkey::find_program_address(&[b"sol_escrow", mint.as_ref()], &prog.id());
let auction_data: Auction = prog.account(auction_pda).context("Активный аукцион для этого NFT не найден")?;
let current_bid_sol = auction_data.highest_bid as f64 / LAMPORTS_PER_SOL as f64;
let min_bid_sol = auction_data.min_bid as f64 / LAMPORTS_PER_SOL as f64;
println!("📊 Текущая ставка: {:.4} SOL | Мин. ставка: {:.4} SOL", current_bid_sol, min_bid_sol);
let bid_sol: f64 = Input::with_theme(theme).with_prompt("Ваша ставка в SOL").interact_text()?;
let previous_bidder = auction_data.highest_bidder.unwrap_or_else(|| payer.pubkey());
let sig = prog
.request()
.accounts(market_accounts::PlaceBid {
bidder: payer.pubkey(),
mint,
auction: auction_pda,
sol_escrow: sol_escrow_pda,
previous_bidder,
system_program: system_program::ID,
})
.args(market_ix::PlaceBid {
bid_amount: sol_to_lamports(bid_sol),
})
.send()?;
println!("✅ Ставка {:.4} SOL принята!", bid_sol);
println!("🔗 Транзакция: {}", sig);
Ok(())
}
fn handle_cancel_auction(theme: &ColorfulTheme, prog: &Program<Rc<Keypair>>, payer: &Keypair) -> Result<()> {
let mint = prompt_pubkey(theme, "Введите Mint Address аукциона для отмены")?;
let (auction_pda, _) = Pubkey::find_program_address(&[b"auction", mint.as_ref()], &prog.id());
let escrow_ata = get_associated_token_address(&auction_pda, &mint);
let owner_ata = get_associated_token_address(&payer.pubkey(), &mint);
let sig = prog
.request()
.accounts(market_accounts::CancelAuction {
owner: payer.pubkey(),
mint,
auction: auction_pda,
escrow_nft_account: escrow_ata,
owner_nft_account: owner_ata,
token_program: TOKEN_PROGRAM_ID,
associated_token_program: ASSOCIATED_TOKEN_PROGRAM_ID,
system_program: system_program::ID,
})
.args(market_ix::CancelAuction {})
.send()?;
println!("✅ Аукцион отменен, NFT возвращен владельцу!");
println!("🔗 Транзакция: {}", sig);
Ok(())
}
fn handle_end_auction(theme: &ColorfulTheme, prog: &Program<Rc<Keypair>>, payer: &Keypair) -> Result<()> {
let mint = prompt_pubkey(theme, "Введите Mint Address завершенного аукциона")?;
let (auction_pda, _) = Pubkey::find_program_address(&[b"auction", mint.as_ref()], &prog.id());
let (sol_escrow_pda, _) = Pubkey::find_program_address(&[b"sol_escrow", mint.as_ref()], &prog.id());
let auction_data: Auction = prog.account(auction_pda).context("Аукцион не найден или уже закрыт")?;
let winner = auction_data
.highest_bidder
.ok_or_else(|| anyhow!("На аукционе не было ставок. Используйте пункт 9 (Отмена аукциона)."))?;
let (metadata_pda, _) = Pubkey::find_program_address(
&[b"metadata", METADATA_PROGRAM_ID.as_ref(), mint.as_ref()],
&METADATA_PROGRAM_ID,
);
let creator_metas = fetch_creator_metas(prog, &metadata_pda)?;
let escrow_ata = get_associated_token_address(&auction_pda, &mint);
let winner_ata = get_associated_token_address(&winner, &mint);
let sig = prog
.request()
.accounts(market_accounts::EndAuction {
caller: payer.pubkey(),
owner: auction_data.owner,
winner,
mint,
auction: auction_pda,
sol_escrow: sol_escrow_pda,
escrow_nft_account: escrow_ata,
winner_nft_account: winner_ata,
metadata: metadata_pda,
token_program: TOKEN_PROGRAM_ID,
associated_token_program: ASSOCIATED_TOKEN_PROGRAM_ID,
system_program: system_program::ID,
})
.accounts(creator_metas)
.args(market_ix::EndAuction {})
.send()?;
println!("🏆 Аукцион закрыт! Победитель {} получил NFT, роялти выплачены.", winner);
println!("🔗 Транзакция: {}", sig);
Ok(())
}
