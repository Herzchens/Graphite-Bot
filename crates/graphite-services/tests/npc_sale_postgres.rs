use graphite_services::{NpcSaleError, commit_npc_sale_request_v1};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

#[tokio::test]
async fn npc_sale_consumes_the_stack_credits_wallet_and_replays() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    sqlx::query(
        "INSERT INTO item_stacks (player_id, definition_key, definition_version, location, quantity) \
         VALUES ($1, 'resource.coal', 1, 'ITEM_BAG', 10)",
    )
    .bind(player)
    .execute(store.pool())
    .await
    .unwrap();
    let key = format!("test:npc-sale:{}", Uuid::now_v7());
    let receipt = commit_npc_sale_request_v1(
        store.pool().begin().await.unwrap(),
        discord,
        &key,
        "resource.coal",
        Some(4),
    )
    .await
    .unwrap();
    assert_eq!(
        (receipt.quantity, receipt.unit_price, receipt.total),
        (4, 65, 260)
    );
    assert_eq!(wallet(&store, player).await, receipt.wallet_after);
    assert_eq!(stack(&store, player, "resource.coal").await, Some(6));

    let replay = commit_npc_sale_request_v1(
        store.pool().begin().await.unwrap(),
        discord,
        &key,
        "resource.coal",
        Some(4),
    )
    .await
    .unwrap();
    assert_eq!(replay, receipt);
    assert_eq!(stack(&store, player, "resource.coal").await, Some(6));

    // Same key with a different payload is rejected; selling everything empties the stack.
    let conflict = commit_npc_sale_request_v1(
        store.pool().begin().await.unwrap(),
        discord,
        &key,
        "resource.coal",
        Some(5),
    )
    .await
    .unwrap_err();
    assert!(matches!(
        conflict,
        NpcSaleError::Operation(graphite_services::RequestOperationError::IdempotencyConflict)
    ));
    let all = commit_npc_sale_request_v1(
        store.pool().begin().await.unwrap(),
        discord,
        &format!("test:npc-sale:{}", Uuid::now_v7()),
        "resource.coal",
        None,
    )
    .await
    .unwrap();
    assert_eq!((all.quantity, all.total), (6, 390));
    assert_eq!(stack(&store, player, "resource.coal").await, None);

    let (legs, sum): (i64, Option<i64>) = sqlx::query_as(
        "SELECT COUNT(*), SUM(p.amount)::BIGINT FROM ledger_transactions t \
           JOIN ledger_postings p ON p.transaction_id = t.id WHERE t.operation_id = $1",
    )
    .bind(receipt.operation_id)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!((legs, sum), (2, Some(0)));
}

#[tokio::test]
async fn npc_sale_rejects_unsellable_missing_and_oversized_requests_without_mutation() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    sqlx::query(
        "INSERT INTO item_stacks (player_id, definition_key, definition_version, location, quantity) \
         VALUES ($1, 'resource.coal', 1, 'ITEM_BAG', 3), ($1, 'monster_loot.string', 1, 'ITEM_BAG', 3)",
    )
    .bind(player)
    .execute(store.pool())
    .await
    .unwrap();
    let attempt = |content: &'static str, quantity: Option<i64>| {
        let store = store.clone();
        async move {
            commit_npc_sale_request_v1(
                store.pool().begin().await.unwrap(),
                discord,
                &format!("test:npc-sale:{}", Uuid::now_v7()),
                content,
                quantity,
            )
            .await
            .unwrap_err()
        }
    };
    assert!(matches!(
        attempt("monster_loot.string", None).await,
        NpcSaleError::NotLiquidatable
    ));
    assert!(matches!(
        attempt("resource.stone", None).await,
        NpcSaleError::NothingToSell
    ));
    assert!(matches!(
        attempt("resource.coal", Some(4)).await,
        NpcSaleError::InsufficientStack {
            available: 3,
            requested: 4
        }
    ));
    assert!(matches!(
        attempt("resource.coal", Some(0)).await,
        NpcSaleError::InvalidQuantity
    ));
    assert_eq!(stack(&store, player, "resource.coal").await, Some(3));
}

async fn wallet(store: &PgStore, player: Uuid) -> i64 {
    sqlx::query_scalar("SELECT wallet FROM player_balances WHERE player_id = $1")
        .bind(player)
        .fetch_one(store.pool())
        .await
        .unwrap()
}

async fn stack(store: &PgStore, player: Uuid, key: &str) -> Option<i64> {
    sqlx::query_scalar(
        "SELECT quantity FROM item_stacks WHERE player_id = $1 AND definition_key = $2 AND location = 'ITEM_BAG'",
    )
    .bind(player)
    .bind(key)
    .fetch_optional(store.pool())
    .await
    .unwrap()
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

#[tokio::test]
async fn catch_sale_pays_each_fish_its_stored_value_destroys_lots_and_replays() {
    use graphite_services::{CatchSaleError, commit_catch_sale_request_v1};
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    let operation = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO operations (id, external_request_key, actor_discord_user_id, player_id, kind, \
         state, policy_version, request_hash, rng_root) \
         SELECT $1, $2, discord_user_id, id, 'MANUAL_FISHING', 'PENDING', 1, $3, $4 FROM players WHERE id = $5",
    )
    .bind(operation)
    .bind(format!("test:catch-seed:{operation}"))
    .bind([1_u8; 32].as_slice())
    .bind([2_u8; 32].as_slice())
    .bind(player)
    .execute(store.pool())
    .await
    .unwrap();
    for value in [120_i64, 80, 300] {
        sqlx::query(
            "INSERT INTO item_instances (id, definition_key, definition_version, owner_player_id, \
             created_by_operation_id, location, catch_weight_grams, state) \
             VALUES ($1, 'fishing.fish.bluegill', 1, $2, $3, 'CATCH_BAG', 100, $4)",
        )
        .bind(Uuid::now_v7())
        .bind(player)
        .bind(operation)
        .bind(serde_json::json!({"npc_value_money": value}))
        .execute(store.pool())
        .await
        .unwrap();
    }
    let key = format!("test:catch-sale:{}", Uuid::now_v7());
    let receipt = commit_catch_sale_request_v1(store.pool().begin().await.unwrap(), discord, &key)
        .await
        .unwrap();
    assert_eq!((receipt.fish_sold, receipt.total), (3, 500));
    assert_eq!(wallet(&store, player).await, receipt.wallet_after);
    let replay = commit_catch_sale_request_v1(store.pool().begin().await.unwrap(), discord, &key)
        .await
        .unwrap();
    assert_eq!(replay, receipt);
    let again = commit_catch_sale_request_v1(
        store.pool().begin().await.unwrap(),
        discord,
        &format!("test:catch-sale:{}", Uuid::now_v7()),
    )
    .await
    .unwrap_err();
    assert!(matches!(again, CatchSaleError::NothingToSell));
    let remaining: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM item_instances WHERE owner_player_id = $1 AND location = 'CATCH_BAG'",
    )
    .bind(player)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(remaining, 0);
}
