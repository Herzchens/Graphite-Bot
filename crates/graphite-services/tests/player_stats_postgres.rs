use graphite_services::{load_account_leaderboard, load_player_stats, set_leaderboard_hidden};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

/// Old weeks are counted once and stored; the totals must stay what a full count gives.
#[tokio::test]
async fn stored_lifetime_totals_equal_a_full_count() {
    let Some(store) = test_store().await else {
        return;
    };
    let (user, player) = register(&store).await;
    sqlx::query("UPDATE players SET created_at = now() - INTERVAL '40 days' WHERE id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    // Every 4th expedition is a death and the older receipts have no outcome at all.
    let history = async |from_day: i32, to_day: i32| {
        sqlx::query(
            "INSERT INTO operations (id, external_request_key, actor_discord_user_id, player_id, kind, \
                                     state, policy_version, request_hash, rng_root, result, committed_at) \
             SELECT gen_random_uuid(), gen_random_uuid()::TEXT, p.discord_user_id, p.id, k.kind, \
                    'COMMITTED', 1, decode(repeat('00', 32), 'hex'), decode(repeat('00', 32), 'hex'), \
                    CASE WHEN n % 3 = 0 THEN '{\"roll_count\": 5}'::JSONB ELSE jsonb_build_object( \
                        'roll_count', n, 'outcome', CASE WHEN n % 4 = 0 THEN 'TrueDeath' ELSE 'Settled' END, \
                        'encounters', jsonb_build_array(jsonb_build_object('kills', 2), \
                                                        jsonb_build_object('kills', n))) END, \
                    now() - d * INTERVAL '1 day' - INTERVAL '1 hour' \
               FROM players p, generate_series($2, $3) d, generate_series(1, 20) n, \
                    (VALUES ('MANUAL_MINING'), ('MANUAL_FISHING_CAST')) k(kind) WHERE p.id = $1",
        )
        .bind(player)
        .bind(from_day)
        .bind(to_day)
        .execute(store.pool())
        .await
        .unwrap();
    };
    let full = async || -> (i64, i64, i64, i64, i64) {
        sqlx::query_as(
            "SELECT graphite_quest_progress($1, 'MINE_EXPEDITIONS', '-infinity', 'infinity'), \
                    graphite_quest_progress($1, 'MINE_BLOCKS', '-infinity', 'infinity'), \
                    graphite_quest_progress($1, 'KILL_MONSTERS', '-infinity', 'infinity'), \
                    (SELECT COUNT(*) FROM operations WHERE player_id = $1 \
                        AND result->>'outcome' = 'TrueDeath' AND kind = 'MANUAL_MINING'), \
                    graphite_quest_progress($1, 'FISH_CASTS', '-infinity', 'infinity')",
        )
        .bind(player)
        .fetch_one(store.pool())
        .await
        .unwrap()
    };
    let lifetime = async || -> (i64, i64, i64, i64, i64) {
        sqlx::query_as("SELECT * FROM graphite_lifetime_counters($1)")
            .bind(player)
            .fetch_one(store.pool())
            .await
            .unwrap()
    };
    let store_now = async || {
        sqlx::query("SELECT graphite_store_lifetime_counters($1)")
            .bind(player)
            .execute(store.pool())
            .await
            .unwrap();
    };
    let stored = async || -> i64 {
        sqlx::query_scalar(
            "SELECT COALESCE((SELECT casts FROM player_lifetime_counters WHERE player_id = $1), 0)",
        )
        .bind(player)
        .fetch_one(store.pool())
        .await
        .unwrap()
    };

    history(20, 30).await;
    assert_eq!(lifetime().await, full().await);
    store_now().await;
    assert_eq!((stored().await, lifetime().await), (220, full().await));

    // Two weeks later: only what came since is counted, up to a day ago.
    sqlx::query(
        "UPDATE player_lifetime_counters SET counted_to = now() - INTERVAL '15 days' WHERE player_id = $1",
    )
    .bind(player)
    .execute(store.pool())
    .await
    .unwrap();
    history(0, 9).await;
    assert_eq!(lifetime().await, full().await);
    tokio::join!(store_now(), store_now());
    assert_eq!((stored().await, lifetime().await), (400, full().await));
    let (expeditions, blocks, kills, deaths, casts) = full().await;
    assert!(deaths > 0 && casts == 420, "{deaths} {casts}");
    let stats = load_player_stats(store.pool(), user).await.unwrap();
    assert_eq!(
        (
            stats.successful_expeditions,
            stats.blocks_mined,
            stats.monsters_killed,
            stats.fishing_casts
        ),
        (expeditions, blocks, kills, casts)
    );
    // Nothing moves again within the week.
    let before = stored().await;
    history(2, 2).await;
    store_now().await;
    assert_eq!(stored().await, before);
}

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
