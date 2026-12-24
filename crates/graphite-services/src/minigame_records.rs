//! Personal Minigame records. They are statistics: nothing is paid for them.

use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

/// Adds one finished game. `score` is better when higher; returns the best score so far.
pub(crate) async fn record_game(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
    game: &str,
    won: bool,
    score: Option<i64>,
) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar(
        "INSERT INTO minigame_records AS r (player_id, game, plays, wins, best) \
         VALUES ($1, $2, 1, $3, $4) \
         ON CONFLICT (player_id, game) DO UPDATE SET plays = r.plays + 1, \
             wins = r.wins + EXCLUDED.wins, best = GREATEST(r.best, EXCLUDED.best), \
             updated_at = now() \
         RETURNING best",
    )
    .bind(player_id)
    .bind(game)
    .bind(i32::from(won))
    .bind(score)
    .fetch_one(&mut **tx)
    .await
}

#[derive(Clone, Debug, Eq, PartialEq, sqlx::FromRow)]
pub struct MinigameRecord {
    pub game: String,
    pub plays: i32,
    pub wins: i32,
    /// Words per minute, correct answers or points, depending on the game.
    pub best: Option<i64>,
}

pub async fn minigame_records_v1(
    pool: &PgPool,
    discord_user_id: u64,
) -> Result<Vec<MinigameRecord>, sqlx::Error> {
    let Ok(actor) = i64::try_from(discord_user_id) else {
        return Ok(Vec::new());
    };
    sqlx::query_as(
        "SELECT r.game, r.plays, r.wins, r.best FROM minigame_records r \
           JOIN players p ON p.id = r.player_id \
          WHERE p.discord_user_id = $1 ORDER BY r.game",
    )
    .bind(actor)
    .fetch_all(pool)
    .await
}
