use graphite_services::{
    RollbackError, RollbackOutcome, commit_pay_request_v1, repay_liability_v1,
    rollback_operation_v1,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

#[tokio::test]
async fn a_rolled_back_payment_that_was_spent_becomes_a_debt_and_is_repaid_once() {
    let Some(store) = test_store().await else {
        return;
    };
    let (alice, alice_id) = register(&store).await;
    let (bob, bob_id) = register(&store).await;
    sqlx::query("UPDATE players SET created_at = now() - interval '5 days' WHERE id = $1")
        .bind(alice_id)
        .execute(store.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE player_progression SET account_xp = 20000 WHERE player_id = $1")
        .bind(alice_id)
        .execute(store.pool())
        .await
        .unwrap();
    set_wallet(&store, alice_id, 1_000).await;
    let pay = commit_pay_request_v1(
        store.pool().begin().await.unwrap(),
        alice,
        &format!("test:pay:{}", Uuid::now_v7()),
        bob,
        1_000,
    )
    .await
    .unwrap();
    set_wallet(&store, bob_id, 300).await;

    let run = |reason| rollback_operation_v1(store.pool(), 1, pay.operation_id, reason);
    assert!(matches!(run(None).await, Ok(RollbackOutcome::Preview(_))));
    assert_eq!(wallet(&store, bob_id).await, 300);
    let Ok(RollbackOutcome::Done(done)) = run(Some("exploit")).await else {
        panic!("rollback did not run");
    };
    assert!(matches!(
        run(Some("again")).await,
        Ok(RollbackOutcome::AlreadyDone(_))
    ));
    assert_eq!(wallet(&store, alice_id).await, 1_000);
    assert_eq!(wallet(&store, bob_id).await, 0);
    assert!(matches!(
        rollback_operation_v1(store.pool(), 1, done.operation_id, None).await,
        Err(RollbackError::Irreversible(_))
    ));

    set_wallet(&store, bob_id, 1_000).await;
    assert_eq!(repay_liability_v1(store.pool(), bob).await.unwrap(), 700);
    assert_eq!(repay_liability_v1(store.pool(), bob).await.unwrap(), 0);
    assert_eq!(wallet(&store, bob_id).await, 300);
    let history: i64 =
        sqlx::query_scalar("SELECT SUM(delta)::BIGINT FROM liability_events WHERE player_id = $1")
            .bind(bob_id)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(history, 0);
}

#[tokio::test]
async fn rolling_back_a_catch_destroys_what_is_still_in_the_catch_bag() {
    let Some(store) = test_store().await else {
        return;
    };
    let (_, angler) = register(&store).await;
    let cast = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO operations (id, external_request_key, player_id, kind, state, \
             policy_version, request_hash, rng_root, committed_at) \
         VALUES ($1, $2, $3, 'MANUAL_FISHING_CAST', 'COMMITTED', 1, $4, $4, now())",
    )
    .bind(cast)
    .bind(format!("test:cast:{cast}"))
    .bind(angler)
    .bind([7_u8; 32].as_slice())
    .execute(store.pool())
    .await
    .unwrap();
    for (key, location) in [("a", "CATCH_BAG"), ("b", "EXTRACTED")] {
        sqlx::query(
            "INSERT INTO catch_lots (id, player_id, operation_id, mutation_key, definition_key, \
                 definition_version, quantity, weight_grams, location) \
             VALUES ($1, $2, $3, $4, 'resource.coal', 1, 3, 750, $5)",
        )
        .bind(Uuid::now_v7())
        .bind(angler)
        .bind(cast)
        .bind(key)
        .bind(location)
        .execute(store.pool())
        .await
        .unwrap();
    }
    let Ok(RollbackOutcome::Done(done)) =
        rollback_operation_v1(store.pool(), 1, cast, Some("exploit")).await
    else {
        panic!("rollback did not run");
    };
    assert_eq!(done.players[0].stacks_taken, ["3 x resource.coal"]);
    // The extracted lot is somewhere else now, so a person has to look.
    assert_eq!(done.players[0].needs_review.len(), 1);
    assert!(done.players[0].case_no.is_some());
    let left: Vec<String> = sqlx::query_scalar(
        "SELECT location FROM catch_lots WHERE operation_id = $1 ORDER BY mutation_key",
    )
    .bind(cast)
    .fetch_all(store.pool())
    .await
    .unwrap();
    assert_eq!(left, ["DESTROYED", "EXTRACTED"]);
}

async fn set_wallet(store: &PgStore, player: Uuid, amount: i64) {
    sqlx::query("UPDATE player_balances SET wallet = $2 WHERE player_id = $1")
        .bind(player)
        .bind(amount)
        .execute(store.pool())
        .await
        .unwrap();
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
            store
                .ensure_tos_document(&TosDocument {
                    version: 1,
                    document_url: "https://example.invalid/tos/v1".to_owned(),
                    document_sha256: [9; 32],
                })
                .await
                .unwrap();
            1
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
    let player: Uuid = sqlx::query_scalar("SELECT id FROM players WHERE discord_user_id = $1")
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
