use graphite_content::packs::guessr_items;
use graphite_services::{
    GuessrLanguage, GuessrStreakError, GuessrStreakInput, GuessrStreakReceiptV1,
    GuessrStreakStatus, commit_guessr_streak_request_v1,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

async fn play(
    store: &PgStore,
    user: u64,
    input: GuessrStreakInput,
) -> Result<GuessrStreakReceiptV1, GuessrStreakError> {
    let tx = store.pool().begin().await.unwrap();
    commit_guessr_streak_request_v1(tx, user, &format!("test:streak:{}", Uuid::now_v7()), input)
        .await
}

fn start() -> GuessrStreakInput {
    GuessrStreakInput::Start(GuessrLanguage::English)
}

async fn current_answer(store: &PgStore, player: Uuid) -> String {
    let id: String =
        sqlx::query_scalar("SELECT current_id FROM minigame_guessr_streaks WHERE player_id = $1")
            .bind(player)
            .fetch_one(store.pool())
            .await
            .unwrap();
    guessr_items()
        .iter()
        .find(|item| item.id == id)
        .unwrap()
        .answer
        .clone()
}

#[tokio::test]
async fn a_streak_continues_on_hits_pays_once_at_the_miss_and_holds_its_cooldown() {
    let Some(store) = test_store().await else {
        return;
    };
    let (user, player) = register(&store).await;
    assert!(matches!(
        play(&store, user, GuessrStreakInput::Answer("x".into())).await,
        Err(GuessrStreakError::NoRun)
    ));
    let before = wallet(&store, player).await;
    let first = play(&store, user, start()).await.unwrap();
    assert_eq!(first.status, GuessrStreakStatus::Active);
    assert!(matches!(
        play(&store, user, start()).await,
        Err(GuessrStreakError::RunOpen)
    ));
    tokio::time::sleep(std::time::Duration::from_millis(900)).await;
    let answer = current_answer(&store, player).await;
    let second = play(&store, user, GuessrStreakInput::Answer(answer))
        .await
        .unwrap();
    assert_eq!(
        (second.status, second.correct),
        (GuessrStreakStatus::Active, 1)
    );
    assert!(second.previous.as_ref().unwrap().correct);
    assert_eq!(
        wallet(&store, player).await,
        before,
        "nothing is paid mid-run"
    );
    tokio::time::sleep(std::time::Duration::from_millis(900)).await;
    let over = play(&store, user, GuessrStreakInput::Answer("nowhere".into()))
        .await
        .unwrap();
    assert_eq!(over.status, GuessrStreakStatus::Over);
    // One correct answer: 300 x 1 + 500 x 0 = 300 base Money, paid once at the terminal.
    assert_eq!(over.reward.unwrap().money, 300);
    assert_eq!(wallet(&store, player).await, before + 300);
    assert!(matches!(
        play(&store, user, start()).await,
        Err(GuessrStreakError::Cooldown(_))
    ));
}

#[tokio::test]
async fn a_late_answer_ends_the_streak_and_a_zero_streak_pays_nothing() {
    let Some(store) = test_store().await else {
        return;
    };
    let (user, player) = register(&store).await;
    let before = wallet(&store, player).await;
    play(&store, user, start()).await.unwrap();
    let answer = current_answer(&store, player).await;
    sqlx::query(
        "UPDATE minigame_guessr_streaks SET expires_at = clock_timestamp() - interval '1 second' \
         WHERE player_id = $1",
    )
    .bind(player)
    .execute(store.pool())
    .await
    .unwrap();
    let late = play(&store, user, GuessrStreakInput::Answer(answer))
        .await
        .unwrap();
    assert_eq!(late.status, GuessrStreakStatus::Over);
    assert!(!late.previous.unwrap().correct);
    assert!(late.reward.is_none());
    assert_eq!(wallet(&store, player).await, before);
}

#[tokio::test]
async fn a_new_streak_pays_the_one_that_ran_out_of_time() {
    let Some(store) = test_store().await else {
        return;
    };
    let (user, player) = register(&store).await;
    let before = wallet(&store, player).await;
    play(&store, user, start()).await.unwrap();
    let answer = current_answer(&store, player).await;
    play(&store, user, GuessrStreakInput::Answer(answer))
        .await
        .unwrap();
    for sql in [
        "UPDATE minigame_guessr_streaks SET expires_at = clock_timestamp() WHERE player_id = $1",
        "UPDATE minigame_budgets SET guessr_streak_start_at = clock_timestamp() - interval '11 minutes' \
          WHERE player_id = $1",
    ] {
        sqlx::query(sql)
            .bind(player)
            .execute(store.pool())
            .await
            .unwrap();
    }
    let next = play(&store, user, start()).await.unwrap();
    assert_eq!((next.status, next.correct), (GuessrStreakStatus::Active, 0));
    assert_eq!(next.timed_out, Some(1));
    assert_eq!(wallet(&store, player).await, before + 300);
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
