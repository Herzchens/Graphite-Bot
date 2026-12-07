use graphite_services::{ShopBuyError, commit_shop_buy_request_v1};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

#[tokio::test]
async fn shop_buy_charges_wallet_delivers_the_stack_and_replays() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    sqlx::query("UPDATE player_balances SET wallet = 10000 WHERE player_id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    let key = format!("test:shop-buy:{}", Uuid::now_v7());
    let receipt = commit_shop_buy_request_v1(
        store.pool().begin().await.unwrap(),
        discord,
        &key,
        "Coal",
        3,
    )
    .await
    .unwrap();
    assert_eq!((receipt.unit_price, receipt.total), (175, 525));
    assert_eq!(receipt.wallet_after, 10_000 - 525);
    assert!(!receipt.delivered_pending);
    let held: i64 = sqlx::query_scalar(
        "SELECT quantity FROM item_stacks WHERE player_id = $1 AND definition_key = 'resource.coal' AND location = 'ITEM_BAG'",
    )
    .bind(player)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(held, 3);

    let replay = commit_shop_buy_request_v1(
        store.pool().begin().await.unwrap(),
        discord,
        &key,
        "resource.coal",
        3,
    )
    .await
    .unwrap();
    assert_eq!(replay, receipt);
    let wallet: i64 = sqlx::query_scalar("SELECT wallet FROM player_balances WHERE player_id = $1")
        .bind(player)
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(wallet, 10_000 - 525);

    // No arbitrage: selling back yields strictly less than buying cost.
    let sold = graphite_services::commit_npc_sale_request_v1(
        store.pool().begin().await.unwrap(),
        discord,
        &format!("test:shop-buy:{}", Uuid::now_v7()),
        "resource.coal",
        None,
    )
    .await
    .unwrap();
    assert!(sold.total < receipt.total);
}

#[tokio::test]
async fn shop_buy_rejects_poor_unsold_limited_and_oversized_requests_without_mutation() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    sqlx::query("UPDATE player_balances SET wallet = 100 WHERE player_id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    let attempt = |item: &'static str, quantity: i64| {
        let store = store.clone();
        async move {
            commit_shop_buy_request_v1(
                store.pool().begin().await.unwrap(),
                discord,
                &format!("test:shop-buy:{}", Uuid::now_v7()),
                item,
                quantity,
            )
            .await
            .unwrap_err()
        }
    };
    assert!(matches!(
        attempt("resource.coal", 1).await,
        ShopBuyError::Wallet(graphite_economy::WalletSpendError::InsufficientWallet { .. })
    ));
    assert!(matches!(
        attempt("resource.coal", 0).await,
        ShopBuyError::InvalidQuantity
    ));
    assert!(matches!(
        attempt("resource.coal", 1_001).await,
        ShopBuyError::InvalidQuantity
    ));
    assert!(matches!(
        attempt("resource.gem.diamond", 1).await,
        ShopBuyError::NotForSale
    ));
    assert!(matches!(
        attempt("no such item", 1).await,
        ShopBuyError::NotForSale
    ));
    let wallet: i64 = sqlx::query_scalar("SELECT wallet FROM player_balances WHERE player_id = $1")
        .bind(player)
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(wallet, 100);
    let stacks: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM item_stacks WHERE player_id = $1")
        .bind(player)
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(stacks, 0);
}

#[tokio::test]
async fn weekly_limited_stock_is_capped_per_player_even_when_concurrent() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    sqlx::query("UPDATE player_balances SET wallet = 10000000 WHERE player_id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    let (item, price): (String, i64) = sqlx::query_as(
        "SELECT p.content_key, p.shop_sell_price FROM active_content_registry a \
           JOIN npc_price_entries p ON p.policy_version = a.version \
           JOIN item_definition_versions d ON d.key = p.content_key AND d.version = 1 AND d.stackable \
          WHERE p.normal_shop_allowed AND p.shop_stock_policy = 'WEEKLY_LIMITED' \
          ORDER BY p.shop_sell_price DESC, p.content_key LIMIT 1",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    let cap = (graphite_services::SHOP_WEEKLY_ITEM_BUDGET / price).max(1);
    let buy = |quantity: i64| {
        let (store, item) = (store.clone(), item.clone());
        async move {
            commit_shop_buy_request_v1(
                store.pool().begin().await.unwrap(),
                discord,
                &format!("test:shop-buy:{}", Uuid::now_v7()),
                &item,
                quantity,
            )
            .await
        }
    };
    let (first, second) = tokio::join!(buy(cap), buy(cap));
    assert_eq!(u8::from(first.is_ok()) + u8::from(second.is_ok()), 1);
    assert!(matches!(
        buy(1).await,
        Err(ShopBuyError::WeeklyLimit { remaining: 0 })
    ));
    let wallet: i64 = sqlx::query_scalar("SELECT wallet FROM player_balances WHERE player_id = $1")
        .bind(player)
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(wallet, 10_000_000 - cap * price);
}

#[tokio::test]
async fn every_shop_listing_has_a_deliverable_item_definition() {
    let Some(store) = test_store().await else {
        return;
    };
    let missing: Vec<String> = sqlx::query_scalar(
        "SELECT p.content_key FROM active_content_registry a            JOIN npc_price_entries p ON p.policy_version = a.version           WHERE p.normal_shop_allowed AND NOT EXISTS (SELECT 1 FROM item_definition_versions d                 WHERE d.key = p.content_key AND d.version = 1 AND d.stackable) ORDER BY 1",
    )
    .fetch_all(store.pool())
    .await
    .unwrap();
    assert!(missing.is_empty(), "unbuyable Shop listings: {missing:?}");
}

async fn register(store: &PgStore) -> (u64, Uuid) {
    let version = match store.current_tos().await.unwrap() {
        Some(current) => current.version,
        None => {
            let _ = store
                .ensure_tos_document(&TosDocument {
                    version: 1,
                    document_url: "https://example.invalid/tos/v1".to_owned(),
                    document_sha256: [9; 32],
                })
                .await;
            store
                .current_tos()
                .await
                .unwrap()
                .expect("ToS bootstrapped")
                .version
        }
    };
    let uuid = Uuid::now_v7();
    let raw = u64::from_be_bytes(uuid.as_bytes()[8..16].try_into().unwrap());
    let discord = (raw % 8_000_000_000_000_000_000_u64).max(1);
    store
        .register_player(
            discord,
            version,
            &[7_u8; 32],
            &format!("test:register:{uuid}"),
        )
        .await
        .unwrap();
    let player: Uuid = sqlx::query_scalar("SELECT id FROM players WHERE discord_user_id = $1")
        .bind(i64::try_from(discord).unwrap())
        .fetch_one(store.pool())
        .await
        .unwrap();
    (discord, player)
}

async fn test_store() -> Option<PgStore> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        eprintln!("DATABASE_URL is not set; skipping PostgreSQL integration test");
        return None;
    };
    let store = PgStore::connect(&database_url).await.unwrap();
    store.migrate().await.unwrap();
    Some(store)
}
