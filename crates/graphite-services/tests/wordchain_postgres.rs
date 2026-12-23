use graphite_services::{
    ChainLanguage, WordChainOutcome, WordChainRejection, commit_wordchain_move_v1,
    configure_wordchain_channel_v1, wordchain_channel_language_v1,
};
use graphite_store::{PgStore, TosDocument};
use uuid::Uuid;

#[tokio::test]
async fn wordchain_validates_moves_and_pays_within_its_limits() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let (alice, alice_player) = register(&store).await;
    let (bob, _) = register(&store).await;
    // Channel and guild ids are unique per run so parallel tests do not collide.
    let channel = u64::try_from(Uuid::now_v7().as_u128() >> 70).unwrap();
    let guild = channel + 1;
    let ids = std::sync::atomic::AtomicU64::new(channel * 1_000);
    let next_id = || ids.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;

    // Unconfigured channels ignore everything.
    assert_eq!(
        commit_wordchain_move_v1(pool, channel, alice, next_id(), "crane")
            .await
            .unwrap(),
        WordChainOutcome::Ignored
    );
    let seed =
        configure_wordchain_channel_v1(pool, guild, channel, alice, Some(ChainLanguage::English))
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        wordchain_channel_language_v1(pool, channel).await.unwrap(),
        Some(ChainLanguage::English)
    );
    let play = async |actor: u64, id: u64, word: &str| {
        commit_wordchain_move_v1(pool, channel, actor, id, word)
            .await
            .unwrap()
    };
    // Pin the chain to a known word so the links below are deterministic.
    sqlx::query("UPDATE wordchain_chains SET last_word = 'crane', used = ARRAY['crane'] WHERE channel_id = $1")
        .bind(i64::try_from(channel).unwrap())
        .execute(pool)
        .await
        .unwrap();
    assert!(!seed.is_empty());

    // Chat is not a move; a word that does not link is invalid.
    assert_eq!(
        play(alice, next_id(), "hello there").await,
        WordChainOutcome::Ignored
    );
    assert_eq!(
        play(alice, next_id(), "apple").await,
        WordChainOutcome::Rejected(WordChainRejection::Invalid)
    );
    let WordChainOutcome::Accepted(first) = play(alice, next_id(), "eagle").await else {
        panic!("eagle follows crane");
    };
    assert_eq!(first.reward.unwrap().money, 150);
    // The same actor may not move twice, and a used word cannot repeat.
    assert_eq!(
        play(alice, next_id(), "eland").await,
        WordChainOutcome::Rejected(WordChainRejection::SameActor)
    );
    assert_eq!(
        play(bob, next_id(), "eagle").await,
        WordChainOutcome::Rejected(WordChainRejection::Repeated)
    );
    // A duplicate delivery of an accepted message does nothing.
    let id = next_id();
    let WordChainOutcome::Accepted(second) = play(bob, id, "ebony").await else {
        panic!("ebony follows eagle");
    };
    assert_eq!(second.reward.unwrap().money, 150);
    assert_eq!(play(bob, id, "ebony").await, WordChainOutcome::Ignored);
    let wallet: i64 = sqlx::query_scalar("SELECT wallet FROM player_balances WHERE player_id = $1")
        .bind(alice_player)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(wallet, 150);

    // Within 15 s the same account still advances the chain but is paid nothing.
    let WordChainOutcome::Accepted(unpaid) = play(alice, next_id(), "yacht").await else {
        panic!("yacht follows ebony");
    };
    assert_eq!(unpaid.reward.unwrap().money, 0);

    // An unregistered player advances the chain without a reward.
    let stranger = 9_000_000_000_000_001 + (channel % 1_000);
    let WordChainOutcome::Accepted(free) = play(stranger, next_id(), "tiger").await else {
        panic!("tiger follows yacht");
    };
    assert_eq!(free.reward, None);

    // Turning it off removes the chain.
    configure_wordchain_channel_v1(pool, guild, channel, alice, None)
        .await
        .unwrap();
    assert_eq!(
        wordchain_channel_language_v1(pool, channel).await.unwrap(),
        None
    );
}

#[tokio::test]
async fn names_move_the_chain_but_pay_nothing() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let (alice, _) = register(&store).await;
    let channel = u64::try_from(Uuid::now_v7().as_u128() >> 70).unwrap() + 7;
    configure_wordchain_channel_v1(
        pool,
        channel + 1,
        channel,
        alice,
        Some(ChainLanguage::English),
    )
    .await
    .unwrap();
    sqlx::query(
        "UPDATE wordchain_chains SET last_word = 'normal', used = ARRAY['normal'] \
          WHERE channel_id = $1",
    )
    .bind(i64::try_from(channel).unwrap())
    .execute(pool)
    .await
    .unwrap();
    let WordChainOutcome::Accepted(move_) =
        commit_wordchain_move_v1(pool, channel, alice, channel * 1_000, "london")
            .await
            .unwrap()
    else {
        panic!("london is in the broad list");
    };
    assert_eq!(move_.reward.unwrap().money, 0);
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
