use graphite_content::packs::trivia_items;
use graphite_services::{
    TriviaDifficulty, TriviaError, TriviaInput, TriviaLanguage, TriviaReceiptV1, TriviaStatus,
    commit_trivia_request_v1,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

async fn play(
    store: &PgStore,
    user: u64,
    input: TriviaInput,
) -> Result<TriviaReceiptV1, TriviaError> {
    let tx = store.pool().begin().await.unwrap();
    commit_trivia_request_v1(tx, user, &format!("test:trivia:{}", Uuid::now_v7()), input).await
}

fn start(questions: u8) -> TriviaInput {
    TriviaInput::Start {
        language: TriviaLanguage::English,
        difficulty: TriviaDifficulty::Easy,
        questions,
        topic: None,
    }
}

async fn current_answer(store: &PgStore, player: Uuid) -> String {
    let id: String =
        sqlx::query_scalar("SELECT current_id FROM minigame_trivia_runs WHERE player_id = $1")
            .bind(player)
            .fetch_one(store.pool())
            .await
            .unwrap();
    trivia_items()
        .iter()
        .find(|item| item.id == id)
        .unwrap()
        .answer
        .clone()
}

#[tokio::test]
async fn trivia_solo_scores_answers_pays_nothing_and_enforces_its_limits() {
    let Some(store) = test_store().await else {
        return;
    };
    let (user, player) = register(&store).await;
    let wallet_before: i64 =
        sqlx::query_scalar("SELECT wallet FROM player_balances WHERE player_id = $1")
            .bind(player)
            .fetch_one(store.pool())
            .await
            .unwrap();

    assert!(matches!(
        play(&store, user, TriviaInput::Answer("x".into())).await,
        Err(TriviaError::NoRun)
    ));
    assert!(matches!(
        play(&store, user, start(0)).await,
        Err(TriviaError::QuestionCount)
    ));
    let first = play(&store, user, start(2)).await.unwrap();
    assert_eq!(first.status, TriviaStatus::Asked);
    assert_eq!(first.question.as_ref().unwrap().number, 1);
    assert_eq!(first.question.as_ref().unwrap().seconds, 45);
    // A second start while the run is open is refused.
    assert!(matches!(
        play(&store, user, start(2)).await,
        Err(TriviaError::RunOpen)
    ));

    // Correct answer: scored, next question issued, exact canonical text accepted.
    let answer = current_answer(&store, player).await;
    let second = play(&store, user, TriviaInput::Answer(answer.to_uppercase()))
        .await
        .unwrap();
    assert!(second.previous.as_ref().unwrap().correct);
    assert_eq!(
        (second.correct, second.question.as_ref().unwrap().number),
        (1, 2)
    );
    // Wrong answer on the last question finishes the run and reveals the canonical answer.
    let canonical = current_answer(&store, player).await;
    let done = play(&store, user, TriviaInput::Answer("definitely wrong".into()))
        .await
        .unwrap();
    assert_eq!(done.status, TriviaStatus::Finished);
    assert!(!done.previous.as_ref().unwrap().correct);
    assert_eq!(done.previous.unwrap().answer, canonical);
    assert_eq!((done.correct, done.total), (1, 2));
    assert!(done.question.is_none());

    // The 10 s start floor applies even after the run ended.
    assert!(matches!(
        play(&store, user, start(1)).await,
        Err(TriviaError::TooFast(_))
    ));
    // Practice only: the wallet never moved.
    let wallet: i64 = sqlx::query_scalar("SELECT wallet FROM player_balances WHERE player_id = $1")
        .bind(player)
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(wallet, wallet_before);
}

#[tokio::test]
async fn a_late_answer_expires_the_run_without_scoring() {
    let Some(store) = test_store().await else {
        return;
    };
    let (user, player) = register(&store).await;
    play(&store, user, start(3)).await.unwrap();
    let answer = current_answer(&store, player).await;
    sqlx::query(
        "UPDATE minigame_trivia_runs SET deadline = clock_timestamp() - interval '1 second' \
         WHERE player_id = $1",
    )
    .bind(player)
    .execute(store.pool())
    .await
    .unwrap();
    let late = play(&store, user, TriviaInput::Answer(answer))
        .await
        .unwrap();
    assert_eq!(late.status, TriviaStatus::Expired);
    assert!(!late.previous.unwrap().correct);
    assert_eq!(late.correct, 0);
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
