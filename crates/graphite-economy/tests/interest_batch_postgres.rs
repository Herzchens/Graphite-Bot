use graphite_economy::{BankInterestService, BankService};
use graphite_store::PgStore;
use uuid::Uuid;

/// The oldest due account comes first in every batch, so a broken one must not stop the others.
#[tokio::test]
async fn one_broken_account_does_not_stop_the_interest_of_the_others() {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        eprintln!("DATABASE_URL is not set; skipping PostgreSQL integration test");
        return;
    };
    let store = PgStore::connect(&database_url).await.unwrap();
    store.migrate().await.unwrap();

    let broken = saver(&store, 3).await;
    let healthy = saver(&store, 1).await;
    sqlx::query(
        "UPDATE bank_lots SET principal_remaining = principal_remaining - 1 WHERE player_id = $1",
    )
    .bind(broken)
    .execute(store.pool())
    .await
    .unwrap();

    let interest = BankInterestService::new(store.clone());
    let batch = interest.accrue_due_interest_batch(1_000).await.unwrap();
    assert!(batch.players_failed >= 1);
    assert!(batch.first_failure.is_some());
    assert_eq!(bank_of(&store, healthy).await, 100_004);
    assert_eq!(bank_of(&store, broken).await, 100_000);

    // Nothing is lost: the missed days are paid once the account is repaired.
    sqlx::query(
        "UPDATE bank_lots SET principal_remaining = principal_remaining + 1 WHERE player_id = $1",
    )
    .bind(broken)
    .execute(store.pool())
    .await
    .unwrap();
    interest.accrue_due_interest_batch(1_000).await.unwrap();
    assert_eq!(bank_of(&store, broken).await, 100_012);
    assert_eq!(bank_of(&store, healthy).await, 100_004);
}

/// Every deposit makes a lot, so an old account has thousands of them.
#[tokio::test]
async fn thousands_of_deposits_do_not_slow_the_bank_down() {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        eprintln!("DATABASE_URL is not set; skipping PostgreSQL integration test");
        return;
    };
    let store = PgStore::connect(&database_url).await.unwrap();
    store.migrate().await.unwrap();
    let player = saver(&store, 5).await;
    let discord = player.as_u128() >> 66;
    sqlx::query(
        "WITH old AS (DELETE FROM bank_lots WHERE player_id = $1 RETURNING *) \
         INSERT INTO bank_lots (id, player_id, principal_remaining, deposited_at, \
                                created_by_operation_id) \
         SELECT gen_random_uuid(), player_id, 1000000, deposited_at, created_by_operation_id \
           FROM old, generate_series(1, 10000)",
    )
    .bind(player)
    .execute(store.pool())
    .await
    .unwrap();
    sqlx::query("UPDATE player_balances SET bank = 10000000000 WHERE player_id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();

    let began = std::time::Instant::now();
    BankInterestService::new(store.clone())
        .accrue_due_interest_batch(1_000)
        .await
        .unwrap();
    let bank = bank_of(&store, player).await;
    assert!(bank > 10_000_000_000);
    let receipt = BankService::new(store.clone())
        .withdraw(
            u64::try_from(discord).unwrap(),
            9_000_000_000,
            &format!("test:out:{player}"),
        )
        .await
        .unwrap();
    let took = began.elapsed();
    let (lots, open): (i64, i64) = sqlx::query_as(
        "SELECT SUM(principal_remaining)::BIGINT, COUNT(*) FILTER (WHERE principal_remaining > 0) \
           FROM bank_lots WHERE player_id = $1",
    )
    .bind(player)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(lots, bank_of(&store, player).await, "{receipt:?}");
    assert!(
        (900..=1_010).contains(&open),
        "oldest lots are emptied first, {open} left"
    );
    assert!(took < std::time::Duration::from_secs(6), "took {took:?}");
}

/// A player with 100,000 Money in the Bank whose interest is `days` days late.
async fn saver(store: &PgStore, days: i32) -> Uuid {
    let player = Uuid::now_v7();
    let discord = i64::try_from(player.as_u128() >> 66).unwrap();
    sqlx::query("INSERT INTO players (id, discord_user_id, status) VALUES ($1, $2, 'ACTIVE')")
        .bind(player)
        .bind(discord)
        .execute(store.pool())
        .await
        .unwrap();
    sqlx::query("INSERT INTO player_balances (player_id, wallet) VALUES ($1, 100000)")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    BankService::new(store.clone())
        .deposit(discord.unsigned_abs(), 100_000, &format!("test:{player}"))
        .await
        .unwrap();
    sqlx::query(
        "UPDATE bank_interest_state SET last_accrual_day = (now() AT TIME ZONE 'UTC')::date - $2 \
          WHERE player_id = $1",
    )
    .bind(player)
    .bind(days)
    .execute(store.pool())
    .await
    .unwrap();
    player
}

async fn bank_of(store: &PgStore, player: Uuid) -> i64 {
    sqlx::query_scalar("SELECT bank FROM player_balances WHERE player_id = $1")
        .bind(player)
        .fetch_one(store.pool())
        .await
        .unwrap()
}
