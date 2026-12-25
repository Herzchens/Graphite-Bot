//! Many people pressing every room button at once: seats, leases and queues must stay consistent and
//! no request may end in a database error.

use graphite_services::*;
use graphite_store::PgStore;
use uuid::Uuid;

const GAMES: u64 = 9;
const PEOPLE: u64 = 24;

type Outcome = Result<(), BombError>;

async fn create(pool: &sqlx::PgPool, guild: u64, game: u64, channel: u64, user: u64) -> Outcome {
    match game {
        0 => bomb_party_create_v1(pool, guild, channel, user, ChainLanguage::English)
            .await
            .map(drop),
        1 => race_create_v1(
            pool,
            guild,
            channel,
            user,
            ChainLanguage::English,
            TypingClass::Sprint,
        )
        .await
        .map(drop),
        2 => relay_create_v1(
            pool,
            guild,
            channel,
            user,
            ChainLanguage::English,
            TypingClass::Sprint,
        )
        .await
        .map(drop),
        3 => wordle_room_create_v1(pool, guild, channel, user, WordleRoomMode::CoOp)
            .await
            .map(drop),
        4 => hangman_room_create_v1(pool, guild, channel, user, HangmanRoomMode::Race)
            .await
            .map(drop),
        5 => math_room_create_v1(
            pool,
            guild,
            channel,
            user,
            MathRoomMode::Room,
            None,
            MathProfile::Arithmetic,
        )
        .await
        .map(drop),
        6 => guessr_room_create_v1(
            pool,
            guild,
            channel,
            user,
            (
                GuessrRoomMode::Room,
                GuessrLanguage::English,
                GuessrDifficulty::Easy,
            ),
        )
        .await
        .map(drop),
        7 => trivia_room_create_v1(
            pool,
            guild,
            channel,
            user,
            (
                TriviaRoomMode::Room,
                TriviaLanguage::English,
                TriviaDifficulty::Easy,
            ),
            None,
        )
        .await
        .map(drop),
        _ => truths_create_v1(pool, guild, channel, user, None, None)
            .await
            .map(drop),
    }
}

async fn join(pool: &sqlx::PgPool, game: u64, channel: u64, user: u64) -> Outcome {
    match game {
        0 => bomb_party_join_v1(pool, channel, user).await.map(drop),
        1 => race_join_v1(pool, channel, user).await.map(drop),
        2 => relay_join_v1(pool, channel, user).await.map(drop),
        3 => wordle_room_join_v1(pool, channel, user).await.map(drop),
        4 => hangman_room_join_v1(pool, channel, user).await.map(drop),
        5 => math_room_join_v1(pool, channel, user).await.map(drop),
        6 => guessr_room_join_v1(pool, channel, user).await.map(drop),
        7 => trivia_room_join_v1(pool, channel, user).await.map(drop),
        _ => truths_join_v1(pool, channel, user).await.map(drop),
    }
}

async fn start(pool: &sqlx::PgPool, game: u64, channel: u64, user: u64) -> Outcome {
    match game {
        0 => bomb_party_start_v1(pool, channel, user).await.map(drop),
        1 => race_start_v1(pool, channel, user).await.map(drop),
        2 => relay_start_v1(pool, channel, user).await.map(drop),
        3 => wordle_room_start_v1(pool, channel, user).await.map(drop),
        4 => hangman_room_start_v1(pool, channel, user).await.map(drop),
        5 => math_room_start_v1(pool, channel, user).await.map(drop),
        6 => guessr_room_start_v1(pool, channel, user).await.map(drop),
        7 => trivia_room_start_v1(pool, channel, user).await.map(drop),
        _ => truths_start_v1(pool, channel, user).await.map(drop),
    }
}

async fn leave(pool: &sqlx::PgPool, game: u64, channel: u64, user: u64) -> Outcome {
    match game {
        0 => bomb_party_leave_v1(pool, channel, user).await.map(drop),
        1 => race_leave_v1(pool, channel, user).await.map(drop),
        2 => relay_leave_v1(pool, channel, user).await.map(drop),
        3 => wordle_room_leave_v1(pool, channel, user).await.map(drop),
        4 => hangman_room_leave_v1(pool, channel, user).await.map(drop),
        5 => math_room_leave_v1(pool, channel, user).await.map(drop),
        6 => guessr_room_leave_v1(pool, channel, user).await.map(drop),
        7 => trivia_room_leave_v1(pool, channel, user).await.map(drop),
        _ => truths_leave_v1(pool, channel, user).await.map(drop),
    }
}

async fn sweep(pool: &sqlx::PgPool, game: u64) -> Outcome {
    match game {
        0 => bomb_party_sweep_v1(pool).await.map(drop),
        1 => race_sweep_v1(pool).await.map(drop),
        2 => relay_sweep_v1(pool).await.map(drop),
        3 => wordle_room_sweep_v1(pool).await.map(drop),
        4 => hangman_room_sweep_v1(pool).await.map(drop),
        5 => math_room_sweep_v1(pool).await.map(drop),
        6 => guessr_room_sweep_v1(pool).await.map(drop),
        7 => trivia_room_sweep_v1(pool).await.map(drop),
        _ => truths_sweep_v1(pool).await.map(drop),
    }
}

async fn owner_of(pool: &sqlx::PgPool, channel: u64) -> Option<u64> {
    sqlx::query_scalar::<_, i64>(
        "SELECT owner_discord FROM minigame_matches WHERE channel_id = $1 \
          ORDER BY created_at DESC LIMIT 1",
    )
    .bind(i64::try_from(channel).unwrap())
    .fetch_optional(pool)
    .await
    .unwrap()
    .map(i64::unsigned_abs)
}

async fn ready_all(pool: &sqlx::PgPool, channel: u64) {
    if let Ok(room) = room_view_v1(pool, channel).await {
        for (player, _) in room.players {
            let _ = room_action_v1(pool, channel, player, RoomAction::Ready(true)).await;
        }
    }
}

async fn act(pool: &sqlx::PgPool, base: u64, dice: u64) -> (u64, Outcome) {
    let game = dice % GAMES;
    let channel = base + game;
    let mut user = base + 100 + (dice >> 8) % PEOPLE;
    let other = base + 100 + (dice >> 16) % PEOPLE;
    let what = (dice >> 24) % 24;
    // Buttons of the owner are mostly pressed by the owner, when everybody is ready.
    let owner = matches!(what, 11 | 12 | 15 | 16 | 20..=22) && !(dice >> 36).is_multiple_of(8);
    if owner {
        user = owner_of(pool, channel).await.unwrap_or(user);
    }
    if what == 11 {
        ready_all(pool, channel).await;
    }
    let on = (dice >> 32).is_multiple_of(2);
    let room = |action| async move { room_action_v1(pool, channel, user, action).await.map(drop) };
    let outcome = match what {
        0..=2 => create(pool, base, game, channel, user).await,
        3..=6 => match room_wait_v1(pool, channel, user).await {
            Ok(None) => join(pool, game, channel, user).await,
            other => other.map(drop),
        },
        // Somebody who skips the queue.
        7 => join(pool, game, channel, user).await,
        8..=10 => room(RoomAction::Ready(true)).await,
        11 | 12 => start(pool, game, channel, user).await,
        13 | 14 => leave(pool, game, channel, user).await,
        15 | 16 => room_again_v1(pool, channel, user).await.map(drop),
        17 => room_fill_v1(pool, channel).await.map(drop),
        18 => room_watch_v1(pool, channel, user, on).await,
        19 => room_unqueue_v1(pool, channel, user).await.map(drop),
        20 => room(RoomAction::Lock(on)).await,
        21 => {
            room(if on {
                RoomAction::Kick(other)
            } else {
                RoomAction::Ban(other)
            })
            .await
        }
        22 => {
            room(match (dice >> 40) % 4 {
                0 => RoomAction::Transfer(other),
                1 => RoomAction::Invite(other),
                2 => RoomAction::Unban(other),
                _ => RoomAction::Close,
            })
            .await
        }
        _ => sweep(pool, game).await,
    };
    (what, outcome)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rooms_stay_consistent_when_everybody_presses_everything() {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        eprintln!("DATABASE_URL is not set; skipping PostgreSQL integration test");
        return;
    };
    let store = PgStore::connect(&database_url).await.unwrap();
    store.migrate().await.unwrap();
    // As the bot does at startup; otherwise the first game loads its words inside a transaction.
    tokio::task::spawn_blocking(prepare_game_content)
        .await
        .unwrap();
    let base = u64::try_from(Uuid::now_v7().as_u128() >> 70).unwrap() * 1_000;
    let mut tasks = Vec::new();
    for task in 0..12_u64 {
        let pool = store.pool().clone();
        tasks.push(tokio::spawn(async move {
            let mut state = base ^ (task + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let mut done = [0_u32; 24];
            for _ in 0..600 {
                // SplitMix64: any order is as good as another.
                state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
                let mut dice = (state ^ (state >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                dice = (dice ^ (dice >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                dice ^= dice >> 31;
                let (what, outcome) = act(&pool, base, dice).await;
                match outcome {
                    Ok(()) => done[usize::try_from(what).unwrap()] += 1,
                    Err(error @ (BombError::Database(_) | BombError::InvalidStoredState)) => {
                        panic!("action {what} in game {}: {error:?}", dice % GAMES)
                    }
                    Err(_) => {}
                }
            }
            done
        }));
    }
    let mut done = [0_u32; 24];
    for task in tasks {
        for (total, count) in done.iter_mut().zip(task.await.unwrap()) {
            *total += count;
        }
    }
    println!("succeeded per action: {done:?}");
    assert!(done[11] + done[12] > 0, "no match ever started: {done:?}");

    let first = i64::try_from(base).unwrap();
    for (what, broken) in [
        (
            "a seat without a lease, or the other way round",
            "SELECT count(*) FROM ( \
                 SELECT p.match_id, p.discord_user_id FROM minigame_match_players p \
                   JOIN minigame_matches m ON m.id = p.match_id \
                  WHERE m.guild_id = $1 AND m.state IN ('LOBBY', 'ACTIVE') AND p.alive) seats \
              FULL JOIN (SELECT l.match_id, l.discord_user_id FROM minigame_player_leases l \
                   JOIN minigame_matches m ON m.id = l.match_id WHERE m.guild_id = $1) leases \
                USING (match_id, discord_user_id) \
              WHERE seats.* IS NULL OR leases.* IS NULL",
        ),
        (
            "somebody banned who is inside",
            "SELECT count(*) FROM minigame_match_guests g \
               JOIN minigame_matches m ON m.id = g.match_id \
              WHERE m.guild_id = $1 AND m.state = 'LOBBY' AND g.access = 'BANNED' AND ( \
                 EXISTS (SELECT 1 FROM minigame_match_players x WHERE x.match_id = g.match_id \
                            AND x.discord_user_id = g.discord_user_id) \
                 OR EXISTS (SELECT 1 FROM minigame_match_queue x WHERE x.match_id = g.match_id \
                            AND x.discord_user_id = g.discord_user_id) \
                 OR EXISTS (SELECT 1 FROM minigame_match_spectators x \
                            WHERE x.match_id = g.match_id \
                            AND x.discord_user_id = g.discord_user_id))",
        ),
        (
            "an open room whose owner is not in it",
            "SELECT count(*) FROM minigame_matches m \
              WHERE m.guild_id = $1 AND m.state = 'LOBBY' AND NOT EXISTS ( \
                 SELECT 1 FROM minigame_match_players p WHERE p.match_id = m.id \
                    AND p.discord_user_id = m.owner_discord)",
        ),
        (
            "a player who also waits or watches",
            "SELECT count(*) FROM minigame_match_players p \
               JOIN minigame_matches m ON m.id = p.match_id AND m.state = 'LOBBY' \
              WHERE m.guild_id = $1 AND ( \
                 EXISTS (SELECT 1 FROM minigame_match_queue x WHERE x.match_id = p.match_id \
                            AND x.discord_user_id = p.discord_user_id) \
                 OR EXISTS (SELECT 1 FROM minigame_match_spectators x \
                            WHERE x.match_id = p.match_id \
                            AND x.discord_user_id = p.discord_user_id))",
        ),
    ] {
        let count: i64 = sqlx::query_scalar(broken)
            .bind(first)
            .fetch_one(store.pool())
            .await
            .unwrap();
        assert_eq!(count, 0, "{what}");
    }
}
