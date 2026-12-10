use graphite_content::packs::guessr_items;
use graphite_services::{
    GuessrDifficulty, GuessrError, GuessrInput, GuessrLanguage, GuessrReceiptV1, GuessrStatus,
    commit_guessr_request_v1,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

async fn play(
    store: &PgStore,
    user: u64,
    input: GuessrInput,
) -> Result<GuessrReceiptV1, GuessrError> {
    let tx = store.pool().begin().await.unwrap();
    commit_guessr_request_v1(tx, user, &format!("test:guessr:{}", Uuid::now_v7()), input).await
}

fn start() -> GuessrInput {
    GuessrInput::Start(GuessrLanguage::English, GuessrDifficulty::Easy)
}

async fn current_item(store: &PgStore, player: Uuid) -> (String, String) {
    let id: String =
        sqlx::query_scalar("SELECT item_id FROM minigame_guessr_runs WHERE player_id = $1")
            .bind(player)
            .fetch_one(store.pool())
            .await
            .unwrap();
    let item = guessr_items().iter().find(|item| item.id == id).unwrap();
    (item.answer.clone(), item.difficulty.clone())
}

async fn wallet(store: &PgStore, player: Uuid) -> i64 {
    sqlx::query_scalar("SELECT wallet FROM player_balances WHERE player_id = $1")
        .bind(player)
        .fetch_one(store.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_correct_guess_pays_the_reduced_base_once_and_the_start_cooldown_holds() {
    let Some(store) = test_store().await else {
        return;
    };
    let (user, player) = register(&store).await;
    assert!(matches!(
        play(&store, user, GuessrInput::Answer("x".into())).await,
        Err(GuessrError::NoRound)
    ));
    let before = wallet(&store, player).await;
    let round = play(&store, user, start()).await.unwrap();
    assert_eq!(round.status, GuessrStatus::Active);
    assert!(round.hint.is_empty() && !round.prompt.is_empty());
    assert!(matches!(
        play(&store, user, start()).await,
        Err(GuessrError::RoundOpen)
    ));
    let (answer, _) = current_item(&store, player).await;
    tokio::time::sleep(std::time::Duration::from_millis(900)).await;
    let revealed = play(&store, user, GuessrInput::Reveal).await.unwrap();
    assert_eq!(revealed.reveals, 1);
    assert_eq!(
        revealed.hint.chars().filter(|c| *c == '_').count(),
        answer.chars().filter(|c| c.is_alphanumeric()).count()
    );
    tokio::time::sleep(std::time::Duration::from_millis(900)).await;
    let won = play(&store, user, GuessrInput::Answer(answer.to_lowercase()))
        .await
        .unwrap();
    assert_eq!(won.status, GuessrStatus::Correct);
    // Easy anchor 600 less one reveal (15%) is 510, rounded to 500.
    assert_eq!(won.reward.unwrap().money, 500);
    assert_eq!(wallet(&store, player).await, before + 500);
    assert!(matches!(
        play(&store, user, start()).await,
        Err(GuessrError::Cooldown(_))
    ));
}

#[tokio::test]
async fn one_wrong_guess_ends_the_round_without_reward() {
    let Some(store) = test_store().await else {
        return;
    };
    let (user, player) = register(&store).await;
    let before = wallet(&store, player).await;
    play(&store, user, start()).await.unwrap();
    let (answer, _) = current_item(&store, player).await;
    tokio::time::sleep(std::time::Duration::from_millis(900)).await;
    let lost = play(&store, user, GuessrInput::Answer("not a country".into()))
        .await
        .unwrap();
    assert_eq!(lost.status, GuessrStatus::Wrong);
    assert_eq!(lost.answer.as_deref(), Some(answer.as_str()));
    assert!(lost.reward.is_none());
    assert_eq!(wallet(&store, player).await, before);
    assert!(matches!(
        play(&store, user, GuessrInput::Answer(answer)).await,
        Err(GuessrError::NoRound)
    ));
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
