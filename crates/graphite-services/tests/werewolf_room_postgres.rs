use graphite_services::{
    BombError, WerewolfAct, WerewolfBallot, WerewolfEvent, WerewolfNote, WerewolfPhase,
    werewolf_act_v1, werewolf_bind_table_v1, werewolf_card_v1, werewolf_close_table_v1,
    werewolf_create_v1, werewolf_interference_v1, werewolf_join_v1, werewolf_leave_v1,
    werewolf_pause_v1, werewolf_ready_v1, werewolf_report_v1, werewolf_restricted_v1,
    werewolf_resume_v1, werewolf_start_v1, werewolf_sweep_v1, werewolf_tables_v1,
};
use graphite_store::PgStore;
use uuid::Uuid;

fn unique() -> u64 {
    u64::try_from(Uuid::now_v7().as_u128() >> 70).unwrap() * 1_000
}

async fn expire(store: &PgStore, channel: u64) {
    sqlx::query(
        "UPDATE minigame_werewolf SET phase_deadline = clock_timestamp() - interval '1 second' \
         WHERE match_id IN (SELECT id FROM minigame_matches \
                             WHERE channel_id = $1 AND state = 'ACTIVE')",
    )
    .bind(i64::try_from(channel).unwrap())
    .execute(store.pool())
    .await
    .unwrap();
}

/// Sweeps this channel's game once and returns what was posted to it.
async fn tick(store: &PgStore, channel: u64) -> Vec<WerewolfEvent> {
    expire(store, channel).await;
    werewolf_sweep_v1(store.pool())
        .await
        .unwrap()
        .into_iter()
        .filter(|(posted, _)| *posted == channel)
        .map(|(_, event)| event)
        .collect()
}

#[tokio::test]
async fn a_werewolf_room_runs_from_lobby_through_the_night_script_and_survives_reload() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let base = unique();
    let (guild, channel) = (base + 1, base + 2);
    let players: Vec<u64> = (0..6).map(|offset| base + 10 + offset).collect();

    assert!(
        matches!(
            werewolf_create_v1(pool, guild, channel, players[0]).await,
            Err(BombError::BadStatement(_))
        ),
        "a player needs a Graphite account"
    );
    for player in &players {
        sqlx::query("INSERT INTO players (id, discord_user_id) VALUES ($1, $2)")
            .bind(Uuid::now_v7())
            .bind(i64::try_from(*player).unwrap())
            .execute(pool)
            .await
            .unwrap();
    }
    werewolf_create_v1(pool, guild, channel, players[0])
        .await
        .unwrap();
    assert!(matches!(
        werewolf_create_v1(pool, guild, channel, players[1]).await,
        Err(BombError::ChannelBusy)
    ));
    for player in &players[1..5] {
        werewolf_join_v1(pool, channel, *player).await.unwrap();
    }
    assert!(matches!(
        werewolf_start_v1(pool, channel, players[0], &players).await,
        Err(BombError::TooFewPlayers)
    ));
    werewolf_join_v1(pool, channel, players[5]).await.unwrap();
    assert!(matches!(
        werewolf_start_v1(pool, channel, players[1], &players).await,
        Err(BombError::NotOwner)
    ));
    // Everyone must be ready and in the bound voice room.
    assert!(
        werewolf_bind_table_v1(pool, channel, base + 3, base + 4, true)
            .await
            .unwrap()
    );
    for player in &players {
        assert!(matches!(
            werewolf_start_v1(pool, channel, players[0], &players).await,
            Err(BombError::BadStatement(_))
        ));
        assert!(werewolf_ready_v1(pool, channel, *player).await.unwrap());
    }
    assert!(matches!(
        werewolf_start_v1(pool, channel, players[0], &players[..5]).await,
        Err(BombError::BadStatement(_))
    ));
    let started = werewolf_start_v1(pool, channel, players[0], &players)
        .await
        .unwrap();
    assert!(matches!(started[0], WerewolfEvent::Started { .. }));
    assert!(started.contains(&WerewolfEvent::NightFalls { night: 1 }));

    // Every player gets a private card; six players mean exactly two Wolves who know each other.
    let mut wolves = Vec::new();
    for (seat, player) in players.iter().enumerate() {
        let card = werewolf_card_v1(pool, *player).await.unwrap();
        assert_eq!(card.seat, seat);
        assert_eq!(card.players, players);
        assert_eq!(card.phase, WerewolfPhase::Night);
        if card.role == graphite_services::WerewolfRole::Werewolf {
            assert_eq!(card.wolves.len(), 2);
            wolves.push(*player);
        } else {
            assert!(card.wolves.is_empty(), "only Wolves see the Wolf seats");
        }
    }
    assert_eq!(wolves.len(), 2);

    // Nobody may speak at night, and a paused game neither advances nor takes actions.
    let night = table(&store, guild).await.unwrap();
    assert_eq!(night.speakers(), Some(Vec::new()));
    assert_eq!(night.wolves.len(), 2);
    assert!(werewolf_pause_v1(pool, night.match_id).await.unwrap());
    assert!(!werewolf_pause_v1(pool, night.match_id).await.unwrap());
    assert!(tick(&store, channel).await.is_empty());
    assert!(matches!(
        werewolf_act_v1(pool, wolves[0], WerewolfAct::Bite(0)).await,
        Err(BombError::BadStatement(text)) if text.contains("tạm dừng")
    ));
    assert!(werewolf_resume_v1(pool, night.match_id).await.unwrap());

    // Night 1 opens with Cupid's window, so a bite is not yet allowed even for a Wolf.
    assert!(
        werewolf_act_v1(pool, wolves[0], WerewolfAct::Bite(0))
            .await
            .is_err()
    );
    // A day action is not valid at night.
    assert!(matches!(
        werewolf_act_v1(pool, players[0], WerewolfAct::Vote(WerewolfBallot::Execute)).await,
        Err(BombError::WrongPhase)
    ));

    // Run the six night windows; the Wolves bite a non-Wolf during their own window.
    let victim = players.iter().position(|id| !wolves.contains(id)).unwrap();
    let mut all = Vec::new();
    let mut bitten = false;
    for _ in 0..12 {
        let card = werewolf_card_v1(pool, wolves[0]).await.unwrap();
        if card.phase != WerewolfPhase::Night {
            break;
        }
        if card.your_turn && !bitten {
            let outcome = werewolf_act_v1(pool, wolves[0], WerewolfAct::Bite(victim))
                .await
                .unwrap();
            assert_eq!(outcome.note, WerewolfNote::Accepted);
            bitten = true;
        }
        all.extend(tick(&store, channel).await);
    }
    assert!(bitten);
    let calls = all
        .iter()
        .filter(|event| matches!(event, WerewolfEvent::Call { .. }))
        .count();
    assert_eq!(calls, 5, "five more windows after the first Cupid call");
    assert!(all.iter().any(|event| matches!(
        event,
        WerewolfEvent::Dawn { dead, alive: 5 } if dead == &[players[victim]]
    )));
    let day = werewolf_card_v1(pool, players[0]).await.unwrap();
    assert_eq!(day.phase, WerewolfPhase::Discussion);
    let day = table(&store, guild).await.unwrap();
    let speakers = day.speakers().unwrap();
    assert_eq!(speakers.len(), 5);
    assert!(!speakers.contains(&players[victim]), "the dead stay muted");

    // Spectators may report; repeated interference by a moderator ends in a one-day ban.
    let stranger = base + 99;
    werewolf_report_v1(pool, guild, stranger, "spoiling")
        .await
        .unwrap();
    assert!(
        werewolf_report_v1(pool, guild, stranger, "nonsense")
            .await
            .is_err()
    );
    for expected in 1..=4 {
        assert!(!werewolf_restricted_v1(pool, stranger).await.unwrap());
        assert_eq!(
            werewolf_interference_v1(pool, guild, stranger)
                .await
                .unwrap(),
            expected
        );
    }
    assert!(werewolf_restricted_v1(pool, stranger).await.unwrap());

    // A player who leaves mid-game dies and is out of the lease, so they can start fresh.
    let leaver = players
        .iter()
        .copied()
        .find(|id| *id != players[victim] && !wolves.contains(id))
        .unwrap();
    let left = werewolf_leave_v1(pool, channel, leaver).await.unwrap();
    assert!(matches!(left[0], WerewolfEvent::Forfeit { .. }));
    assert!(matches!(
        werewolf_card_v1(pool, leaver).await,
        Err(BombError::NoActiveMatch)
    ));
    werewolf_close_table_v1(pool, day.match_id).await.unwrap();
    assert!(table(&store, guild).await.is_none());
}

async fn table(store: &PgStore, guild: u64) -> Option<graphite_services::WerewolfTable> {
    werewolf_tables_v1(store.pool())
        .await
        .unwrap()
        .into_iter()
        .find(|table| table.guild == guild)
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
