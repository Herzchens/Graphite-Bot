use graphite_content::packs::guessr_items;
use graphite_services::{
    DailyGuessrReceiptV1, GuessrLanguage, GuessrStreakError, GuessrStreakInput, GuessrStreakStatus,
    commit_daily_guessr_request_v1,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

async fn play(
    store: &PgStore,
    user: u64,
    input: GuessrStreakInput,
) -> Result<DailyGuessrReceiptV1, GuessrStreakError> {
    let tx = store.pool().begin().await.unwrap();
    commit_daily_guessr_request_v1(tx, user, &format!("test:daily:{}", Uuid::now_v7()), input).await
}

fn start() -> GuessrStreakInput {
    GuessrStreakInput::Start(GuessrLanguage::English)
}

async fn current_answer(store: &PgStore, player: Uuid) -> String {
    let (items, round): (Vec<String>, i16) =
        sqlx::query_as("SELECT items, round FROM minigame_daily_guessr WHERE player_id = $1")
            .bind(player)
            .fetch_one(store.pool())
            .await
            .unwrap();
    let id = &items[usize::try_from(round).unwrap()];
    guessr_items()
        .iter()
        .find(|item| &item.id == id)
        .unwrap()
        .answer
        .clone()
}

#[tokio::test]
async fn a_perfect_board_pays_four_thousand_once_and_the_day_is_then_used() {
    let Some(store) = test_store().await else {
        return;
    };
    let (user, player) = register(&store).await;
    let before = wallet(&store, player).await;
    let first = play(&store, user, start()).await.unwrap();
    assert_eq!((first.round, first.correct), (1, 0));
    let again = play(&store, user, start()).await.unwrap();
    assert_eq!(
        again.prompt, first.prompt,
        "starting again shows the same board"
    );
    let mut last = first;
    for _ in 0..5 {
        tokio::time::sleep(std::time::Duration::from_millis(900)).await;
        let answer = current_answer(&store, player).await;
        last = play(&store, user, GuessrStreakInput::Answer(answer))
            .await
            .unwrap();
    }
    assert_eq!((last.status, last.correct), (GuessrStreakStatus::Over, 5));
    assert_eq!(last.reward.unwrap().money, 4_000);
    assert_eq!(wallet(&store, player).await, before + 4_000);
    assert!(matches!(
        play(&store, user, GuessrStreakInput::Answer("x".into())).await,
        Err(GuessrStreakError::DailyDone)
    ));
    let shown = play(&store, user, start()).await.unwrap();
    assert_eq!(shown.status, GuessrStreakStatus::Over);
    assert!(shown.reward.is_none(), "the day pays once");
    assert_eq!(wallet(&store, player).await, before + 4_000);
}

#[tokio::test]
async fn a_late_answer_settles_the_board_with_the_correct_answers_so_far() {
    let Some(store) = test_store().await else {
        return;
    };
    let (user, player) = register(&store).await;
    let before = wallet(&store, player).await;
    play(&store, user, start()).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(900)).await;
    let answer = current_answer(&store, player).await;
    let second = play(&store, user, GuessrStreakInput::Answer(answer))
        .await
        .unwrap();
    assert_eq!((second.round, second.correct), (2, 1));
    sqlx::query(
        "UPDATE minigame_daily_guessr SET expires_at = clock_timestamp() - interval '1 second' \
         WHERE player_id = $1",
    )
    .bind(player)
    .execute(store.pool())
    .await
    .unwrap();
    let answer = current_answer(&store, player).await;
    let late = play(&store, user, GuessrStreakInput::Answer(answer))
        .await
        .unwrap();
    assert_eq!((late.status, late.correct), (GuessrStreakStatus::Over, 1));
    assert!(!late.previous.unwrap().correct);
    assert_eq!(late.reward.unwrap().money, 800);
    assert_eq!(wallet(&store, player).await, before + 800);
}

#[tokio::test]
async fn answering_before_starting_is_rejected() {
    let Some(store) = test_store().await else {
        return;
    };
    let (user, _) = register(&store).await;
    assert!(matches!(
        play(&store, user, GuessrStreakInput::Answer("x".into())).await,
        Err(GuessrStreakError::NoRun)
    ));
}

async fn wallet(store: &PgStore, player: Uuid) -> i64 {
    sqlx::query_scalar("SELECT wallet FROM player_balances WHERE player_id = $1")
        .bind(player)
        .fetch_one(store.pool())
        .await
        .unwrap()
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
