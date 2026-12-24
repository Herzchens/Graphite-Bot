use graphite_economy::BankService;
use graphite_services::{commit_shop_buy_request_v1, set_auto_pull_v1};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

#[tokio::test]
async fn a_short_wallet_pulls_from_the_bank_only_when_allowed() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    sqlx::query("UPDATE player_balances SET wallet = 10000 WHERE player_id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    BankService::new(store.clone())
        .deposit(discord, 10_000, &format!("test:deposit:{}", Uuid::now_v7()))
        .await
        .unwrap();

    let key = format!("test:auto-pull:{}", Uuid::now_v7());
    let buy = || async {
        commit_shop_buy_request_v1(
            store.pool().begin().await.unwrap(),
            discord,
            &key,
            "Coal",
            1,
        )
        .await
    };
    assert!(buy().await.is_err());

    set_auto_pull_v1(store.pool(), discord, true).await.unwrap();
    let receipt = buy().await.unwrap();
    let after = wallet(&store, player).await;
    let bank: i64 = sqlx::query_scalar("SELECT bank FROM player_balances WHERE player_id = $1")
        .bind(player)
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert!(bank < 10_000);
    assert_eq!(buy().await.unwrap(), receipt);
    assert_eq!(wallet(&store, player).await, after);
    let (withdrawals, notices): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM bank_withdrawals WHERE player_id = $1), \
                (SELECT COUNT(*) FROM notifications \
                  WHERE player_id = $1 AND kind = 'BANK_AUTO_PULL')",
    )
    .bind(player)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!((withdrawals, notices), (1, 1));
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
