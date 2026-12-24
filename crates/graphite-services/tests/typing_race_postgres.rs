use graphite_services::{
    TypingClass, TypingError, TypingInput, TypingLanguage, TypingStatus, commit_typing_request_v1,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

async fn play(
    store: &PgStore,
    user: u64,
    input: TypingInput,
) -> Result<graphite_services::TypingReceiptV1, TypingError> {
    let tx = store.pool().begin().await.unwrap();
    commit_typing_request_v1(tx, user, &format!("test:typing:{}", Uuid::now_v7()), input).await
}

async fn canonical(store: &PgStore, player: Uuid) -> String {
    sqlx::query_scalar("SELECT canonical FROM minigame_typing_runs WHERE player_id = $1")
        .bind(player)
        .fetch_one(store.pool())
        .await
        .unwrap()
}

async fn reset_cooldown(store: &PgStore, player: Uuid) {
    sqlx::query(
        "UPDATE minigame_budgets SET typing_start_at = clock_timestamp() - interval '2 minutes' \
          WHERE player_id = $1",
    )
    .bind(player)
    .execute(store.pool())
    .await
    .unwrap();
}

#[tokio::test]
async fn typing_race_requires_the_exact_visible_text() {
    let Some(store) = test_store().await else {
        return;
    };
    let (user, player) = register(&store).await;
    let start = TypingInput::Start(TypingLanguage::English, TypingClass::Sprint);

    assert!(matches!(
        play(&store, user, TypingInput::Submit("x".into())).await,
        Err(TypingError::NoRun)
    ));
    let started = play(&store, user, start.clone()).await.unwrap();
    assert_eq!(started.status, TypingStatus::Active);
    assert_eq!(started.seconds, 45);
    let shown = started.prompt.unwrap();
    assert!(matches!(
        play(&store, user, start.clone()).await,
        Err(TypingError::RunOpen)
    ));
    // Copying the displayed prompt keeps the invisible characters and therefore fails.
    let pasted = play(&store, user, TypingInput::Submit(shown))
        .await
        .unwrap();
    assert_eq!(pasted.status, TypingStatus::Failed);
    assert!(pasted.reward.is_none());

    // The 90 s start-to-start cooldown applies even after a failure.
    assert!(matches!(
        play(&store, user, start.clone()).await,
        Err(TypingError::Cooldown(_))
    ));
    reset_cooldown(&store, player).await;
    play(&store, user, start.clone()).await.unwrap();
    let text = canonical(&store, player).await;
    // Thirty of the 45 seconds have passed.
    sqlx::query(
        "UPDATE minigame_typing_runs SET deadline = clock_timestamp() + interval '15 seconds' \
          WHERE player_id = $1",
    )
    .bind(player)
    .execute(store.pool())
    .await
    .unwrap();
    let solved = play(&store, user, TypingInput::Submit(format!(" {text}\n")))
        .await
        .unwrap();
    assert_eq!(solved.status, TypingStatus::Solved);
    assert_eq!(solved.reward.unwrap().money, 500);
    let expected = i64::try_from(text.chars().count()).unwrap() * 12 / 30;
    let (speed, best) = solved.wpm.unwrap();
    assert!((speed - expected).abs() <= 1, "{speed} {expected}");
    assert_eq!(speed, best);
    let wallet: i64 = sqlx::query_scalar("SELECT wallet FROM player_balances WHERE player_id = $1")
        .bind(player)
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(wallet, 500);

    // A run that outlives its deadline expires without a reward.
    reset_cooldown(&store, player).await;
    play(&store, user, start).await.unwrap();
    let text = canonical(&store, player).await;
    sqlx::query(
        "UPDATE minigame_typing_runs SET deadline = clock_timestamp() - interval '1 second' \
          WHERE player_id = $1",
    )
    .bind(player)
    .execute(store.pool())
    .await
    .unwrap();
    let late = play(&store, user, TypingInput::Submit(text)).await.unwrap();
    assert_eq!(late.status, TypingStatus::Expired);
    assert!(late.reward.is_none());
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
