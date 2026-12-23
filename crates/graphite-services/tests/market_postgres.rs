use graphite_services::{
    MarketError, browse_market, commit_market_buy_request_v1, commit_market_cancel_request_v1,
    commit_market_list_request_v1, commit_shop_buy_request_v1,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

#[tokio::test]
async fn listing_partial_fills_pay_the_seller_and_cancel_returns_the_rest_for_a_fee() {
    let Some(store) = test_store().await else {
        return;
    };
    let (seller, seller_id) = register(&store).await;
    let (buyer, buyer_id) = register(&store).await;
    set_wallet(&store, seller_id, 1_000_000).await;
    set_wallet(&store, buyer_id, 1_000_000).await;
    let (item, appraisal): (String, i64) = sqlx::query_as(
        "SELECT p.content_key, p.canonical_appraisal FROM active_content_registry a \
           JOIN npc_price_entries p ON p.policy_version = a.version \
           JOIN item_definition_versions d ON d.key = p.content_key AND d.version = 1 AND d.stackable \
          WHERE p.normal_shop_allowed AND p.shop_stock_policy = 'WIDE_OR_PER_USER' \
            AND p.canonical_appraisal > 0 ORDER BY p.canonical_appraisal, p.content_key LIMIT 1",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    commit_shop_buy_request_v1(begin(&store).await, seller, &key(), &item, 10)
        .await
        .unwrap();

    let wallet_before = wallet(&store, seller_id).await;
    assert!(matches!(
        commit_market_list_request_v1(
            begin(&store).await,
            seller,
            &key(),
            &item,
            10,
            appraisal * 11
        )
        .await,
        Err(MarketError::PriceAboveCeiling { .. })
    ));
    let list_key = key();
    let listed =
        commit_market_list_request_v1(begin(&store).await, seller, &list_key, &item, 10, appraisal)
            .await
            .unwrap();
    assert_eq!(listed.fee, (appraisal * 10 * 25 + 9_999) / 10_000);
    assert_eq!(wallet(&store, seller_id).await, wallet_before - listed.fee);
    assert_eq!(held(&store, seller_id, &item).await, 0);
    assert_eq!(
        commit_market_list_request_v1(begin(&store).await, seller, &list_key, &item, 10, appraisal)
            .await
            .unwrap(),
        listed
    );
    let seen = browse_market(store.pool(), buyer, Some(&item))
        .await
        .unwrap();
    assert!(seen.iter().all(|l| !l.own && !l.expired));

    assert!(matches!(
        commit_market_buy_request_v1(begin(&store).await, seller, &key(), listed.number, 1).await,
        Err(MarketError::SelfBuy)
    ));
    assert!(matches!(
        commit_market_buy_request_v1(begin(&store).await, buyer, &key(), listed.number, 11).await,
        Err(MarketError::NotEnoughListed { available: 10 })
    ));
    let seller_before = wallet(&store, seller_id).await;
    let buy_key = key();
    let bought =
        commit_market_buy_request_v1(begin(&store).await, buyer, &buy_key, listed.number, 4)
            .await
            .unwrap();
    assert_eq!(bought.total, appraisal * 4);
    assert_eq!(wallet(&store, buyer_id).await, 1_000_000 - bought.total);
    assert_eq!(
        wallet(&store, seller_id).await,
        seller_before + bought.total
    );
    assert_eq!(held(&store, buyer_id, &item).await, 4);
    assert_eq!(
        commit_market_buy_request_v1(begin(&store).await, buyer, &buy_key, listed.number, 4)
            .await
            .unwrap(),
        bought
    );
    assert_eq!(held(&store, buyer_id, &item).await, 4);

    assert!(matches!(
        commit_market_cancel_request_v1(begin(&store).await, seller, &key(), listed.number).await,
        Err(MarketError::CancelLocked { .. })
    ));
    assert!(matches!(
        commit_market_cancel_request_v1(begin(&store).await, buyer, &key(), listed.number).await,
        Err(MarketError::ListingUnavailable)
    ));
    age_listing(&store, listed.number, 2).await;
    // A death-risk expedition within the last ten minutes blocks cancellation.
    let expedition = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO operations (id, external_request_key, actor_discord_user_id, player_id, kind, \
         state, policy_version, request_hash, rng_root, result, committed_at) \
         VALUES ($1, $2, $3, $4, 'MANUAL_MINING', 'COMMITTED', 1, decode(repeat('00', 32), 'hex'), \
         decode(repeat('00', 32), 'hex'), '{\"depth_index\": 1}', now())",
    )
    .bind(expedition)
    .bind(key())
    .bind(i64::try_from(seller).unwrap())
    .bind(seller_id)
    .execute(store.pool())
    .await
    .unwrap();
    assert!(matches!(
        commit_market_cancel_request_v1(begin(&store).await, seller, &key(), listed.number).await,
        Err(MarketError::RecentExpedition)
    ));
    sqlx::query("UPDATE operations SET committed_at = now() - interval '11 minutes' WHERE id = $1")
        .bind(expedition)
        .execute(store.pool())
        .await
        .unwrap();
    let before = wallet(&store, seller_id).await;
    let cancelled =
        commit_market_cancel_request_v1(begin(&store).await, seller, &key(), listed.number)
            .await
            .unwrap();
    // Fee applies to the six remaining units only.
    assert_eq!(cancelled.returned, 6);
    assert_eq!(cancelled.fee, (appraisal * 6 * 800 + 9_999) / 10_000);
    assert_eq!(wallet(&store, seller_id).await, before - cancelled.fee);
    assert_eq!(held(&store, seller_id, &item).await, 6);
    assert!(matches!(
        commit_market_list_request_v1(begin(&store).await, seller, &key(), &item, 6, appraisal)
            .await,
        Err(MarketError::RelistCooldown { .. })
    ));
    assert!(matches!(
        commit_market_buy_request_v1(begin(&store).await, buyer, &key(), listed.number, 1).await,
        Err(MarketError::ListingUnavailable)
    ));
}

#[tokio::test]
async fn expired_listings_cannot_be_bought_and_return_without_a_fee() {
    let Some(store) = test_store().await else {
        return;
    };
    let (seller, seller_id) = register(&store).await;
    let (buyer, buyer_id) = register(&store).await;
    set_wallet(&store, seller_id, 1_000_000).await;
    set_wallet(&store, buyer_id, 1_000_000).await;
    let item: String = sqlx::query_scalar(
        "SELECT p.content_key FROM active_content_registry a \
           JOIN npc_price_entries p ON p.policy_version = a.version \
           JOIN item_definition_versions d ON d.key = p.content_key AND d.version = 1 AND d.stackable \
          WHERE p.normal_shop_allowed AND p.shop_stock_policy = 'WIDE_OR_PER_USER' \
            AND p.canonical_appraisal > 0 ORDER BY p.canonical_appraisal, p.content_key LIMIT 1",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    commit_shop_buy_request_v1(begin(&store).await, seller, &key(), &item, 3)
        .await
        .unwrap();
    let listed = commit_market_list_request_v1(begin(&store).await, seller, &key(), &item, 3, 1)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE market_listings SET expires_at = now() - interval '1 second' WHERE number = $1",
    )
    .bind(listed.number)
    .execute(store.pool())
    .await
    .unwrap();
    assert!(matches!(
        commit_market_buy_request_v1(begin(&store).await, buyer, &key(), listed.number, 1).await,
        Err(MarketError::ListingUnavailable)
    ));
    let before = wallet(&store, seller_id).await;
    let returned =
        commit_market_cancel_request_v1(begin(&store).await, seller, &key(), listed.number)
            .await
            .unwrap();
    assert!(returned.expired);
    assert_eq!((returned.fee, returned.returned), (0, 3));
    assert_eq!(wallet(&store, seller_id).await, before);
    assert_eq!(held(&store, seller_id, &item).await, 3);
}

#[tokio::test]
async fn simultaneous_cross_purchases_both_commit() {
    let Some(store) = test_store().await else {
        return;
    };
    let (first, first_id) = register(&store).await;
    let (second, second_id) = register(&store).await;
    set_wallet(&store, first_id, 1_000_000).await;
    set_wallet(&store, second_id, 1_000_000).await;
    let item: String = sqlx::query_scalar(
        "SELECT p.content_key FROM active_content_registry a            JOIN npc_price_entries p ON p.policy_version = a.version            JOIN item_definition_versions d ON d.key = p.content_key AND d.version = 1 AND d.stackable           WHERE p.normal_shop_allowed AND p.shop_stock_policy = 'WIDE_OR_PER_USER'             AND p.canonical_appraisal > 0 ORDER BY p.canonical_appraisal, p.content_key LIMIT 1",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    let mut numbers = Vec::new();
    for seller in [first, second] {
        commit_shop_buy_request_v1(begin(&store).await, seller, &key(), &item, 20)
            .await
            .unwrap();
        let listed =
            commit_market_list_request_v1(begin(&store).await, seller, &key(), &item, 20, 1)
                .await
                .unwrap();
        numbers.push(listed.number);
    }
    for _ in 0..20 {
        let (a_key, b_key) = (key(), key());
        let (a, b) = tokio::join!(
            commit_market_buy_request_v1(begin(&store).await, first, &a_key, numbers[1], 1),
            commit_market_buy_request_v1(begin(&store).await, second, &b_key, numbers[0], 1),
        );
        a.unwrap();
        b.unwrap();
    }
}

async fn age_listing(store: &PgStore, number: i64, hours: i32) {
    sqlx::query(
        "UPDATE market_listings SET created_at = created_at - make_interval(hours => $2) WHERE number = $1",
    )
    .bind(number)
    .bind(hours)
    .execute(store.pool())
    .await
    .unwrap();
}

async fn begin(store: &PgStore) -> sqlx::Transaction<'_, sqlx::Postgres> {
    store.pool().begin().await.unwrap()
}

fn key() -> String {
    format!("test:market:{}", Uuid::now_v7())
}

async fn set_wallet(store: &PgStore, player: Uuid, amount: i64) {
    sqlx::query("UPDATE player_balances SET wallet = $1 WHERE player_id = $2")
        .bind(amount)
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
}

async fn held(store: &PgStore, player: Uuid, item: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT COALESCE(SUM(quantity), 0)::BIGINT FROM item_stacks \
          WHERE player_id = $1 AND definition_key = $2 AND location = 'ITEM_BAG'",
    )
    .bind(player)
    .bind(item)
    .fetch_one(store.pool())
    .await
    .unwrap()
}
async fn wallet(store: &PgStore, player: Uuid) -> i64 {
    sqlx::query_scalar("SELECT wallet FROM player_balances WHERE player_id = $1")
        .bind(player)
        .fetch_one(store.pool())
        .await
        .unwrap()
}

async fn register(store: &PgStore) -> (u64, Uuid) {
    let version = match store.current_tos().await.unwrap() {
        Some(current) => current.version,
        None => {
            // Parallel tests may bootstrap the same ToS row; accept losing that race.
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
    let player = sqlx::query_scalar("SELECT id FROM players WHERE discord_user_id = $1")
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
