use graphite_services::{PayError, commit_pay_request_v1};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

async fn pay(
    store: &PgStore,
    sender: u64,
    key: &str,
    recipient: u64,
    amount: i64,
) -> Result<graphite_services::PayReceiptV1, PayError> {
    commit_pay_request_v1(
        store.pool().begin().await.unwrap(),
        sender,
        key,
        recipient,
        amount,
    )
    .await
}

fn key() -> String {
    format!("test:pay:{}", Uuid::now_v7())
}

#[tokio::test]
async fn pay_enforces_gates_moves_money_replays_and_limits() {
    let Some(store) = test_store().await else {
        return;
    };
    let (alice, alice_id) = register(&store).await;
    let (bob, bob_id) = register(&store).await;
    sqlx::query("UPDATE player_balances SET wallet = 1000000 WHERE player_id = $1")
        .bind(alice_id)
        .execute(store.pool())
        .await
        .unwrap();

    // Basic rejections happen before any mutation.
    assert!(matches!(
        pay(&store, alice, &key(), alice, 5).await,
        Err(PayError::SelfPay)
    ));
    assert!(matches!(
        pay(&store, alice, &key(), bob, 0).await,
        Err(PayError::InvalidAmount)
    ));
    assert!(matches!(
        pay(&store, alice, &key(), u64::MAX / 4, 5).await,
        Err(PayError::RecipientNotRegistered)
    ));
    // A brand-new account fails the 72h / Level 10 gate.
    assert!(matches!(
        pay(&store, alice, &key(), bob, 100).await,
        Err(PayError::FreshAccountGate)
    ));

    // Age the account and raise it to a high Account Level.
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

    let first_key = key();
    let receipt = pay(&store, alice, &first_key, bob, 40_000).await.unwrap();
    assert_eq!(receipt.amount, 40_000);
    assert_eq!(receipt.sender_wallet_after, 960_000);
    assert_eq!(wallet(&store, alice_id).await, 960_000);
    assert_eq!(wallet(&store, bob_id).await, 40_000);

    // Replay returns the same receipt and moves nothing.
    assert_eq!(
        pay(&store, alice, &first_key, bob, 40_000).await.unwrap(),
        receipt
    );
    assert_eq!(wallet(&store, bob_id).await, 40_000);
    // Same key with different provenance is a conflict.
    assert!(matches!(
        pay(&store, alice, &first_key, bob, 41_000).await,
        Err(PayError::IdempotencyConflict)
    ));

    // 5 s cooldown between successful pays.
    assert!(matches!(
        pay(&store, alice, &key(), bob, 10).await,
        Err(PayError::Cooldown { .. })
    ));
    let ledger_sum: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(p.amount), 0)::BIGINT FROM ledger_postings p JOIN ledger_transactions t ON t.id = p.transaction_id WHERE t.operation_id = $1",
    )
    .bind(receipt.operation_id)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(ledger_sum, 0);

    // Insufficient Wallet.
    clear_cooldown(&store, alice_id).await;
    assert!(matches!(
        pay(&store, bob, &key(), alice, 1).await,
        Err(PayError::FreshAccountGate)
    ));
    sqlx::query("UPDATE player_balances SET wallet = 5 WHERE player_id = $1")
        .bind(alice_id)
        .execute(store.pool())
        .await
        .unwrap();
    assert!(matches!(
        pay(&store, alice, &key(), bob, 6).await,
        Err(PayError::InsufficientWallet { .. })
    ));

    // Rolling 24h cap: the level here is well above 10, so push past the cap with history rows.
    sqlx::query("UPDATE player_balances SET wallet = 20000000 WHERE player_id = $1")
        .bind(alice_id)
        .execute(store.pool())
        .await
        .unwrap();
    let cap_error = pay(&store, alice, &key(), bob, 10_000_001)
        .await
        .unwrap_err();
    assert!(
        matches!(cap_error, PayError::DailyCap { .. }),
        "{cap_error:?}"
    );

    // Hourly limit: 29 more recent transfers (plus the first) hit the 30 limit.
    let op_ids = seed_history(&store, alice_id, bob_id, 29).await;
    assert_eq!(op_ids, 29);
    assert!(matches!(
        pay(&store, alice, &key(), bob, 1).await,
        Err(PayError::HourlyLimit)
    ));
}

#[tokio::test]
async fn simultaneous_opposite_pays_both_commit() {
    let Some(store) = test_store().await else {
        return;
    };
    // Fresh pairs each round: the per-sender cooldown forbids repeating one pair.
    for _ in 0..10 {
        let (first, first_id) = register(&store).await;
        let (second, second_id) = register(&store).await;
        for id in [first_id, second_id] {
            sqlx::query("UPDATE players SET created_at = now() - interval '5 days' WHERE id = $1")
                .bind(id)
                .execute(store.pool())
                .await
                .unwrap();
            sqlx::query("UPDATE player_progression SET account_xp = 20000 WHERE player_id = $1")
                .bind(id)
                .execute(store.pool())
                .await
                .unwrap();
            sqlx::query("UPDATE player_balances SET wallet = 1000 WHERE player_id = $1")
                .bind(id)
                .execute(store.pool())
                .await
                .unwrap();
        }
        let (a_key, b_key) = (key(), key());
        let (a, b) = tokio::join!(
            pay(&store, first, &a_key, second, 5),
            pay(&store, second, &b_key, first, 7),
        );
        a.unwrap();
        b.unwrap();
        assert_eq!(wallet(&store, first_id).await, 1_002);
        assert_eq!(wallet(&store, second_id).await, 998);
    }
}

async fn seed_history(store: &PgStore, sender: Uuid, recipient: Uuid, count: usize) -> usize {
    for index in 0..count {
        let operation_id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO operations (id, external_request_key, actor_discord_user_id, player_id, kind, state, policy_version, request_hash, rng_root) \
             VALUES ($1, $2, (SELECT discord_user_id FROM players WHERE id = $3), $3, 'PAY', 'COMMITTED', 1, $4, $5)",
        )
        .bind(operation_id)
        .bind(format!("test:pay-history:{operation_id}"))
        .bind(sender)
        .bind([1_u8; 32].as_slice())
        .bind([2_u8; 32].as_slice())
        .execute(store.pool())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO player_pay_transfers (operation_id, sender_id, recipient_id, amount, created_at) \
             VALUES ($1, $2, $3, 1, now() - interval '10 minutes' - ($4::int * interval '1 second'))",
        )
        .bind(operation_id)
        .bind(sender)
        .bind(recipient)
        .bind(i32::try_from(index).unwrap())
        .execute(store.pool())
        .await
        .unwrap();
    }
    count
}

async fn clear_cooldown(store: &PgStore, sender: Uuid) {
    sqlx::query("UPDATE player_pay_transfers SET created_at = created_at - interval '1 minute' WHERE sender_id = $1")
        .bind(sender)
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
