use graphite_services::{
    ClanAction, ClanError, ClanJoinMode, ClanReceiptV1, MiningDepth, commit_clan_request_v1,
    commit_manual_mining_request_v1, load_clan,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

#[tokio::test]
async fn creation_costs_are_atomic_and_membership_follows_roles_and_cooldowns() {
    let Some(store) = test_store().await else {
        return;
    };
    let (owner, owner_id) = register(&store).await;
    let (member, _) = register(&store).await;
    let (other, _) = register(&store).await;
    let tag = format!("T{}", &Uuid::now_v7().simple().to_string()[28..]);
    let create = ClanAction::Create {
        tag: tag.clone(),
        name: format!("Clan {tag}"),
    };
    let join = ClanAction::Join { tag: tag.clone() };

    assert!(matches!(
        act(&store, owner, create.clone()).await,
        Err(ClanError::LevelTooLow)
    ));
    sqlx::query(
        "UPDATE player_progression SET account_xp = $1, activity_xp_points = 30000 WHERE player_id = $2",
    )
    .bind(graphite_progression::account_total_xp_for_level(50).unwrap())
    .bind(owner_id)
    .execute(store.pool())
    .await
    .unwrap();
    assert!(matches!(
        act(&store, owner, create.clone()).await,
        Err(ClanError::Insufficient {
            resource: "Money",
            ..
        })
    ));
    sqlx::query("UPDATE player_balances SET wallet = 600000 WHERE player_id = $1")
        .bind(owner_id)
        .execute(store.pool())
        .await
        .unwrap();
    act(&store, owner, create).await.unwrap();
    let (wallet, activity): (i64, i64) = sqlx::query_as(
        "SELECT b.wallet, g.activity_xp_points FROM player_balances b \
           JOIN player_progression g ON g.player_id = b.player_id WHERE b.player_id = $1",
    )
    .bind(owner_id)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!((wallet, activity), (100_000, 5_000));

    // Default mode is APPLICATION.
    assert!(act(&store, member, join.clone()).await.unwrap().pending);
    assert!(matches!(
        act(&store, member, ClanAction::Approve(member)).await,
        Err(ClanError::NotInClan)
    ));
    act(&store, owner, ClanAction::Approve(member))
        .await
        .unwrap();
    act(&store, owner, ClanAction::SetMode(ClanJoinMode::InviteOnly))
        .await
        .unwrap();
    assert!(matches!(
        act(&store, other, join.clone()).await,
        Err(ClanError::InviteRequired)
    ));
    // Officers invite but never kick.
    act(&store, owner, ClanAction::SetOfficer(member, true))
        .await
        .unwrap();
    act(&store, member, ClanAction::Invite(other))
        .await
        .unwrap();
    act(&store, other, join.clone()).await.unwrap();
    assert!(matches!(
        act(&store, member, ClanAction::Kick(other)).await,
        Err(ClanError::NotAllowed)
    ));
    commit_manual_mining_request_v1(
        store.pool().begin().await.unwrap(),
        other,
        &key(),
        MiningDepth::Surface,
    )
    .await
    .unwrap();
    let view = load_clan(store.pool(), owner).await.unwrap().unwrap();
    assert_eq!(view.members.len(), 3);
    assert!(view.weekly_xp > 0, "{view:?}");

    // Kicking removes contribution without a cooldown; leaving starts one.
    act(&store, owner, ClanAction::Kick(other)).await.unwrap();
    assert_eq!(
        load_clan(store.pool(), owner)
            .await
            .unwrap()
            .unwrap()
            .weekly_xp,
        0
    );
    act(&store, owner, ClanAction::Invite(other)).await.unwrap();
    act(&store, other, join.clone()).await.unwrap();
    act(&store, other, ClanAction::Leave).await.unwrap();
    assert!(matches!(
        act(&store, other, join.clone()).await,
        Err(ClanError::Cooldown)
    ));

    assert!(matches!(
        act(&store, owner, ClanAction::Leave).await,
        Err(ClanError::OwnerCannotLeave)
    ));
    act(&store, owner, ClanAction::Transfer(member))
        .await
        .unwrap();
    act(&store, owner, ClanAction::Leave).await.unwrap();
    act(&store, member, ClanAction::Disband).await.unwrap();
    assert!(load_clan(store.pool(), member).await.unwrap().is_none());
    assert!(matches!(
        act(&store, other, join).await,
        Err(ClanError::ClanNotFound)
    ));
}

async fn act(store: &PgStore, who: u64, action: ClanAction) -> Result<ClanReceiptV1, ClanError> {
    commit_clan_request_v1(store.pool().begin().await.unwrap(), who, &key(), &action).await
}

fn key() -> String {
    format!("test:clan:{}", Uuid::now_v7())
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
