use graphite_services::{
    ChainLanguage, HangmanDifficulty, HangmanInput, HangmanStatus, MathProfile, MathRushError,
    MathRushInput, WordleError, WordleInput, WordleStatus, bomb_party_create_v1,
    bomb_party_leave_v1, commit_hangman_request_v1, commit_math_rush_request_v1,
    commit_wordle_request_v1,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

#[tokio::test]
async fn math_rush_pays_a_finished_run_once_from_the_envelope() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    let play = async |request: &str, input: MathRushInput| {
        let tx = store.pool().begin().await.unwrap();
        commit_math_rush_request_v1(tx, discord, request, input).await
    };
    let key = || Uuid::now_v7().to_string();

    assert!(matches!(
        play(&key(), MathRushInput::Skip).await,
        Err(MathRushError::NoRun)
    ));
    let started = play(&key(), MathRushInput::Start(MathProfile::Arithmetic))
        .await
        .unwrap();
    assert_eq!(started.seconds_left, 60);
    assert!(started.problem.is_some());
    assert!(matches!(
        play(&key(), MathRushInput::Start(MathProfile::Arithmetic)).await,
        Err(MathRushError::RunLive)
    ));
    // Every problem is non-negative, so -1 is always wrong.
    let wrong = play(&key(), MathRushInput::Answer(-1)).await.unwrap();
    assert_eq!(wrong.accepted, Some(false));
    assert_eq!(wrong.problem, started.problem);
    assert!(matches!(
        play(&key(), MathRushInput::Skip).await,
        Err(MathRushError::TooFast)
    ));

    // Finish the run with a Gold performance.
    sqlx::query(
        "UPDATE minigame_math_runs SET correct = 15, mistakes = 1,                 deadline = clock_timestamp() - interval '1 second' WHERE player_id = $1",
    )
    .bind(player)
    .execute(store.pool())
    .await
    .unwrap();
    let settle_key = key();
    let settled = play(&settle_key, MathRushInput::Skip).await.unwrap();
    let result = settled.finished.clone().unwrap();
    assert_eq!(
        (result.money, result.activity_xp, result.account_xp),
        (1_000, 4, 1)
    );
    assert_eq!(
        play(&settle_key, MathRushInput::Skip).await.unwrap(),
        settled
    );
    let ledger: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM ledger_transactions l JOIN operations o ON o.id = l.operation_id           WHERE o.player_id = $1 AND l.kind = 'MINIGAME_REWARD'",
    )
    .bind(player)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(ledger, 1);
    // The 90 s start-to-start cooldown still holds.
    assert!(matches!(
        play(&key(), MathRushInput::Start(MathProfile::Arithmetic)).await,
        Err(MathRushError::Cooldown(_))
    ));

    // An exhausted bucket pays nothing rather than a partial reward.
    sqlx::query(
        "UPDATE minigame_budgets SET paid_start_at = NULL, money_millis = 0,                 refilled_at = clock_timestamp() WHERE player_id = $1",
    )
    .bind(player)
    .execute(store.pool())
    .await
    .unwrap();
    play(&key(), MathRushInput::Start(MathProfile::Arithmetic))
        .await
        .unwrap();
    sqlx::query(
        "UPDATE minigame_math_runs SET correct = 20,                 deadline = clock_timestamp() - interval '1 second' WHERE player_id = $1",
    )
    .bind(player)
    .execute(store.pool())
    .await
    .unwrap();
    let dry = play(&key(), MathRushInput::Skip).await.unwrap();
    assert_eq!(dry.finished.unwrap().money, 0);

    // A frozen account cannot play.
    sqlx::query("UPDATE players SET status = 'SOFT_FROZEN' WHERE id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    assert!(matches!(
        play(&key(), MathRushInput::Start(MathProfile::Arithmetic)).await,
        Err(MathRushError::Progression(_))
    ));
}

#[tokio::test]
async fn wordle_pays_a_solve_once_and_blocks_the_other_game() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    let play = async |request: &str, input: WordleInput| {
        let tx = store.pool().begin().await.unwrap();
        commit_wordle_request_v1(tx, discord, request, input).await
    };
    let key = || Uuid::now_v7().to_string();
    play(&key(), WordleInput::Start { hard: false })
        .await
        .unwrap();
    let tx = store.pool().begin().await.unwrap();
    assert!(matches!(
        commit_math_rush_request_v1(
            tx,
            discord,
            &key(),
            MathRushInput::Start(MathProfile::Arithmetic)
        )
        .await,
        Err(MathRushError::OtherGameLive)
    ));
    assert!(matches!(
        play(&key(), WordleInput::Guess("zzzzz".to_owned())).await,
        Err(WordleError::UnknownWord)
    ));
    sqlx::query("UPDATE minigame_wordle_runs SET secret = 'crane' WHERE player_id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    let miss = play(&key(), WordleInput::Guess("mouth".to_owned()))
        .await
        .unwrap();
    assert_eq!(miss.status, WordleStatus::Active);
    assert_eq!(miss.secret, None);
    sqlx::query("UPDATE minigame_wordle_runs SET next_input_at = now() WHERE player_id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    assert!(matches!(
        play(&key(), WordleInput::Guess("mouth".to_owned())).await,
        Err(WordleError::Repeated)
    ));
    let solve_key = key();
    let solved = play(&solve_key, WordleInput::Guess("crane".to_owned()))
        .await
        .unwrap();
    assert_eq!(solved.status, WordleStatus::Solved);
    assert_eq!(solved.reward.unwrap().money, 1_500);
    assert_eq!(
        play(&solve_key, WordleInput::Guess("crane".to_owned()))
            .await
            .unwrap(),
        solved
    );
    assert!(matches!(
        play(&key(), WordleInput::Start { hard: false }).await,
        Err(WordleError::Cooldown(_))
    ));
}

#[tokio::test]
async fn hangman_pays_a_solve_once() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    let play = async |request: &str, input: HangmanInput| {
        let tx = store.pool().begin().await.unwrap();
        commit_hangman_request_v1(tx, discord, request, input).await
    };
    let key = || Uuid::now_v7().to_string();
    play(&key(), HangmanInput::Start(HangmanDifficulty::Hard))
        .await
        .unwrap();
    sqlx::query("UPDATE minigame_hangman_runs SET secret = 'noon' WHERE player_id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    let miss = play(&key(), HangmanInput::Letter('z')).await.unwrap();
    assert_eq!((miss.mistakes, miss.shown.as_str()), (1, "____"));
    sqlx::query("UPDATE minigame_hangman_runs SET next_input_at = now() WHERE player_id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    let solve_key = key();
    let answer = HangmanInput::Answer("noon".to_owned());
    let solved = play(&solve_key, answer.clone()).await.unwrap();
    assert_eq!(solved.status, HangmanStatus::Solved);
    assert_eq!(solved.reward.unwrap().money, 1_250);
    assert_eq!(play(&solve_key, answer).await.unwrap(), solved);
}

#[tokio::test]
async fn rebirths_raise_activity_xp_and_nothing_else() {
    let Some(store) = test_store().await else {
        return;
    };
    let solve = async |rebirths: i64| {
        let (discord, player) = register(&store).await;
        sqlx::query("UPDATE players SET rebirth_count = $1 WHERE id = $2")
            .bind(rebirths)
            .bind(player)
            .execute(store.pool())
            .await
            .unwrap();
        let play = async |input: HangmanInput| {
            let tx = store.pool().begin().await.unwrap();
            commit_hangman_request_v1(tx, discord, &Uuid::now_v7().to_string(), input)
                .await
                .unwrap()
        };
        play(HangmanInput::Start(HangmanDifficulty::Hard)).await;
        sqlx::query("UPDATE minigame_hangman_runs SET secret = 'noon' WHERE player_id = $1")
            .bind(player)
            .execute(store.pool())
            .await
            .unwrap();
        play(HangmanInput::Answer("noon".to_owned()))
            .await
            .reward
            .unwrap()
    };
    let (ordinary, reborn) = (solve(0).await, solve(20).await);
    assert_eq!(ordinary.money, reborn.money);
    assert_eq!(ordinary.account_xp, reborn.account_xp);
    // 20 Rebirths add 18.96%, to the nearest point.
    let expected = (ordinary.activity_xp * 11_896 + 5_000) / 10_000;
    assert!(expected > ordinary.activity_xp);
    assert_eq!(reborn.activity_xp, expected);
}

#[tokio::test]
async fn a_player_is_in_one_minigame_at_a_time_across_solo_and_multiplayer() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    let pool = store.pool();
    let start = async || {
        let tx = pool.begin().await.unwrap();
        let request = Uuid::now_v7().to_string();
        commit_math_rush_request_v1(
            tx,
            discord,
            &request,
            MathRushInput::Start(MathProfile::Arithmetic),
        )
        .await
    };
    let lobby =
        async || bomb_party_create_v1(pool, 1, discord, discord, ChainLanguage::English).await;
    lobby().await.unwrap();
    assert!(matches!(start().await, Err(MathRushError::OtherGameLive)));
    bomb_party_leave_v1(pool, discord, discord).await.unwrap();
    start().await.unwrap();
    // The refusal names the Solo game: there is no other match to look for.
    assert_eq!(
        lobby().await.unwrap_err().to_string(),
        "finish your solo game first"
    );
    // A run that ran out no longer holds the player.
    sqlx::query("UPDATE minigame_math_runs SET deadline = clock_timestamp() WHERE player_id = $1")
        .bind(player)
        .execute(pool)
        .await
        .unwrap();
    lobby().await.unwrap();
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
