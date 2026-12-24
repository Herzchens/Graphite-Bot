use std::collections::HashSet;

use graphite_services::{
    LOTTERY_PRIZE, LotteryError, LotteryResult, commit_account_deletion_v1,
    commit_lottery_ticket_request_v1, lottery_sweep_v1, lottery_view_v1,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

fn key() -> String {
    Uuid::now_v7().to_string()
}

/// One round is shared by everyone, so a single test walks through several rounds in order.
#[tokio::test]
async fn a_round_sells_ten_tickets_and_pays_one_winner_once() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    draw(&store).await;
    let mut players = Vec::new();
    for _ in 0..5 {
        let player = register(&store).await;
        set_wallet(&store, player.1, 100_000).await;
        players.push(player);
    }
    let buy = async |user: u64, key: &str, quantity: i64| {
        let tx = pool.begin().await.unwrap();
        commit_lottery_ticket_request_v1(tx, user, key, Some(77), quantity).await
    };
    let (first, first_id) = players[0];
    let request = key();
    let ticket = buy(first, &request, 1).await.unwrap();
    assert_eq!(ticket.wallet_after, 90_000);
    assert_eq!(buy(first, &request, 1).await.unwrap(), ticket);
    assert!(matches!(
        buy(first, &key(), 2).await,
        Err(LotteryError::PlayerLimit(1))
    ));
    assert!(matches!(
        buy(first, &key(), 3).await,
        Err(LotteryError::InvalidQuantity)
    ));
    let view = lottery_view_v1(pool, first).await.unwrap().unwrap();
    assert_eq!((view.sold, view.yours), (1, 1));
    let opened: f64 = sqlx::query_scalar(
        "SELECT EXTRACT(EPOCH FROM closes_at - opened_at)::FLOAT8 FROM lottery_rounds WHERE round_no = $1",
    )
    .bind(view.round_no)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!((opened - 300.0).abs() < 1.0, "{opened}");
    assert_eq!(lottery_sweep_v1(pool).await.unwrap(), None);

    // Selling the last ticket ends the round at once; nobody can buy an eleventh.
    buy(first, &key(), 1).await.unwrap();
    for (user, _) in &players[1..4] {
        buy(*user, &key(), 2).await.unwrap();
    }
    let (last, late) = (players[4].0, register(&store).await);
    set_wallet(&store, late.1, 100_000).await;
    let (one, two) = (key(), key());
    let (one, two) = tokio::join!(buy(last, &one, 2), buy(late.0, &two, 2));
    assert_eq!(u8::from(one.is_ok()) + u8::from(two.is_ok()), 1);
    let (one, two) = tokio::join!(lottery_sweep_v1(pool), lottery_sweep_v1(pool));
    let results: Vec<LotteryResult> = [one.unwrap(), two.unwrap()].into_iter().flatten().collect();
    let [result] = results.as_slice() else {
        panic!("one draw, got {results:?}");
    };
    assert_eq!(result.channels, [77]);
    let winner = result
        .winner_discord_user_id
        .expect("every ticket was real");
    let (paid, stakes, subsidy) = payout(&store, result.round_no).await;
    assert_eq!((paid, stakes, subsidy), (LOTTERY_PRIZE, -LOTTERY_PRIZE, 0));
    let wallet: i64 = sqlx::query_scalar(
        "SELECT b.wallet FROM player_balances b JOIN players p ON p.id = b.player_id \
          WHERE p.discord_user_id = $1",
    )
    .bind(i64::try_from(winner).unwrap())
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(wallet, 80_000 + LOTTERY_PRIZE);

    // With one real ticket the house usually wins and pays nobody; when the player wins, the house
    // adds exactly 88,000. Rounds repeat until both happened.
    let mut seen = HashSet::new();
    while seen.len() < 2 {
        set_wallet(&store, first_id, 10_000).await;
        let ticket = buy(first, &key(), 1).await.unwrap();
        let result = draw(&store).await.unwrap();
        assert_eq!(result.round_no, ticket.round_no);
        let won = result.winning_slot == 0;
        assert_eq!(result.winner_discord_user_id, won.then_some(first));
        assert_eq!(
            payout(&store, result.round_no).await,
            if won {
                (LOTTERY_PRIZE, -10_000, -88_000)
            } else {
                (0, 0, 0)
            }
        );
        let house: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM lottery_tickets WHERE round_no = $1 AND player_id IS NULL",
        )
        .bind(result.round_no)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(house, 9);
        seen.insert(won);
    }

    // The tickets of a deleted account count as house tickets: nobody is paid.
    for _ in 0..5 {
        let (gone, gone_id) = register(&store).await;
        set_wallet(&store, gone_id, 20_000).await;
        buy(gone, &key(), 2).await.unwrap();
        let identity = blake3::hash(gone_id.as_bytes());
        commit_account_deletion_v1(
            pool.begin().await.unwrap(),
            gone,
            &key(),
            identity.as_bytes(),
        )
        .await
        .unwrap();
    }
    let result = draw(&store).await.unwrap();
    assert_eq!(result.winner_discord_user_id, None);
    assert_eq!(payout(&store, result.round_no).await, (0, 0, 0));
}

/// Ends the open round now, if there is one.
async fn draw(store: &PgStore) -> Option<LotteryResult> {
    sqlx::query("UPDATE lottery_rounds SET closes_at = now() WHERE state = 'OPEN'")
        .execute(store.pool())
        .await
        .unwrap();
    lottery_sweep_v1(store.pool()).await.unwrap()
}

/// Money paid to the winner, taken from the stakes and added by the house.
async fn payout(store: &PgStore, round_no: i64) -> (i64, i64, i64) {
    sqlx::query_as(
        "SELECT COALESCE(SUM(l.amount) FILTER (WHERE l.account_kind = 'WALLET'), 0)::BIGINT, \
                COALESCE(SUM(l.amount) FILTER (WHERE l.metadata->>'source' = 'LOTTERY_STAKES'), 0)::BIGINT, \
                COALESCE(SUM(l.amount) FILTER (WHERE l.metadata->>'source' = 'LOTTERY_HOUSE_SUBSIDY'), 0)::BIGINT \
           FROM ledger_transactions t JOIN ledger_postings l ON l.transaction_id = t.id \
          WHERE t.kind = 'LOTTERY_PRIZE' AND (t.provenance->>'round_no')::BIGINT = $1",
    )
    .bind(round_no)
    .fetch_one(store.pool())
    .await
    .unwrap()
}

async fn set_wallet(store: &PgStore, player: Uuid, wallet: i64) {
    sqlx::query("UPDATE player_balances SET wallet = $1 WHERE player_id = $2")
        .bind(wallet)
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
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
