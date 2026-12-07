use graphite_services::{
    EquipmentSlot, EquipmentTier, ForgeError, commit_forge_claim_request_v1,
    commit_forge_start_request_v1, commit_shop_buy_request_v1, forge_recipe,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

#[tokio::test]
async fn forged_equipment_is_charged_once_delivered_once_and_equippable_state_is_valid() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    sqlx::query("UPDATE player_balances SET wallet = 1000000 WHERE player_id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE player_progression SET activity_xp_points = 1000 WHERE player_id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    let (tier, slot) = (EquipmentTier::Copper, EquipmentSlot::FishingRod);
    let graphite_services::ForgeRecipe {
        cost: recipe,
        definition_key: definition,
        materials,
    } = forge_recipe(tier, slot).unwrap();
    let start = |request: String, cost: i64| {
        let store = store.clone();
        async move {
            commit_forge_start_request_v1(
                store.pool().begin().await.unwrap(),
                discord,
                &request,
                tier,
                slot,
                cost,
            )
            .await
        }
    };

    // Without materials nothing is charged.
    assert!(matches!(
        start(key(), recipe.money_cost).await,
        Err(ForgeError::Material(_))
    ));
    assert_eq!(wallet(&store, player).await, 1_000_000);
    for (material, quantity) in &materials {
        commit_shop_buy_request_v1(
            store.pool().begin().await.unwrap(),
            discord,
            &key(),
            material,
            *quantity,
        )
        .await
        .unwrap();
    }
    let funded = wallet(&store, player).await;
    assert!(matches!(
        start(key(), recipe.money_cost - 1).await,
        Err(ForgeError::ConfirmationMismatch { .. })
    ));

    let request = key();
    let started = start(request.clone(), recipe.money_cost).await.unwrap();
    assert_eq!(start(request, recipe.money_cost).await.unwrap(), started);
    assert_eq!(wallet(&store, player).await, funded - recipe.money_cost);
    let left: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(quantity), 0)::BIGINT FROM item_stacks WHERE player_id = $1",
    )
    .bind(player)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(left, 0);

    let claim = || async {
        commit_forge_claim_request_v1(store.pool().begin().await.unwrap(), discord, &key()).await
    };
    assert!(matches!(claim().await, Err(ForgeError::NothingReady)));
    sqlx::query("UPDATE forge_jobs SET ready_at = now() WHERE job_id = $1")
        .bind(started.job_id)
        .execute(store.pool())
        .await
        .unwrap();
    let (first, second) = tokio::join!(claim(), claim());
    assert_eq!(u8::from(first.is_ok()) + u8::from(second.is_ok()), 1);
    let item = first.or(second).unwrap().items.remove(0);
    assert_eq!(item.definition_key, definition);

    let mut tx = store.pool().begin().await.unwrap();
    let appraisal = graphite_services::lock_owned_ordinary_equipment_enhanced_appraisal(
        &mut tx,
        player,
        item.item_instance_id,
    )
    .await
    .unwrap();
    assert_eq!(appraisal.recraft.upgrade_level, 0);
    tx.rollback().await.unwrap();

    // The forged Rod is usable: equip it and cast.
    graphite_items::ItemService::new(store.clone())
        .equip(discord, item.item_instance_id, &key())
        .await
        .unwrap();
    graphite_services::commit_supported_manual_fishing_cast_request_v1(
        store.pool().begin().await.unwrap(),
        discord,
        &key(),
        graphite_services::FishingArea::StarterPool,
    )
    .await
    .unwrap();
}

fn key() -> String {
    format!("test:forge:{}", Uuid::now_v7())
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

async fn wallet(store: &PgStore, player: Uuid) -> i64 {
    sqlx::query_scalar("SELECT wallet FROM player_balances WHERE player_id = $1")
        .bind(player)
        .fetch_one(store.pool())
        .await
        .unwrap()
}
