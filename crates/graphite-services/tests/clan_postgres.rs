use graphite_services::{
    ClanAction, ClanError, ClanJoinMode, ClanReceiptV1, MiningDepth, commit_chat_xp_v1,
    commit_clan_request_v1, commit_manual_mining_request_v1, load_clan,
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
            resource: "Money in your Wallet",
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
    // Chat counts for a third of its Account XP, rounded down: go on until the sum leaves 2.
    let mut chat_xp = 0;
    while chat_xp % 3 != 2 {
        sqlx::query("UPDATE chat_xp_state SET last_award_at = now() - interval '1 hour' WHERE player_id = (SELECT id FROM players WHERE discord_user_id = $1)")
            .bind(i64::try_from(other).unwrap())
            .execute(store.pool())
            .await
            .unwrap();
        let message = format!("good morning clan {}", key());
        chat_xp += commit_chat_xp_v1(
            store.pool(),
            other,
            1,
            1,
            Uuid::now_v7().as_u64_pair().0 >> 1,
            &message,
        )
        .await
        .unwrap()
        .unwrap()
        .rolled_xp;
        let after = load_clan(store.pool(), owner).await.unwrap().unwrap();
        assert_eq!(after.weekly_xp, view.weekly_xp + chat_xp / 3);
    }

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

#[tokio::test]
async fn finished_weeks_settle_once_with_progress_and_rewards() {
    let Some(store) = test_store().await else {
        return;
    };
    let (owner, owner_id) = register(&store).await;
    sqlx::query(
        "UPDATE player_progression SET account_xp = $1, activity_xp_points = 25000 WHERE player_id = $2",
    )
    .bind(graphite_progression::account_total_xp_for_level(50).unwrap())
    .bind(owner_id)
    .execute(store.pool())
    .await
    .unwrap();
    sqlx::query("UPDATE player_balances SET wallet = 500000 WHERE player_id = $1")
        .bind(owner_id)
        .execute(store.pool())
        .await
        .unwrap();
    let tag = format!("S{}", &Uuid::now_v7().simple().to_string()[28..]);
    let clan_id = act(
        &store,
        owner,
        ClanAction::Create {
            tag: tag.clone(),
            name: format!("Settle {tag}"),
        },
    )
    .await
    .unwrap()
    .clan_id;
    // Backdate the clan one week and record 100,000 manual Activity EXP inside that week.
    for statement in [
        "UPDATE clans SET created_at = now() - interval '7 days' WHERE id = $1",
        "UPDATE clan_members SET joined_at = now() - interval '14 days' WHERE clan_id = $1",
    ] {
        sqlx::query(statement)
            .bind(clan_id)
            .execute(store.pool())
            .await
            .unwrap();
    }
    let operation = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO operations (id, external_request_key, actor_discord_user_id, player_id, kind, \
         state, policy_version, request_hash, rng_root, result, committed_at) \
         VALUES ($1, $2, $3, $4, 'MANUAL_MINING', 'COMMITTED', 1, decode(repeat('00', 32), 'hex'), \
         decode(repeat('00', 32), 'hex'), '{}', now() - interval '7 days')",
    )
    .bind(operation)
    .bind(key())
    .bind(i64::try_from(owner).unwrap())
    .bind(owner_id)
    .execute(store.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO progression_events (id, operation_id, mutation_key, player_id, event_kind, payload) \
         VALUES ($1, $2, 'test', $3, 'ACTIVITY_XP_GRANTED', '{\"receipt\": {\"amount\": 100000}}')",
    )
    .bind(Uuid::now_v7())
    .bind(operation)
    .bind(owner_id)
    .execute(store.pool())
    .await
    .unwrap();

    graphite_services::settle_due_clan_weeks(store.pool())
        .await
        .unwrap();
    graphite_services::settle_due_clan_weeks(store.pool())
        .await
        .unwrap();
    let (weeks, gain): (i64, i64) = sqlx::query_as(
        "SELECT COUNT(*), SUM(progress_gain)::BIGINT FROM clan_weekly_settlements WHERE clan_id = $1",
    )
    .bind(clan_id)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!((weeks, gain), (1, 20_000));
    // M1 + M2 = 15,000 Money and 300 AEXP, plus the 5% owner pool of 5,000.
    let (wallet, activity): (i64, i64) = sqlx::query_as(
        "SELECT b.wallet, g.activity_xp_points FROM player_balances b \
           JOIN player_progression g ON g.player_id = b.player_id WHERE b.player_id = $1",
    )
    .bind(owner_id)
    .fetch_one(store.pool())
    .await
    .unwrap();
    // The only contributor is also in the top 30%: one Common crate, a good or 10,000 Money.
    let goods: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(quantity), 0)::BIGINT FROM item_stacks WHERE player_id = $1 \
            AND definition_key IN ('enchant.book.blank', 'orb.protection.low')",
    )
    .bind(owner_id)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(activity, 300);
    assert_eq!(
        (wallet, goods),
        if goods == 0 { (30_000, 0) } else { (20_000, 1) }
    );
    assert_eq!(
        load_clan(store.pool(), owner).await.unwrap().unwrap().level,
        2
    );
}

#[tokio::test]
async fn rename_charges_the_owner_and_reserves_the_old_names() {
    let Some(store) = test_store().await else {
        return;
    };
    let (owner, owner_id) = register(&store).await;
    let (rival, rival_id) = register(&store).await;
    for player in [owner_id, rival_id] {
        sqlx::query(
            "UPDATE player_progression SET account_xp = $1, activity_xp_points = 30000 WHERE player_id = $2",
        )
        .bind(graphite_progression::account_total_xp_for_level(50).unwrap())
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
        sqlx::query("UPDATE player_balances SET wallet = 600000 WHERE player_id = $1")
            .bind(player)
            .execute(store.pool())
            .await
            .unwrap();
    }
    let suffix = Uuid::now_v7().simple().to_string()[28..].to_owned();
    let old = (
        format!("O{suffix}"),
        format!("Old {}", Uuid::now_v7().simple()),
    );
    let old = (old.0, old.1[..24].to_owned());
    let new = (format!("N{suffix}"), format!("New {}", &old.1[4..]));
    let create = |(tag, name): (String, String)| ClanAction::Create { tag, name };
    let rename = |(tag, name): (String, String)| ClanAction::Rename { tag, name };
    act(&store, owner, create(old.clone())).await.unwrap();
    act(&store, owner, rename(new.clone())).await.unwrap();
    let wallet: i64 = sqlx::query_scalar("SELECT wallet FROM player_balances WHERE player_id = $1")
        .bind(owner_id)
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(wallet, 0);
    assert!(matches!(
        act(&store, owner, rename(old.clone())).await,
        Err(ClanError::RenameCooldown)
    ));
    assert!(matches!(
        act(&store, rival, create(old)).await,
        Err(ClanError::NameTaken)
    ));
}

#[tokio::test]
async fn five_weekly_quests_complete_from_member_activity() {
    let Some(store) = test_store().await else {
        return;
    };
    let (owner, owner_id) = register(&store).await;
    sqlx::query(
        "UPDATE player_progression SET account_xp = $1, activity_xp_points = 30000 WHERE player_id = $2",
    )
    .bind(graphite_progression::account_total_xp_for_level(50).unwrap())
    .bind(owner_id)
    .execute(store.pool())
    .await
    .unwrap();
    sqlx::query("UPDATE player_balances SET wallet = 600000 WHERE player_id = $1")
        .bind(owner_id)
        .execute(store.pool())
        .await
        .unwrap();
    let tag = format!("Q{}", &Uuid::now_v7().simple().to_string()[28..]);
    let clan_id = act(
        &store,
        owner,
        ClanAction::Create {
            tag: tag.clone(),
            name: format!("Quest {tag}"),
        },
    )
    .await
    .unwrap()
    .clan_id;
    let before = load_clan(store.pool(), owner).await.unwrap().unwrap();
    assert_eq!(before.quests.len(), 5);
    assert_eq!(before.weekly_xp, 0);
    // A committed expedition counts toward the block quest for the current week.
    sqlx::query(
        "UPDATE clan_members SET joined_at = now() - interval '1 minute' WHERE clan_id = $1",
    )
    .bind(clan_id)
    .execute(store.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO operations (id, player_id, actor_discord_user_id, external_request_key, kind, \
           state, policy_version, request_hash, rng_root, result, committed_at) \
         SELECT $1, id, discord_user_id, $2, 'MANUAL_MINING', 'COMMITTED', 1, \
                decode(repeat('00', 32), 'hex'), decode(repeat('00', 32), 'hex'), \
                '{\"roll_count\": 4000}'::jsonb, now() FROM players WHERE id = $3",
    )
    .bind(Uuid::now_v7())
    .bind(key())
    .bind(owner_id)
    .execute(store.pool())
    .await
    .unwrap();
    let after = load_clan(store.pool(), owner).await.unwrap().unwrap();
    let done: i64 = after
        .quests
        .iter()
        .filter(|quest| quest.progress >= quest.goal)
        .map(|quest| quest.reward_xp)
        .sum();
    assert!(done >= 10_000);
    assert_eq!(after.weekly_xp, done);
}

#[tokio::test]
async fn rerolls_need_a_vote_and_paid_ones_spend_weekly_xp() {
    let Some(store) = test_store().await else {
        return;
    };
    let (owner, owner_id) = register(&store).await;
    let (member, member_id) = register(&store).await;
    sqlx::query(
        "UPDATE player_progression SET account_xp = $1, activity_xp_points = 30000 WHERE player_id = $2",
    )
    .bind(graphite_progression::account_total_xp_for_level(50).unwrap())
    .bind(owner_id)
    .execute(store.pool())
    .await
    .unwrap();
    sqlx::query("UPDATE player_balances SET wallet = 600000 WHERE player_id = $1")
        .bind(owner_id)
        .execute(store.pool())
        .await
        .unwrap();
    let tag = format!("R{}", &Uuid::now_v7().simple().to_string()[28..]);
    let create = ClanAction::Create {
        tag: tag.clone(),
        name: format!("Reroll {tag}"),
    };
    let clan_id = act(&store, owner, create).await.unwrap().clan_id;
    act(&store, owner, ClanAction::SetMode(ClanJoinMode::Open))
        .await
        .unwrap();
    act(&store, member, ClanAction::Join { tag }).await.unwrap();
    let reroll = |number, escalate| ClanAction::Reroll { number, escalate };
    assert!(matches!(
        act(&store, owner, reroll(1, false)).await,
        Err(ClanError::NoVoters)
    ));
    // 100,000 manual Activity EXP for each of the two members this week.
    sqlx::query(
        "UPDATE clan_members SET joined_at = now() - interval '1 minute' WHERE clan_id = $1",
    )
    .bind(clan_id)
    .execute(store.pool())
    .await
    .unwrap();
    for player in [owner_id, member_id] {
        let operation = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO operations (id, player_id, actor_discord_user_id, external_request_key, kind, \
               state, policy_version, request_hash, rng_root, result, committed_at) \
             SELECT $1, id, discord_user_id, $2, 'MANUAL_MINING', 'COMMITTED', 1, \
                    decode(repeat('00', 32), 'hex'), decode(repeat('00', 32), 'hex'), '{}', now() \
               FROM players WHERE id = $3",
        )
        .bind(operation)
        .bind(key())
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO progression_events (id, operation_id, mutation_key, player_id, event_kind, payload) \
             VALUES ($1, $2, 'test', $3, 'ACTIVITY_XP_GRANTED', '{\"receipt\": {\"amount\": 100000}}')",
        )
        .bind(Uuid::now_v7())
        .bind(operation)
        .bind(player)
        .execute(store.pool())
        .await
        .unwrap();
    }
    assert!(matches!(
        act(&store, owner, reroll(1, true)).await,
        Err(ClanError::EscalationNotNeeded)
    ));
    assert!(matches!(
        act(&store, member, reroll(1, false)).await,
        Err(ClanError::NotAllowed)
    ));
    let before = load_clan(store.pool(), owner).await.unwrap().unwrap();
    assert!(act(&store, owner, reroll(1, false)).await.unwrap().pending);
    assert!(matches!(
        act(&store, owner, ClanAction::Vote(true)).await,
        Err(ClanError::NotAVoter)
    ));
    assert!(
        !act(&store, member, ClanAction::Vote(true))
            .await
            .unwrap()
            .pending
    );
    let free = load_clan(store.pool(), owner).await.unwrap().unwrap();
    assert_ne!(free.quests[0].template, before.quests[0].template);
    assert_eq!(
        free.members.iter().map(|m| m.weekly_xp).sum::<i64>(),
        200_000
    );

    assert!(act(&store, owner, reroll(2, false)).await.unwrap().pending);
    assert!(
        !act(&store, member, ClanAction::Vote(false))
            .await
            .unwrap()
            .pending
    );
    // 20,000 split in two plus the 10,000 first surcharge on the Owner.
    act(&store, owner, reroll(2, true)).await.unwrap();
    let paid = load_clan(store.pool(), owner).await.unwrap().unwrap();
    let of = |who: u64| {
        paid.members
            .iter()
            .find(|m| m.discord_user_id == who)
            .unwrap()
            .weekly_xp
    };
    assert_eq!((of(owner), of(member)), (80_000, 90_000));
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
