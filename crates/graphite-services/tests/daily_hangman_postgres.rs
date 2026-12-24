use graphite_services::{
    HangmanDifficulty, HangmanError, HangmanInput, HangmanStatus, commit_daily_hangman_request_v1,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

async fn play(
    store: &PgStore,
    user: u64,
    input: HangmanInput,
) -> Result<graphite_services::HangmanReceiptV1, HangmanError> {
    let tx = store.pool().begin().await.unwrap();
    commit_daily_hangman_request_v1(tx, user, &format!("test:dh:{}", Uuid::now_v7()), input).await
}

#[tokio::test]
async fn daily_hangman_pays_once_per_day_from_the_daily_pool() {
    let Some(store) = test_store().await else {
        return;
    };
    let (user, player) = register(&store).await;
    let pool = store.pool();
    let start = HangmanInput::Start(HangmanDifficulty::Normal);

    assert!(matches!(
        play(&store, user, HangmanInput::Letter('e')).await,
        Err(HangmanError::NoBoard)
    ));
    let started = play(&store, user, start.clone()).await.unwrap();
    assert_eq!(started.status, HangmanStatus::Active);
    // Only spaces and punctuation are visible at the start.
    assert!(started.shown.chars().all(|c| !c.is_alphanumeric()));
    assert!(started.shown.contains('_') && !started.category.is_empty());
    let secret: String =
        sqlx::query_scalar("SELECT secret FROM minigame_daily_hangman WHERE player_id = $1")
            .bind(player)
            .fetch_one(pool)
            .await
            .unwrap();
    // A wrong whole answer costs one mistake; the right one solves and pays once.
    tokio::time::sleep(std::time::Duration::from_millis(900)).await;
    let miss = play(&store, user, HangmanInput::Answer("zzzzzz".into()))
        .await
        .unwrap();
    assert_eq!(miss.mistakes, 1);
    tokio::time::sleep(std::time::Duration::from_millis(900)).await;
    let solved = play(
        &store,
        user,
        HangmanInput::Answer(format!(" {}! ", secret.to_uppercase())),
    )
    .await
    .unwrap();
    assert_eq!(solved.status, HangmanStatus::Solved);
    assert_eq!(solved.reward.unwrap().money, 2_500);
    let wallet: i64 = sqlx::query_scalar("SELECT wallet FROM player_balances WHERE player_id = $1")
        .bind(player)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(wallet, 2_500);
    assert_eq!(
        play(&store, user, start).await.unwrap().status,
        HangmanStatus::Solved
    );
    assert!(matches!(
        play(&store, user, HangmanInput::Answer(secret)).await,
        Err(HangmanError::DailyDone)
    ));
    let records = graphite_services::minigame_records_v1(pool, user)
        .await
        .unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].game, "hangman.daily");
    assert_eq!((records[0].plays, records[0].wins), (1, 1));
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
