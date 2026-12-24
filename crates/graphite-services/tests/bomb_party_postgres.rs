use graphite_content::words::english_words;
use graphite_services::{
    BombError, BombEvent, ChainLanguage, bomb_party_create_v1, bomb_party_join_v1,
    bomb_party_leave_v1, bomb_party_start_v1, bomb_party_submit_v1, bomb_party_sweep_v1,
};
use graphite_store::PgStore;
use uuid::Uuid;

fn unique() -> u64 {
    u64::try_from(Uuid::now_v7().as_u128() >> 70).unwrap() * 1_000
}

async fn explode_now(store: &PgStore, channel: u64) -> Vec<BombEvent> {
    sqlx::query(
        "UPDATE minigame_bomb_state SET bomb_deadline = clock_timestamp() - interval '1 second' \
          WHERE match_id = (SELECT id FROM minigame_matches \
                             WHERE channel_id = $1 AND state = 'ACTIVE')",
    )
    .bind(i64::try_from(channel).unwrap())
    .execute(store.pool())
    .await
    .unwrap();
    bomb_party_sweep_v1(store.pool())
        .await
        .unwrap()
        .into_iter()
        .filter(|(posted, _)| *posted == channel)
        .map(|(_, event)| event)
        .collect()
}

#[tokio::test]
async fn bomb_party_runs_a_match_from_lobby_to_winner() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let base = unique();
    let (guild, channel) = (base + 1, base + 2);
    let (a, b, c) = (base + 11, base + 12, base + 13);

    bomb_party_create_v1(pool, guild, channel, a, ChainLanguage::English)
        .await
        .unwrap();
    assert!(matches!(
        bomb_party_create_v1(pool, guild, channel, b, ChainLanguage::English).await,
        Err(BombError::ChannelBusy)
    ));
    assert!(matches!(
        bomb_party_join_v1(pool, channel, a).await,
        Err(BombError::AlreadyPlaying)
    ));
    bomb_party_join_v1(pool, channel, b).await.unwrap();
    ready(pool, channel, b).await;
    bomb_party_join_v1(pool, channel, c).await.unwrap();
    ready(pool, channel, c).await;
    assert!(matches!(
        bomb_party_start_v1(pool, channel, b).await,
        Err(BombError::NotOwner)
    ));
    let started = bomb_party_start_v1(pool, channel, a).await.unwrap();
    let [
        BombEvent::Started {
            order,
            first,
            prompt,
        },
    ] = started.as_slice()
    else {
        panic!("expected a start event");
    };
    assert_eq!(order.len(), 3);
    assert_eq!(order[0], *first);
    let others: Vec<u64> = order.iter().copied().filter(|id| id != first).collect();

    // Only the holder's well-formed words are moves; a non-word keeps the bomb.
    assert!(
        bomb_party_submit_v1(pool, channel, others[0], 1, "crane")
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        bomb_party_submit_v1(pool, channel, *first, 2, "zzzzz")
            .await
            .unwrap(),
        vec![BombEvent::Invalid]
    );
    let word = english_words()
        .iter()
        .find(|word| word.contains(prompt.as_str()))
        .unwrap();
    let accepted = bomb_party_submit_v1(pool, channel, *first, 3, word)
        .await
        .unwrap();
    assert!(matches!(
        accepted.as_slice(),
        [BombEvent::Accepted { player, next, .. }] if player == first && *next == others[0]
    ));
    // A duplicate delivery of the accepted message is inert.
    assert!(
        bomb_party_submit_v1(pool, channel, *first, 3, word)
            .await
            .unwrap()
            .is_empty()
    );

    // Bombs go off until one player is left; each explosion costs exactly one life.
    let mut winner = None;
    for _ in 0..12 {
        for event in explode_now(&store, channel).await {
            if let BombEvent::Finished { winner: won } = event {
                winner = won;
            }
        }
        if winner.is_some() {
            break;
        }
    }
    let winner = winner.expect("the match must end with a winner");
    assert!(order.contains(&winner));
    // Leases are released, so the channel and the players are free again.
    bomb_party_create_v1(pool, guild, channel, winner, ChainLanguage::Vietnamese)
        .await
        .unwrap();
    let joiner = [a, b, c].into_iter().find(|id| *id != winner).unwrap();
    bomb_party_join_v1(pool, channel, joiner).await.unwrap();
    ready(pool, channel, joiner).await;
    bomb_party_start_v1(pool, channel, winner).await.unwrap();
    // Leaving an active two-player match forfeits it and the other player wins.
    let events = bomb_party_leave_v1(pool, channel, joiner).await.unwrap();
    assert!(matches!(
        events.last(),
        Some(BombEvent::Finished { winner: Some(won) }) if *won == winner
    ));
}

async fn test_store() -> Option<PgStore> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        eprintln!("DATABASE_URL is not set; skipping PostgreSQL integration test");
        return None;
    };
    let store = graphite_store::PgStore::connect(&database_url)
        .await
        .unwrap();
    store.migrate().await.unwrap();
    Some(store)
}

async fn ready(pool: &sqlx::PgPool, channel: u64, user: u64) {
    let action = graphite_services::RoomAction::Ready(true);
    graphite_services::room_action_v1(pool, channel, user, action)
        .await
        .unwrap();
}
