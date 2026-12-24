use graphite_services::{
    MathProfile, MathRushInput, Verdict, commit_math_rush_request_v1, enforcement_open_v1,
    enforcement_verdict_v1, held_rewards_resolve_v1, parse_scope,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

#[tokio::test]
async fn a_reward_under_review_is_paid_once_on_release_and_voided_when_guilty() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let (discord, player) = register(&store).await;
    let play = async |input: MathRushInput| {
        commit_math_rush_request_v1(
            pool.begin().await.unwrap(),
            discord,
            &Uuid::now_v7().to_string(),
            input,
        )
        .await
        .unwrap()
    };
    // A finished Gold run, settled by the next input.
    let finish_run = async || {
        sqlx::query("UPDATE minigame_budgets SET paid_start_at = NULL WHERE player_id = $1")
            .bind(player)
            .execute(pool)
            .await
            .unwrap();
        play(MathRushInput::Start(MathProfile::Arithmetic)).await;
        sqlx::query(
            "UPDATE minigame_math_runs SET correct = 15, \
                    deadline = clock_timestamp() - interval '1 second' WHERE player_id = $1",
        )
        .bind(player)
        .execute(pool)
        .await
        .unwrap();
        play(MathRushInput::Skip).await.finished.unwrap()
    };
    let wallet = async || -> i64 {
        sqlx::query_scalar("SELECT wallet FROM player_balances WHERE player_id = $1")
            .bind(player)
            .fetch_one(pool)
            .await
            .unwrap()
    };
    let open = async || {
        enforcement_open_v1(pool, 1, discord, parse_scope("economy").unwrap(), "test")
            .await
            .unwrap()
            .case_no
    };
    play(MathRushInput::Start(MathProfile::Arithmetic)).await;
    sqlx::query("DELETE FROM minigame_math_runs WHERE player_id = $1")
        .bind(player)
        .execute(pool)
        .await
        .unwrap();

    let before = wallet().await;
    let case = open().await;
    let held = finish_run().await;
    assert!(held.held && held.money > 0);
    held_rewards_resolve_v1(pool).await.unwrap();
    assert_eq!(wallet().await, before, "held while under review");

    enforcement_verdict_v1(pool, 1, case, Verdict::NotGuilty)
        .await
        .unwrap();
    let (first, second) =
        tokio::join!(held_rewards_resolve_v1(pool), held_rewards_resolve_v1(pool));
    first.unwrap();
    second.unwrap();
    assert!(wallet().await >= before + held.money);
    let paid = wallet().await;
    held_rewards_resolve_v1(pool).await.unwrap();
    assert_eq!(wallet().await, paid, "paid once");

    let case = open().await;
    assert!(finish_run().await.held);
    enforcement_verdict_v1(pool, 1, case, Verdict::Guilty)
        .await
        .unwrap();
    held_rewards_resolve_v1(pool).await.unwrap();
    assert_eq!(wallet().await, paid);
    let voided: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM minigame_held_rewards WHERE player_id = $1 AND state = 'VOIDED'",
    )
    .bind(player)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(voided, 1);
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
