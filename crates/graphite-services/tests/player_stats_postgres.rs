use graphite_services::{load_account_leaderboard, load_player_stats, set_leaderboard_hidden};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

#[tokio::test]
async fn stats_derive_from_operations_and_leaderboard_respects_ties_and_opt_out() {
    let Some(store) = test_store().await else {
        return;
    };
    let (first, first_id) = register(&store).await;
    let (second, second_id) = register(&store).await;
    let empty = load_player_stats(store.pool(), first).await.unwrap();
    assert_eq!(
        (
            empty.successful_expeditions,
            empty.quests_claimed,
            empty.activity_xp_points
        ),
        (0, 0, 0)
    );

    // Put both at the level cap and far past any other test's Rebirths, so they tie for first.
    let rebirths = async |player: Uuid, count: i64| {
        sqlx::query("UPDATE players SET rebirth_count = $1 WHERE id = $2")
            .bind(count)
            .bind(player)
            .execute(store.pool())
            .await
            .unwrap();
    };
    rebirths(first_id, 1_000_000).await;
    rebirths(second_id, 1_000_000).await;
    sqlx::query("UPDATE player_progression SET account_xp = $1 WHERE player_id = ANY($2)")
        .bind(graphite_progression::ACCOUNT_XP_CAP)
        .bind(vec![first_id, second_id])
        .execute(store.pool())
        .await
        .unwrap();
    let board = load_account_leaderboard(store.pool(), first, None)
        .await
        .unwrap();
    assert_eq!(board.viewer_rank, 1);
    assert!(!board.viewer_hidden);
    assert!(
        board
            .entries
            .iter()
            .all(|e| (e.rank == 1) == (e.rebirth_count == 1_000_000))
    );

    set_leaderboard_hidden(store.pool(), second, true)
        .await
        .unwrap();
    let hidden = load_account_leaderboard(store.pool(), second, None)
        .await
        .unwrap();
    assert!(hidden.viewer_hidden);
    assert_eq!(hidden.viewer_rank, 1);
    assert!(hidden.entries.iter().all(|e| e.discord_user_id != second));

    // A Rebirth resets Account XP to zero and still ranks above every earlier Level.
    rebirths(first_id, 1_000_001).await;
    sqlx::query("UPDATE player_progression SET account_xp = 0 WHERE player_id = $1")
        .bind(first_id)
        .execute(store.pool())
        .await
        .unwrap();
    for (user, rank) in [(first, 1), (second, 2)] {
        let board = load_account_leaderboard(store.pool(), user, None)
            .await
            .unwrap();
        assert_eq!(board.viewer_rank, rank);
    }
    let reborn = load_player_stats(store.pool(), first).await.unwrap();
    assert_eq!((reborn.rebirth_count, reborn.account_level), (1_000_001, 1));

    // Leave no top accounts behind for later runs.
    rebirths(first_id, 0).await;
    rebirths(second_id, 0).await;
    sqlx::query("UPDATE player_progression SET account_xp = 0 WHERE player_id = ANY($1)")
        .bind(vec![first_id, second_id])
        .execute(store.pool())
        .await
        .unwrap();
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
