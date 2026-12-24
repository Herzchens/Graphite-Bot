use graphite_services::{WordleError, WordleInput, WordleStatus, commit_daily_wordle_request_v1};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

async fn play(
    store: &PgStore,
    user: u64,
    input: WordleInput,
) -> Result<graphite_services::WordleReceiptV1, WordleError> {
    let tx = store.pool().begin().await.unwrap();
    commit_daily_wordle_request_v1(tx, user, &format!("test:daily:{}", Uuid::now_v7()), input).await
}

#[tokio::test]
async fn daily_wordle_pays_once_per_day_from_the_daily_pool() {
    let Some(store) = test_store().await else {
        return;
    };
    let (user, player) = register(&store).await;
    let pool = store.pool();

    assert!(matches!(
        play(&store, user, WordleInput::Guess("crane".into())).await,
        Err(WordleError::NoBoard)
    ));
    let started = play(&store, user, WordleInput::Start { hard: false })
        .await
        .unwrap();
    assert_eq!(started.status, WordleStatus::Active);
    assert!(started.board.is_empty());
    // Starting again shows the same board rather than a new secret.
    let secret: String =
        sqlx::query_scalar("SELECT secret FROM minigame_daily_wordle WHERE player_id = $1")
            .bind(player)
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(matches!(
        play(&store, user, WordleInput::Guess("zzzzz".into())).await,
        Err(WordleError::UnknownWord)
    ));
    // Solving needs a real word that is not the secret first, then the secret.
    let other = if secret == "crane" { "slate" } else { "crane" };
    tokio::time::sleep(std::time::Duration::from_millis(900)).await;
    let miss = play(&store, user, WordleInput::Guess(other.into()))
        .await
        .unwrap();
    assert_eq!(miss.status, WordleStatus::Active);
    assert_eq!(miss.board.len(), 1);
    tokio::time::sleep(std::time::Duration::from_millis(900)).await;
    let solved = play(&store, user, WordleInput::Guess(secret.clone()))
        .await
        .unwrap();
    assert_eq!(solved.status, WordleStatus::Solved);
    assert_eq!(solved.reward.unwrap().money, 2_500);
    let wallet: i64 = sqlx::query_scalar("SELECT wallet FROM player_balances WHERE player_id = $1")
        .bind(player)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(wallet, 2_500);
    // The day is used up: the board stays visible but no second payout is possible.
    let again = play(&store, user, WordleInput::Start { hard: false })
        .await
        .unwrap();
    assert_eq!(again.status, WordleStatus::Solved);
    assert!(matches!(
        play(&store, user, WordleInput::Guess(secret)).await,
        Err(WordleError::DailyDone)
    ));
    let ledgers: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM ledger_transactions l JOIN operations o ON o.id = l.operation_id           WHERE o.player_id = $1 AND l.kind = 'MINIGAME_REWARD'",
    )
    .bind(player)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(ledgers, 1);
}

#[tokio::test]
async fn hard_mode_starts_before_the_first_guess_and_refuses_dropped_letters() {
    let Some(store) = test_store().await else {
        return;
    };
    let (user, player) = register(&store).await;
    play(&store, user, WordleInput::Start { hard: false })
        .await
        .unwrap();
    // A board without guesses can still become hard.
    play(&store, user, WordleInput::Start { hard: true })
        .await
        .unwrap();
    sqlx::query("UPDATE minigame_daily_wordle SET secret = 'caper' WHERE player_id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    let pause = std::time::Duration::from_millis(900);
    tokio::time::sleep(pause).await;
    play(&store, user, WordleInput::Guess("crate".into()))
        .await
        .unwrap();
    tokio::time::sleep(pause).await;
    assert!(matches!(
        play(&store, user, WordleInput::Guess("racer".into())).await,
        Err(WordleError::HardPlace(1, 'C'))
    ));
    tokio::time::sleep(pause).await;
    let solved = play(&store, user, WordleInput::Guess("caper".into()))
        .await
        .unwrap();
    // The refused guess used no try.
    assert_eq!(solved.board.len(), 2);
    assert_eq!(solved.reward.unwrap().money, 2_500);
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
