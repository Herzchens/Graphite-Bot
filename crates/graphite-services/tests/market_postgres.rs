use graphite_services::{
    MarketError, UniqueTransferError, browse_market, commit_market_buy_request_v1,
    commit_market_cancel_request_v1, commit_market_list_request_v1, commit_shop_buy_request_v1,
    market_history_v1, return_expired_listings_v1,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

/// The sweep returns the expired listings of everybody, so tests that expire one take turns.
static EXPIRY: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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
        seller_before + after_sale_fee(bought.total)
    );
    // Appendix A: the Market takes 2.25% of a sale, and that Money leaves the game.
    let burned: i64 = sqlx::query_scalar(
        "SELECT SUM(p.amount)::BIGINT FROM ledger_postings p \
           JOIN ledger_transactions t ON t.id = p.transaction_id \
          WHERE t.operation_id = $1 AND p.account_kind = 'SYSTEM'",
    )
    .bind(bought.operation_id)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(burned, bought.total - after_sale_fee(bought.total));
    assert!(burned > 0);
    assert_eq!(held(&store, buyer_id, &item).await, 4);
    assert_eq!(
        commit_market_buy_request_v1(begin(&store).await, buyer, &buy_key, listed.number, 4)
            .await
            .unwrap(),
        bought
    );
    assert_eq!(held(&store, buyer_id, &item).await, 4);
    // Both sides see the one sale, each with the Money that reached or left them; a replay adds
    // nothing.
    for (who, bought_it, total) in [
        (buyer, true, bought.total),
        (seller, false, after_sale_fee(bought.total)),
    ] {
        let history = market_history_v1(store.pool(), who).await.unwrap();
        assert_eq!(history.len(), 1);
        let deal = &history[0];
        assert_eq!(
            (deal.number, deal.quantity, deal.total, deal.bought),
            (listed.number, 4, total, bought_it)
        );
        assert_eq!(deal.content_key, item);
    }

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
    let _turn = EXPIRY.lock().await;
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

/// What the seller keeps: 2.25% goes, rounded up.
fn after_sale_fee(total: i64) -> i64 {
    total - (total * 225 + 9_999) / 10_000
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

#[tokio::test]
async fn equipment_is_sold_whole_with_everything_on_it() {
    let Some(store) = test_store().await else {
        return;
    };
    let (seller, seller_id) = register(&store).await;
    let (buyer, buyer_id) = register(&store).await;
    let (rival, rival_id) = register(&store).await;
    for player in [seller_id, buyer_id, rival_id] {
        set_wallet(&store, player, 10_000_000).await;
    }
    let item = sword(&store, seller_id).await;
    let text = item.to_string();
    let list = async |quantity| {
        let tx = begin(&store).await;
        commit_market_list_request_v1(tx, seller, &key(), &text, quantity, 50_000).await
    };

    assert!(matches!(list(2).await, Err(MarketError::OneAtATime)));
    for (set, clear, expected) in [
        (
            "UPDATE item_instances SET is_favorite = TRUE WHERE id = $1",
            "UPDATE item_instances SET is_favorite = FALSE WHERE id = $1",
            "Marked",
        ),
        (
            "INSERT INTO item_instance_soulbind_state (item_instance_id, is_soulbound) VALUES ($1, TRUE)",
            "UPDATE item_instance_soulbind_state SET is_soulbound = FALSE, rebind_not_before = now() \
              WHERE item_instance_id = $1",
            "SoulBound",
        ),
        (
            "UPDATE item_instances SET is_tradeable = FALSE WHERE id = $1",
            "UPDATE item_instances SET is_tradeable = TRUE WHERE id = $1",
            "NotTransferable",
        ),
    ] {
        sqlx::query(set)
            .bind(item)
            .execute(store.pool())
            .await
            .unwrap();
        let refused = list(1).await.unwrap_err();
        assert!(format!("{refused:?}").contains(expected), "{refused:?}");
        sqlx::query(clear)
            .bind(item)
            .execute(store.pool())
            .await
            .unwrap();
    }

    let listed = list(1).await.unwrap();
    assert_eq!(
        place(&store, item).await,
        (seller_id, "MARKET_ESCROW".to_owned())
    );
    assert!(matches!(
        list(1).await,
        Err(MarketError::Unique(UniqueTransferError::NotInLocker))
    ));
    let seen = browse_market(store.pool(), buyer, Some("iron sword  sharpness"))
        .await
        .unwrap();
    let label = seen
        .iter()
        .find(|listing| listing.number == listed.number)
        .and_then(|listing| listing.label.clone())
        .expect("the listing is found by its words");
    assert_eq!(
        label,
        "equipment.sword.iron +3, roll 50.0%, SHARPNESS 5, 80/100"
    );
    assert!(
        browse_market(store.pool(), buyer, Some("iron pickaxe"))
            .await
            .unwrap()
            .iter()
            .all(|listing| listing.number != listed.number)
    );

    // Two buyers at once: exactly one gets the sword and only that one pays.
    let buy = async |who| {
        let tx = begin(&store).await;
        commit_market_buy_request_v1(tx, who, &key(), listed.number, 1).await
    };
    let (one, two) = tokio::join!(buy(buyer), buy(rival));
    let (winner, loser) = if one.is_ok() {
        (buyer_id, rival_id)
    } else {
        (rival_id, buyer_id)
    };
    assert_eq!(u8::from(one.is_ok()) + u8::from(two.is_ok()), 1);
    assert_eq!(
        place(&store, item).await,
        (winner, "TOOL_LOCKER".to_owned())
    );
    assert_eq!(wallet(&store, winner).await, 10_000_000 - 50_000);
    assert_eq!(wallet(&store, loser).await, 10_000_000);
    assert_eq!(
        wallet(&store, seller_id).await,
        10_000_000 - listed.fee + 50_000 - 1_125
    );
}

#[tokio::test]
async fn cancelled_and_expired_equipment_goes_back_to_the_seller() {
    let _turn = EXPIRY.lock().await;
    let Some(store) = test_store().await else {
        return;
    };
    let (seller, seller_id) = register(&store).await;
    set_wallet(&store, seller_id, 10_000_000).await;
    let item = sword(&store, seller_id).await;
    let text = item.to_string();
    let list = async || {
        let tx = begin(&store).await;
        commit_market_list_request_v1(tx, seller, &key(), &text, 1, 50_000).await
    };
    let listed = list().await.unwrap();
    age_listing(&store, listed.number, 2).await;
    let cancelled =
        commit_market_cancel_request_v1(begin(&store).await, seller, &key(), listed.number)
            .await
            .unwrap();
    assert!(cancelled.fee > 0 && !cancelled.expired);
    assert_eq!(
        place(&store, item).await,
        (seller_id, "TOOL_LOCKER".to_owned())
    );
    // The cooldown belongs to this sword, not to every iron sword.
    assert!(matches!(
        list().await,
        Err(MarketError::RelistCooldown { .. })
    ));
    let other = sword(&store, seller_id).await.to_string();
    let listed =
        commit_market_list_request_v1(begin(&store).await, seller, &key(), &other, 1, 50_000)
            .await
            .unwrap();
    sqlx::query("UPDATE market_listings SET expires_at = now() WHERE number = $1")
        .bind(listed.number)
        .execute(store.pool())
        .await
        .unwrap();
    return_expired_listings_v1(store.pool()).await.unwrap();
    assert_eq!(
        place(&store, other.parse().unwrap()).await,
        (seller_id, "TOOL_LOCKER".to_owned())
    );
}

/// A +3 iron Sword with Sharpness V in the Tool Locker.
async fn sword(store: &PgStore, player: Uuid) -> Uuid {
    let id = Uuid::now_v7();
    let mut tx = store.pool().begin().await.unwrap();
    for statement in [
        "INSERT INTO item_instances (id, definition_key, definition_version, owner_player_id, \
         created_by_operation_id, location, current_durability, max_durability) \
         SELECT $1, 'equipment.sword.iron', 1, $2, (SELECT id FROM operations WHERE player_id = $2 LIMIT 1), \
                'TOOL_LOCKER', 80, 100",
        "INSERT INTO item_instance_equipment_structural_state (item_instance_id, creation_roll_numerator, \
         creation_roll_denominator, upgrade_level, normal_enchant_slot_capacity, special_enchant_slot_capacity) \
         SELECT $1, 1, 2, 3, 4, 3 WHERE $2::UUID IS NOT NULL",
        "INSERT INTO item_instance_embedded_enchants (item_instance_id, enchant_key, level) \
         SELECT $1, 'SHARPNESS', 5 WHERE $2::UUID IS NOT NULL",
    ] {
        sqlx::query(statement)
            .bind(id)
            .bind(player)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    id
}

/// Owner and location.
async fn place(store: &PgStore, item: Uuid) -> (Uuid, String) {
    sqlx::query_as("SELECT owner_player_id, location FROM item_instances WHERE id = $1")
        .bind(item)
        .fetch_one(store.pool())
        .await
        .unwrap()
}

/// Fills the Item Bag to the last slot, or empties it again.
async fn fill_bag(store: &PgStore, player: Uuid, full: bool) {
    let sql = if full {
        "INSERT INTO item_instances (id, definition_key, definition_version, owner_player_id, \
         created_by_operation_id, location) \
         SELECT gen_random_uuid(), 'equipment.sword.iron', 1, $1, \
                (SELECT id FROM operations WHERE player_id = $1 LIMIT 1), 'ITEM_BAG' \
           FROM generate_series(1, 2000)"
    } else {
        "UPDATE item_instances SET location = 'DESTROYED' WHERE owner_player_id = $1 \
            AND location = 'ITEM_BAG' AND definition_key = 'equipment.sword.iron'"
    };
    sqlx::query(sql)
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
}

async fn waiting(store: &PgStore, item: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM pending_asset_deliveries WHERE item_instance_id = $1 AND state = 'PENDING'",
    )
    .bind(item)
    .fetch_one(store.pool())
    .await
    .unwrap()
}

#[tokio::test]
async fn an_enchant_book_is_sold_once_and_waits_when_the_bag_is_full() {
    let _turn = EXPIRY.lock().await;
    let Some(store) = test_store().await else {
        return;
    };
    let (seller, seller_id) = register(&store).await;
    let (buyer, buyer_id) = register(&store).await;
    let (rival, rival_id) = register(&store).await;
    for player in [seller_id, buyer_id, rival_id] {
        set_wallet(&store, player, 100_000_000).await;
    }
    let book = Uuid::now_v7();
    let mut tx = store.pool().begin().await.unwrap();
    for statement in [
        "INSERT INTO item_instances (id, definition_key, definition_version, owner_player_id, \
         created_by_operation_id, location) SELECT $1, 'enchant.book.finished', 1, $2, \
                (SELECT id FROM operations WHERE player_id = $2 LIMIT 1), 'ITEM_BAG'",
        "INSERT INTO item_instance_finished_enchant_books (item_instance_id, enchant_key, level) \
         SELECT $1, 'SHARPNESS', 5 WHERE $2::UUID IS NOT NULL",
    ] {
        sqlx::query(statement)
            .bind(book)
            .bind(seller_id)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    let text = book.to_string();
    let list = async |who, price| {
        let tx = begin(&store).await;
        commit_market_list_request_v1(tx, who, &key(), &text, 1, price).await
    };
    assert!(list(buyer, 60_000).await.is_err(), "not the owner");

    // Listed twice at once: one listing.
    let (one, two) = tokio::join!(list(seller, 60_000), list(seller, 60_000));
    assert_eq!(u8::from(one.is_ok()) + u8::from(two.is_ok()), 1);
    let listed = one.or(two).unwrap();
    assert!(listed.fee > 0);
    let label = browse_market(store.pool(), buyer, Some("book sharpness"))
        .await
        .unwrap()
        .into_iter()
        .find(|listing| listing.number == listed.number)
        .and_then(|listing| listing.label);
    assert_eq!(label.as_deref(), Some("Enchant Book: SHARPNESS 5"));

    // Both buyers have a full Item Bag: one pays and the book waits for room.
    fill_bag(&store, buyer_id, true).await;
    fill_bag(&store, rival_id, true).await;
    let buy = async |who| {
        let tx = begin(&store).await;
        commit_market_buy_request_v1(tx, who, &key(), listed.number, 1).await
    };
    let (one, two) = tokio::join!(buy(buyer), buy(rival));
    assert_eq!(u8::from(one.is_ok()) + u8::from(two.is_ok()), 1);
    let (winner, winner_id) = if one.is_ok() {
        (buyer, buyer_id)
    } else {
        (rival, rival_id)
    };
    let held = (winner_id, "TEMP_OVERFLOW".to_owned());
    assert_eq!(place(&store, book).await, held);
    assert_eq!(waiting(&store, book).await, 1);
    assert!(list(winner, 60_000).await.is_err(), "it has not arrived");

    fill_bag(&store, winner_id, false).await;
    graphite_services::claim_pending_deliveries_v1(store.pool(), winner)
        .await
        .unwrap();
    let held = (winner_id, "ITEM_BAG".to_owned());
    assert_eq!(place(&store, book).await, held);
    assert_eq!(waiting(&store, book).await, 0);

    // The same book may have to wait a second time, now on its way back from an expired listing.
    let again = list(winner, 60_000).await.unwrap();
    fill_bag(&store, winner_id, true).await;
    sqlx::query("UPDATE market_listings SET expires_at = now() WHERE number = $1")
        .bind(again.number)
        .execute(store.pool())
        .await
        .unwrap();
    return_expired_listings_v1(store.pool()).await.unwrap();
    let held = (winner_id, "TEMP_OVERFLOW".to_owned());
    assert_eq!(place(&store, book).await, held);
    assert_eq!(waiting(&store, book).await, 1);
}
