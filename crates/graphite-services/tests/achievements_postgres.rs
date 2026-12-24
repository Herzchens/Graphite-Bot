use graphite_services::{
    AchievementError, achievement_board_v1, equip_title_v1, profile_showcase_v1,
    read_notifications_v1, select_achievements_v1,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

#[tokio::test]
async fn a_tier_is_earned_and_paid_once_and_can_be_shown() {
    let Some(store) = test_store().await else {
        return;
    };
    let (user, player) = register(&store).await;
    sqlx::query("UPDATE players SET rebirth_count = 1 WHERE id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    let points = async || -> i64 {
        sqlx::query_scalar("SELECT activity_xp_points FROM player_progression WHERE player_id = $1")
            .bind(player)
            .fetch_one(store.pool())
            .await
            .unwrap()
    };
    let before = points().await;
    let (first, second) = tokio::join!(
        achievement_board_v1(store.pool(), user),
        achievement_board_v1(store.pool(), user)
    );
    let board = first.unwrap();
    second.unwrap();
    assert!(
        board
            .categories
            .iter()
            .any(|c| c.name == "Reborn" && c.tier == 1)
    );
    assert_eq!(points().await, before + 50);
    let (inbox, _) = read_notifications_v1(store.pool(), user).await.unwrap();
    assert_eq!(
        inbox
            .iter()
            .filter(|n| n.kind == "ACHIEVEMENT_EARNED")
            .count(),
        1
    );

    assert!(matches!(
        select_achievements_v1(store.pool(), user, "angler").await,
        Err(AchievementError::NotEarned)
    ));
    select_achievements_v1(store.pool(), user, "reborn")
        .await
        .unwrap();
    equip_title_v1(store.pool(), user, Some("the reborn"))
        .await
        .unwrap();
    let shown = profile_showcase_v1(store.pool(), user).await.unwrap();
    assert_eq!(shown.title.as_deref(), Some("The Reborn"));
    assert_eq!(shown.achievements, ["Reborn I"]);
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
