use graphite_services::{
    QuestBoard, QuestBoardError, commit_quest_claim_request_v1, commit_quest_reroll_request_v1,
    load_quest_boards_v1,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

#[tokio::test]
async fn boards_generate_once_progress_from_committed_operations_and_claim_once() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    let boards = load(&store, discord).await;
    assert_eq!(boards.len(), 6);
    assert!(
        boards
            .iter()
            .all(|q| q.current && !q.claimed && q.progress == 0)
    );
    assert_eq!(boards, load(&store, discord).await);
    for board in ["DAILY", "WEEKLY"] {
        let mut templates: Vec<_> = boards
            .iter()
            .filter(|q| q.board == board)
            .map(|q| q.template.clone())
            .collect();
        templates.sort();
        templates.dedup();
        assert_eq!(templates.len(), 3);
    }
    assert!(matches!(
        claim(&store, discord, &key()).await,
        Err(QuestBoardError::NothingToClaim)
    ));

    // Enough committed activity to complete every possible daily and weekly goal.
    complete_everything(&store, discord, player).await;
    let done = load(&store, discord).await;
    assert!(done.iter().all(|q| q.progress == q.goal), "{done:?}");

    let wallet_before = wallet(&store, player).await;
    let claim_key = key();
    let receipt = claim(&store, discord, &claim_key).await.unwrap();
    assert_eq!(receipt.quests_claimed, 6);
    assert_eq!(
        receipt.money,
        done.iter().map(|q| q.reward_money).sum::<i64>()
    );
    assert!(receipt.level_money_reward > 0, "{receipt:?}");
    let wallet_after = wallet(&store, player).await;
    assert_eq!(
        wallet_after,
        wallet_before + receipt.money + receipt.level_money_reward
    );
    assert_eq!(wallet_after, receipt.wallet_after);
    let (account_xp, activity_xp): (i64, i64) = sqlx::query_as(
        "SELECT account_xp, activity_xp_points FROM player_progression WHERE player_id = $1",
    )
    .bind(player)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(account_xp, receipt.account_xp);
    assert_eq!(activity_xp, receipt.activity_xp);

    assert_eq!(claim(&store, discord, &claim_key).await.unwrap(), receipt);
    assert!(matches!(
        claim(&store, discord, &key()).await,
        Err(QuestBoardError::NothingToClaim)
    ));
    assert_eq!(wallet(&store, player).await, wallet_after);
    assert!(matches!(
        reroll(&store, discord, &key(), QuestBoard::Daily, 0).await,
        Err(QuestBoardError::NotRerollable)
    ));
}

#[tokio::test]
async fn rerolls_are_free_once_then_charged_and_reset_progress() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    let before = load(&store, discord).await;
    let first_key = key();
    let first = reroll(&store, discord, &first_key, QuestBoard::Daily, 1)
        .await
        .unwrap();
    assert_eq!(first.cost, 0);
    let old = before
        .iter()
        .find(|q| q.board == "DAILY" && q.slot == 1)
        .unwrap();
    assert_ne!(first.template, old.template);
    assert_eq!(
        reroll(&store, discord, &first_key, QuestBoard::Daily, 1)
            .await
            .unwrap(),
        first
    );

    // Unaffordable paid reroll leaves the board and counter untouched.
    sqlx::query("UPDATE player_balances SET wallet = 0 WHERE player_id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    let board = load(&store, discord).await;
    assert!(
        reroll(&store, discord, &key(), QuestBoard::Daily, 1)
            .await
            .is_err()
    );
    assert_eq!(load(&store, discord).await, board);

    sqlx::query("UPDATE player_balances SET wallet = 1000000 WHERE player_id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    for expected in [5_000, 15_000, 45_000, 135_000] {
        let paid = reroll(&store, discord, &key(), QuestBoard::Daily, 1)
            .await
            .unwrap();
        assert_eq!(paid.cost, expected);
    }
    assert_eq!(wallet(&store, player).await, 1_000_000 - 200_000);
    assert!(matches!(
        reroll(&store, discord, &key(), QuestBoard::Daily, 1).await,
        Err(QuestBoardError::RerollsExhausted)
    ));
    // The weekly counter is independent.
    assert_eq!(
        reroll(&store, discord, &key(), QuestBoard::Weekly, 0)
            .await
            .unwrap()
            .cost,
        0
    );
    assert!(matches!(
        reroll(&store, discord, &key(), QuestBoard::Weekly, 3).await,
        Err(QuestBoardError::InvalidSlot)
    ));
}

#[tokio::test]
async fn a_real_mining_receipt_counts_toward_expedition_and_block_objectives() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    let receipt = graphite_services::commit_manual_mining_request_v1(
        store.pool().begin().await.unwrap(),
        discord,
        &key(),
        graphite_services::MiningDepth::Surface,
    )
    .await
    .unwrap();
    for (template, expected) in [
        ("MINE_EXPEDITIONS", 1),
        ("MINE_BLOCKS", i64::from(receipt.roll_count)),
        ("KILL_MONSTERS", 0),
        ("FISH_CASTS", 0),
    ] {
        let progress: i64 = sqlx::query_scalar(
            "SELECT graphite_quest_progress($1, $2, now() - interval '1 hour', now() + interval '1 hour')",
        )
        .bind(player)
        .bind(template)
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(progress, expected, "{template}");
    }
}

/// Inserts committed activity operations covering all templates up to the largest weekly goal.
#[tokio::test]
async fn a_past_quest_is_closed_unfinished_or_waits_to_be_claimed() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    load(&store, discord).await;
    complete_everything(&store, discord, player).await;
    for statement in [
        "UPDATE player_quests SET period_start = period_start - INTERVAL '3 days', \
         period_end = period_end - INTERVAL '3 days', progress_from = progress_from - INTERVAL '3 days', \
         goal = CASE slot WHEN 0 THEN 1000000 ELSE goal END \
          WHERE player_id = $1 AND board = 'DAILY'",
        "UPDATE operations SET committed_at = committed_at - INTERVAL '3 days' \
          WHERE player_id = $1 AND kind LIKE 'MANUAL%'",
    ] {
        sqlx::query(statement)
            .bind(player)
            .execute(store.pool())
            .await
            .unwrap();
    }
    let past: Vec<_> = load(&store, discord)
        .await
        .into_iter()
        .filter(|quest| !quest.current)
        .map(|quest| quest.slot)
        .collect();
    assert_eq!(past, [1, 2]);
    let states: Vec<String> = sqlx::query_scalar(
        "SELECT state FROM player_quests WHERE player_id = $1 AND board = 'DAILY' \
            AND period_end < now() ORDER BY slot",
    )
    .bind(player)
    .fetch_all(store.pool())
    .await
    .unwrap();
    assert_eq!(states, ["EXPIRED", "ACTIVE", "ACTIVE"]);
    assert!(claim(&store, discord, &key()).await.unwrap().quests_claimed >= 2);
}

async fn complete_everything(store: &PgStore, discord: u64, player: Uuid) {
    for (kind, result, count) in [
        (
            "MANUAL_MINING",
            r#"{"outcome":"Settled","roll_count":5,"encounters":[{"kills":1}]}"#,
            200,
        ),
        ("MANUAL_FISHING_CAST", "{}", 200),
    ] {
        sqlx::query(
            "INSERT INTO operations (id, external_request_key, actor_discord_user_id, player_id, \
             kind, state, policy_version, request_hash, rng_root, result, committed_at) \
             SELECT gen_random_uuid(), 'test:quest-activity:' || gen_random_uuid(), $1, $2, $3, \
             'COMMITTED', 1, decode(repeat('00', 32), 'hex'), decode(repeat('00', 32), 'hex'), \
             $4::jsonb, now() FROM generate_series(1, $5)",
        )
        .bind(i64::try_from(discord).unwrap())
        .bind(player)
        .bind(kind)
        .bind(result)
        .bind(count)
        .execute(store.pool())
        .await
        .unwrap();
    }
}

fn key() -> String {
    format!("test:quest:{}", Uuid::now_v7())
}

async fn load(store: &PgStore, discord: u64) -> Vec<graphite_services::QuestView> {
    load_quest_boards_v1(store.pool().begin().await.unwrap(), discord)
        .await
        .unwrap()
}

async fn claim(
    store: &PgStore,
    discord: u64,
    key: &str,
) -> Result<graphite_services::QuestClaimReceiptV1, QuestBoardError> {
    commit_quest_claim_request_v1(store.pool().begin().await.unwrap(), discord, key).await
}

async fn reroll(
    store: &PgStore,
    discord: u64,
    key: &str,
    board: QuestBoard,
    slot: u8,
) -> Result<graphite_services::QuestRerollReceiptV1, QuestBoardError> {
    commit_quest_reroll_request_v1(
        store.pool().begin().await.unwrap(),
        discord,
        key,
        board,
        slot,
    )
    .await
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
