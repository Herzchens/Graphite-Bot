use graphite_services::{
    AccountDeletionError, AccountDeletionReceiptV1, ClanAction, RiskDimension,
    commit_account_deletion_v1, commit_clan_request_v1, commit_manual_mining_request_v1,
    enforcement_open_v1, expire_deletion_cooldowns_v1, load_quest_boards_v1,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

#[tokio::test]
async fn deletion_burns_everything_forgets_the_person_and_blocks_a_quick_return() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    // A lived-in account: gear, loot, quests, a one-person Clan, Money in both places and history.
    commit_manual_mining_request_v1(
        store.pool().begin().await.unwrap(),
        discord,
        &key(),
        graphite_services::MiningDepth::Surface,
    )
    .await
    .unwrap();
    load_quest_boards_v1(store.pool().begin().await.unwrap(), discord)
        .await
        .unwrap();
    sqlx::query("UPDATE player_balances SET wallet = 10000000, bank = 500 WHERE player_id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE player_progression SET account_xp = 172370, activity_xp_points = 30000 WHERE player_id = $1")
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    let tag: String = Uuid::now_v7().simple().to_string().to_uppercase()[27..].to_owned();
    commit_clan_request_v1(
        store.pool().begin().await.unwrap(),
        discord,
        &key(),
        &ClanAction::Create {
            tag: tag.clone(),
            name: format!("Clan {tag}"),
        },
    )
    .await
    .unwrap();

    // Traces in another host's finished minigame room.
    let room = Uuid::now_v7();
    let other = i64::from_be_bytes(room.as_bytes()[8..].try_into().unwrap()).unsigned_abs() >> 2;
    sqlx::query(
        "INSERT INTO minigame_matches (id, game, guild_id, channel_id, language, owner_discord, \
                state, lobby_expires_at, ended_at) \
         VALUES ($1, 'BOMB_PARTY', $2, $2, 'EN', $2, 'SETTLED', now(), now())",
    )
    .bind(room)
    .bind(i64::try_from(other).unwrap())
    .execute(store.pool())
    .await
    .unwrap();
    for insert in [
        "INSERT INTO minigame_match_guests (match_id, discord_user_id, access) VALUES ($1, $2, 'INVITED')",
        "INSERT INTO minigame_match_spectators (match_id, discord_user_id) VALUES ($1, $2)",
        "INSERT INTO minigame_match_queue (match_id, discord_user_id) VALUES ($1, $2)",
    ] {
        sqlx::query(insert)
            .bind(room)
            .bind(i64::try_from(discord).unwrap())
            .execute(store.pool())
            .await
            .unwrap();
    }

    let identity = blake3::hash(player.as_bytes());
    let request = key();
    let receipt = delete(&store, discord, &request, identity.as_bytes())
        .await
        .unwrap();
    assert!(receipt.register_again_at_unix > 0);

    // The Discord ID is stored nowhere: every column of every table, as text.
    let columns: Vec<(String, String)> = sqlx::query_as(
        "SELECT c.table_name::TEXT, c.column_name::TEXT FROM information_schema.columns c \
           JOIN information_schema.tables t USING (table_schema, table_name) \
          WHERE c.table_schema = 'public' AND t.table_type = 'BASE TABLE' \
            AND c.data_type IN ('bigint', 'text', 'jsonb', 'json', 'ARRAY')",
    )
    .fetch_all(store.pool())
    .await
    .unwrap();
    assert!(columns.len() > 100);
    for (table, column) in columns {
        let found: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM \"{table}\" WHERE \"{column}\"::TEXT LIKE $1"
        )))
        .bind(format!("%{discord}%"))
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(found, 0, "{table}.{column} still names the person");
    }

    let (status, wallet, bank, xp): (String, i64, i64, i64) = sqlx::query_as(
        "SELECT p.status, b.wallet, b.bank, g.account_xp FROM players p \
           JOIN player_balances b ON b.player_id = p.id \
           JOIN player_progression g ON g.player_id = p.id WHERE p.id = $1",
    )
    .bind(player)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!((status.as_str(), wallet, bank, xp), ("DELETED", 0, 0, 0));
    let (stacks, items, quests, members, burned): (i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM item_stacks WHERE player_id = $1), \
                (SELECT COUNT(*) FROM item_instances WHERE owner_player_id = $1 AND location <> 'DESTROYED'), \
                (SELECT COUNT(*) FROM player_quests WHERE player_id = $1), \
                (SELECT COUNT(*) FROM clan_members WHERE player_id = $1), \
                (SELECT SUM(p.amount)::BIGINT FROM ledger_postings p JOIN ledger_transactions t \
                    ON t.id = p.transaction_id WHERE t.operation_id = $2 AND p.account_kind = 'SYSTEM')",
    )
    .bind(player)
    .bind(receipt.operation_id)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!((stacks, items, quests, members), (0, 0, 0, 0));
    assert!(burned > 500, "{burned}");

    // Registration is refused until the marker expires, then starts from nothing.
    let version = store.current_tos().await.unwrap().unwrap().version;
    assert!(
        store
            .register_player(discord, version, identity.as_bytes(), &key())
            .await
            .is_err()
    );
    sqlx::query("UPDATE deletion_cooldowns SET expires_at = now() WHERE identity_hmac = $1")
        .bind(identity.as_bytes().as_slice())
        .execute(store.pool())
        .await
        .unwrap();
    expire_deletion_cooldowns_v1(store.pool()).await.unwrap();
    store
        .register_player(discord, version, identity.as_bytes(), &key())
        .await
        .unwrap();
}

#[tokio::test]
async fn deletion_waits_for_clan_members_and_open_cases() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, _) = register(&store).await;
    let case = enforcement_open_v1(store.pool(), 1, discord, RiskDimension::Economy, "test")
        .await
        .unwrap();
    assert!(matches!(
        delete(&store, discord, &key(), &[1; 32]).await,
        Err(AccountDeletionError::OpenCase)
    ));
    sqlx::query("DELETE FROM enforcement_cases WHERE case_no = $1")
        .bind(case.case_no)
        .execute(store.pool())
        .await
        .unwrap();

    let (_, member) = register(&store).await;
    let owner: Uuid = sqlx::query_scalar("SELECT id FROM players WHERE discord_user_id = $1")
        .bind(i64::try_from(discord).unwrap())
        .fetch_one(store.pool())
        .await
        .unwrap();
    let clan = Uuid::now_v7();
    let tag = clan.simple().to_string().to_uppercase()[27..].to_owned();
    sqlx::query("INSERT INTO clans (id, tag, name) VALUES ($1, $2, $3)")
        .bind(clan)
        .bind(&tag)
        .bind(format!("Clan {tag}"))
        .execute(store.pool())
        .await
        .unwrap();
    for (player, role) in [(owner, "OWNER"), (member, "MEMBER")] {
        sqlx::query("INSERT INTO clan_members (clan_id, player_id, role) VALUES ($1, $2, $3)")
            .bind(clan)
            .bind(player)
            .bind(role)
            .execute(store.pool())
            .await
            .unwrap();
    }
    assert!(matches!(
        delete(&store, discord, &key(), &[1; 32]).await,
        Err(AccountDeletionError::ClanOwner)
    ));
}

/// Two confirmations sent at once must not wait for each other: one deletes, one finds nobody.
#[tokio::test]
async fn two_deletions_at_once_do_not_deadlock() {
    let Some(store) = test_store().await else {
        return;
    };
    let (discord, player) = register(&store).await;
    let identity = blake3::hash(player.as_bytes());
    // Something else the player started holds the row until both deletions are waiting.
    let mut busy = store.pool().begin().await.unwrap();
    sqlx::query("SELECT 1 FROM players WHERE id = $1 FOR NO KEY UPDATE")
        .bind(player)
        .execute(&mut *busy)
        .await
        .unwrap();
    let (first, second) = (key(), key());
    let (one, two, ()) = tokio::join!(
        delete(&store, discord, &first, identity.as_bytes()),
        delete(&store, discord, &second, identity.as_bytes()),
        async {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            busy.commit().await.unwrap();
        }
    );
    for result in [&one, &two] {
        assert!(
            !matches!(result, Err(AccountDeletionError::Database(_))),
            "{result:?}"
        );
    }
    assert!(one.is_ok() != two.is_ok(), "{one:?} {two:?}");
}

async fn delete(
    store: &PgStore,
    discord: u64,
    key: &str,
    identity: &[u8; 32],
) -> Result<AccountDeletionReceiptV1, AccountDeletionError> {
    commit_account_deletion_v1(store.pool().begin().await.unwrap(), discord, key, identity).await
}

fn key() -> String {
    format!("test:delete:{}", Uuid::now_v7())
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
