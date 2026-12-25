use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

#[tokio::test]
async fn registration_is_idempotent_and_starter_safe() {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        eprintln!("DATABASE_URL is not set; skipping PostgreSQL integration test");
        return;
    };

    let store = PgStore::connect(&database_url).await.unwrap();
    store.migrate().await.unwrap();
    // The shared test database keeps TOS rows between runs, so rotate relative to the current one.
    let accepted_version = match store.current_tos().await.unwrap() {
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
    let raw = u64::from_be_bytes(uuid.as_bytes()[..8].try_into().unwrap());
    let discord_user_id = (raw % 8_000_000_000_000_000_000_u64).max(1);
    let request_key = format!("test:register:{uuid}");
    let fingerprint = [7_u8; 32];

    let first = store
        .register_player(
            discord_user_id,
            accepted_version,
            &fingerprint,
            &request_key,
        )
        .await
        .unwrap();
    let retry = store
        .register_player(
            discord_user_id,
            accepted_version,
            &fingerprint,
            &request_key,
        )
        .await
        .unwrap();

    assert_eq!(first, retry);
    assert_eq!(first.starter_item_count, 7);

    store
        .ensure_tos_document(&TosDocument {
            version: accepted_version + 1,
            document_url: format!("https://example.invalid/tos/v{}", accepted_version + 1),
            document_sha256: [10; 32],
        })
        .await
        .unwrap();

    let retry_after_policy_rotation = store
        .register_player(
            discord_user_id,
            accepted_version,
            &fingerprint,
            &request_key,
        )
        .await
        .unwrap();
    assert_eq!(retry_after_policy_rotation, first);

    let profile = store
        .profile_for_discord(discord_user_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(profile.player_id, first.player_id);
    assert_eq!(profile.starter_item_count, 7);
    assert_eq!(profile.wallet.get(), 0);
    assert_eq!(profile.bank.get(), 0);
    assert_eq!(profile.liability.get(), 0);

    let second_key = format!("test:register-again:{uuid}");
    let repeated_registration = store
        .register_player(
            discord_user_id,
            accepted_version + 1,
            &fingerprint,
            &second_key,
        )
        .await
        .unwrap();
    assert_eq!(repeated_registration.player_id, first.player_id);
    assert_eq!(repeated_registration.starter_item_count, 7);

    // Impatient players press twice. Here the first request has not finished yet when the second
    // one looks for the account.
    let (twice, player) = (discord_user_id - 1, Uuid::now_v7());
    let mut first_request = store.pool().begin().await.unwrap();
    sqlx::query("INSERT INTO players (id, discord_user_id) VALUES ($1, $2)")
        .bind(player)
        .bind(i64::try_from(twice).unwrap())
        .execute(&mut *first_request)
        .await
        .unwrap();
    sqlx::query("INSERT INTO player_balances (player_id) VALUES ($1)")
        .bind(player)
        .execute(&mut *first_request)
        .await
        .unwrap();
    let second_key = format!("test:register-twice:{uuid}");
    let (second_request, ()) = tokio::join!(
        store.register_player(twice, accepted_version + 1, &[8; 32], &second_key),
        async {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            first_request.commit().await.unwrap();
        }
    );
    assert_eq!(second_request.unwrap().player_id, player);
}

/// The account of somebody who was away: everyone else's newer entries must not be read first.
#[tokio::test]
async fn the_newest_ledger_lines_come_first() {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        eprintln!("DATABASE_URL is not set; skipping PostgreSQL integration test");
        return;
    };
    let store = PgStore::connect(&database_url).await.unwrap();
    store.migrate().await.unwrap();
    let uuid = Uuid::now_v7();
    let raw = u64::from_be_bytes(uuid.as_bytes()[..8].try_into().unwrap());
    let discord_user_id = (raw % 8_000_000_000_000_000_000_u64).max(1);
    let player = Uuid::now_v7();
    sqlx::query("INSERT INTO players (id, discord_user_id) VALUES ($1, $2)")
        .bind(player)
        .bind(i64::try_from(discord_user_id).unwrap())
        .execute(store.pool())
        .await
        .unwrap();
    for n in 1..=3_i64 {
        let (operation, transaction) = (Uuid::now_v7(), Uuid::now_v7());
        let mut tx = store.pool().begin().await.unwrap();
        sqlx::query(
            "INSERT INTO operations (id, external_request_key, kind, state, policy_version, \
             request_hash, rng_root, player_id, result, committed_at) VALUES ($1, $2, 'TEST', \
             'COMMITTED', 1, sha256('x'), sha256('y'), $3, '{}', now())",
        )
        .bind(operation)
        .bind(format!("test:ledger:{operation}"))
        .bind(player)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query("INSERT INTO ledger_transactions (id, operation_id, kind, provenance) VALUES ($1, $2, 'TEST', '{}')")
            .bind(transaction)
            .bind(operation)
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO ledger_postings (transaction_id, sequence, player_id, account_kind, \
             amount) VALUES ($1, 0, $2, 'WALLET', -$3), ($1, 1, $2, 'BANK', $3)",
        )
        .bind(transaction)
        .bind(player)
        .bind(n)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }
    let amounts: Vec<i64> = store
        .recent_transactions(discord_user_id, 5)
        .await
        .unwrap()
        .iter()
        .map(|line| line.amount)
        .collect();
    assert_eq!(amounts, [-3, 3, -2, 2, -1]);
}
