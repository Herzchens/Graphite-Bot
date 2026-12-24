use graphite_services::{
    CoopAction, CoopError, CoopReceiptV1, commit_coop_request_v1, commit_guild_quest_claim_v1,
    global_objective_tick_v1, load_coop_v1, load_global_objective_v1, load_guild_quest_v1,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

#[tokio::test]
async fn a_party_forms_locks_shares_the_reward_and_pays_each_member_once() {
    let Some(store) = test_store().await else {
        return;
    };
    let mut people = Vec::new();
    for _ in 0..5 {
        people.push(register(&store).await);
    }
    let [owner, friend, idle, late, _] = people[..] else {
        unreachable!()
    };
    let create = CoopAction::Create {
        slot: 0,
        public: false,
    };
    let party = act(&store, owner.0, &create).await.unwrap();
    assert!(matches!(
        act(&store, owner.0, &create).await,
        Err(CoopError::AlreadyInParty)
    ));
    assert!(matches!(
        act(&store, owner.0, &CoopAction::Start).await,
        Err(CoopError::TooFewMembers)
    ));
    let join = CoopAction::Join {
        code: party.code.to_ascii_lowercase(),
    };
    for member in &people[1..4] {
        act(&store, member.0, &join).await.unwrap();
    }
    assert!(matches!(
        act(&store, people[4].0, &join).await,
        Err(CoopError::PartyFull)
    ));
    act(&store, late.0, &CoopAction::Leave).await.unwrap();
    assert!(matches!(
        act(&store, friend.0, &CoopAction::Start).await,
        Err(CoopError::NotOwner)
    ));
    assert!(
        act(&store, owner.0, &CoopAction::Start)
            .await
            .unwrap()
            .started
    );
    assert!(matches!(
        act(&store, late.0, &join).await,
        Err(CoopError::NoParty)
    ));
    assert!(matches!(
        act(&store, friend.0, &CoopAction::Leave).await,
        Err(CoopError::Started)
    ));
    assert!(matches!(
        act(&store, owner.0, &CoopAction::Claim).await,
        Err(CoopError::NothingToClaim)
    ));

    // Two people do all the work; the third never helps.
    work(&store, owner, 300).await;
    work(&store, friend, 300).await;
    let view = load_coop_v1(store.pool().begin().await.unwrap(), owner.0)
        .await
        .unwrap();
    assert_eq!((view.claimable, view.party), (1, None));
    let before = wallet(&store, owner.1).await;
    let key = key();
    let paid = commit(&store, owner.0, &key, &CoopAction::Claim)
        .await
        .unwrap();
    assert!(paid.money > 0 && paid.activity_xp > 0 && paid.account_xp > 0);
    assert!(wallet(&store, owner.1).await >= before + paid.money);
    assert_eq!(
        commit(&store, owner.0, &key, &CoopAction::Claim)
            .await
            .unwrap(),
        paid
    );
    let same = act(&store, friend.0, &CoopAction::Claim).await.unwrap();
    assert_eq!(same.money, paid.money);
    for (person, name) in [(owner, "claimed"), (idle, "idle")] {
        assert!(
            matches!(
                act(&store, person.0, &CoopAction::Claim).await,
                Err(CoopError::NothingToClaim)
            ),
            "{name}"
        );
    }

    // Two contracts a day: the second pays, the third does not.
    for expected in [true, false] {
        let party = act(&store, owner.0, &create).await.unwrap();
        act(&store, friend.0, &CoopAction::Join { code: party.code })
            .await
            .unwrap();
        act(&store, owner.0, &CoopAction::Start).await.unwrap();
        work(&store, owner, 300).await;
        work(&store, friend, 300).await;
        let claim = act(&store, owner.0, &CoopAction::Claim).await;
        if expected {
            claim.unwrap();
        } else {
            assert!(matches!(claim, Err(CoopError::ClaimLimit)));
        }
    }
}

#[tokio::test]
async fn a_party_survives_its_creator_and_closes_when_empty_or_late() {
    let Some(store) = test_store().await else {
        return;
    };
    let (first, second) = (register(&store).await, register(&store).await);
    let party = act(
        &store,
        first.0,
        &CoopAction::Create {
            slot: 1,
            public: false,
        },
    )
    .await
    .unwrap();
    let join = CoopAction::Join {
        code: party.code.clone(),
    };
    act(&store, second.0, &join).await.unwrap();
    act(&store, first.0, &CoopAction::Leave).await.unwrap();
    act(&store, first.0, &join).await.unwrap();
    act(&store, second.0, &CoopAction::Start).await.unwrap();
    sqlx::query(
        "UPDATE coop_contracts SET started_at = now() - interval '25 hours', \
                ends_at = now() - interval '1 hour' WHERE code = $1",
    )
    .bind(&party.code)
    .execute(store.pool())
    .await
    .unwrap();
    // Work after the deadline does not count, and both are free again.
    work(&store, first, 300).await;
    let solo = act(
        &store,
        first.0,
        &CoopAction::Create {
            slot: 1,
            public: false,
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        act(&store, second.0, &CoopAction::Claim).await,
        Err(CoopError::NothingToClaim)
    ));
    act(&store, first.0, &CoopAction::Leave).await.unwrap();
    assert!(matches!(
        act(&store, second.0, &CoopAction::Join { code: solo.code }).await,
        Err(CoopError::NoParty)
    ));
}

#[tokio::test]
async fn the_public_queue_brings_people_together() {
    let Some(store) = test_store().await else {
        return;
    };
    let queue = CoopAction::Queue { slot: 2 };
    let (first, second) = (register(&store).await, register(&store).await);
    let one = act(&store, first.0, &queue).await.unwrap();
    let two = act(&store, second.0, &queue).await.unwrap();
    // An older party with one free seat from another run may take the first person alone.
    assert!(one.code == two.code || one.members == 4, "{one:?} {two:?}");
    for person in [first, second] {
        act(&store, person.0, &CoopAction::Leave).await.unwrap();
    }
    assert!(matches!(
        act(&store, first.0, &CoopAction::Queue { slot: 3 }).await,
        Err(CoopError::InvalidSlot)
    ));
}

#[tokio::test]
async fn a_server_finishes_its_weekly_quest_and_pays_real_contributors_once() {
    let Some(store) = test_store().await else {
        return;
    };
    let guild = 1 + Uuid::now_v7().as_u128() as u64 % 4_000_000_000_000_000_000;
    let mut people = Vec::new();
    for _ in 0..3 {
        people.push(register(&store).await);
    }
    // A real expedition inside the server counts through the operations trigger.
    let mut tx = store.pool().begin().await.unwrap();
    graphite_services::set_event_guild_context_v1(&mut tx, guild)
        .await
        .unwrap();
    graphite_services::commit_manual_mining_request_v1(
        tx,
        people[0].0,
        &key(),
        graphite_services::MiningDepth::Surface,
    )
    .await
    .unwrap();
    let quest = load_guild_quest_v1(store.pool(), guild, people[0].0)
        .await
        .unwrap();
    assert_eq!((quest.progress, quest.members, quest.yours), (1, 1, 1));
    assert!(matches!(
        claim_guild(&store, guild, people[0].0).await,
        Err(CoopError::GuildQuestUnfinished)
    ));
    for (person, actions) in [(people[0], 480), (people[1], 25), (people[2], 5)] {
        sqlx::query(
            "INSERT INTO guild_weekly_actions (guild_id, week_start, player_id, actions) \
             VALUES ($1, graphite_week_start(), $2, $3) \
             ON CONFLICT (guild_id, week_start, player_id) DO UPDATE SET actions = EXCLUDED.actions",
        )
        .bind(i64::try_from(guild).unwrap())
        .bind(person.1)
        .bind(i64::from(actions))
        .execute(store.pool())
        .await
        .unwrap();
    }
    assert!(claim_guild(&store, guild, people[0].0).await.unwrap().money > 0);
    assert!(matches!(
        claim_guild(&store, guild, people[0].0).await,
        Err(CoopError::GuildQuestClaimed)
    ));
    claim_guild(&store, guild, people[1].0).await.unwrap();
    assert!(matches!(
        claim_guild(&store, guild, people[2].0).await,
        Err(CoopError::GuildShareTooSmall)
    ));
}

#[tokio::test]
async fn the_world_goal_opens_once_and_completion_starts_one_event() {
    let Some(store) = test_store().await else {
        return;
    };
    global_objective_tick_v1(store.pool()).await.unwrap();
    let goal = load_global_objective_v1(store.pool())
        .await
        .unwrap()
        .unwrap();
    assert!(goal.target >= 10_000);
    // Everything else rolls back, so the shared database never gets a real world event.
    let player = register(&store).await;
    let mut tx = store.pool().begin().await.unwrap();
    sqlx::query(
        "INSERT INTO operations (id, external_request_key, actor_discord_user_id, player_id, kind, \
         state, policy_version, request_hash, rng_root, result, committed_at) \
         SELECT gen_random_uuid(), 'test:world:' || gen_random_uuid(), $1, $2, 'MANUAL_FISHING_CAST', \
         'COMMITTED', 1, decode(repeat('00', 32), 'hex'), decode(repeat('00', 32), 'hex'), '{}', now() \
         FROM generate_series(1, 10000)",
    )
    .bind(i64::try_from(player.0).unwrap())
    .bind(player.1)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE global_objectives SET target = 10000, completed_at = NULL, event_id = NULL \
          WHERE week_start = graphite_week_start()",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    for expected in [1_i64, 0] {
        let done: i64 = sqlx::query_scalar("SELECT graphite_global_objective_tick()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!(done, expected);
    }
    let (family, value): (String, i64) = sqlx::query_as(
        "SELECT e.family, e.value_bp::BIGINT FROM events e JOIN global_objectives g ON g.event_id = e.id \
          WHERE g.week_start = graphite_week_start()",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!((family.as_str(), value), ("ACTIVITY_EXP", 1_000));
    tx.rollback().await.unwrap();
}

async fn claim_guild(
    store: &PgStore,
    guild: u64,
    discord: u64,
) -> Result<CoopReceiptV1, CoopError> {
    commit_guild_quest_claim_v1(store.pool().begin().await.unwrap(), guild, discord, &key()).await
}

/// Committed activity worth the same for every template, enough for any party's goal.
async fn work(store: &PgStore, (discord, player): (u64, Uuid), count: i32) {
    for (kind, result) in [
        (
            "MANUAL_MINING",
            r#"{"outcome":"Settled","roll_count":6,"encounters":[{"kills":1}]}"#,
        ),
        ("MANUAL_FISHING_CAST", "{}"),
    ] {
        sqlx::query(
            "INSERT INTO operations (id, external_request_key, actor_discord_user_id, player_id, \
             kind, state, policy_version, request_hash, rng_root, result, committed_at) \
             SELECT gen_random_uuid(), 'test:coop:' || gen_random_uuid(), $1, $2, $3, \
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

async fn act(
    store: &PgStore,
    discord: u64,
    action: &CoopAction,
) -> Result<CoopReceiptV1, CoopError> {
    commit(store, discord, &key(), action).await
}

async fn commit(
    store: &PgStore,
    discord: u64,
    key: &str,
    action: &CoopAction,
) -> Result<CoopReceiptV1, CoopError> {
    commit_coop_request_v1(store.pool().begin().await.unwrap(), discord, key, action).await
}

fn key() -> String {
    format!("test:coop:{}", Uuid::now_v7())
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
