//! System pause (Spec §93.3 rule 10): an operator pause or a restart moves every running deadline by
//! the time lost, so nobody loses a timed round to Graphite itself.
//!
//! PROPOSED: while paused every Minigame move is refused and no round starts or times out; rounds are
//! always extended, never cancelled, since their state is in PostgreSQL. A restart counts as a pause
//! once the last heartbeat is more than 5 s old, and so does a database that was away. Start
//! cooldowns and daily dates do not move.

use std::sync::atomic::{AtomicBool, Ordering};

use sqlx::{PgPool, Postgres, Transaction};

const RESTART_GAP_SECONDS: f64 = 5.0;

static PAUSED: AtomicBool = AtomicBool::new(false);
/// A heartbeat failed, so the next one has to look at how long the database was away.
static MISSED: AtomicBool = AtomicBool::new(false);

/// Whether Minigames are paused (in memory, loaded at startup).
#[must_use]
pub fn minigames_paused() -> bool {
    PAUSED.load(Ordering::Relaxed)
}

/// `$1` is when time stopped (Unix seconds) and `$2` how long for. Only deadlines that had not
/// passed by then move.
macro_rules! shift {
    ($table:literal, $deadline:literal) => {
        shift!($table, $deadline, "")
    };
    ($table:literal, $deadline:literal, $also:literal) => {
        concat!(
            "UPDATE ",
            $table,
            " SET ",
            $deadline,
            " = ",
            $deadline,
            " + make_interval(secs => $2)",
            $also,
            " WHERE ",
            $deadline,
            " > to_timestamp($1)"
        )
    };
}

const SHIFTS: [&str; 22] = [
    shift!("minigame_math_runs", "deadline"),
    shift!("minigame_wordle_runs", "expires_at"),
    shift!("minigame_hangman_runs", "expires_at"),
    shift!("minigame_typing_runs", "deadline"),
    shift!("minigame_guessr_runs", "expires_at"),
    shift!("minigame_guessr_streaks", "expires_at"),
    shift!("minigame_daily_guessr", "expires_at"),
    shift!("minigame_trivia_runs", "deadline"),
    shift!("minigame_matches", "lobby_expires_at"),
    shift!("minigame_bomb_state", "bomb_deadline"),
    shift!("minigame_truths_state", "phase_deadline"),
    shift!(
        "minigame_race_state",
        "deadline",
        ", started_at = started_at + make_interval(secs => $2)"
    ),
    shift!("minigame_wordle_room", "deadline"),
    shift!(
        "minigame_hangman_room",
        "deadline",
        ", started_at = started_at + make_interval(secs => $2)"
    ),
    shift!(
        "minigame_relay_state",
        "deadline",
        ", started_at = started_at + make_interval(secs => $2)"
    ),
    shift!(
        "minigame_math_room",
        "deadline",
        ", started_at = started_at + make_interval(secs => $2)"
    ),
    shift!("minigame_trivia_room", "deadline"),
    shift!(
        "minigame_guessr_room",
        "deadline",
        ", opened_at = opened_at + make_interval(secs => $2)"
    ),
    // A table whose own voice pause is running gets its time back when that pause ends.
    "UPDATE minigame_werewolf SET phase_deadline = phase_deadline + make_interval(secs => $2), \
            phase_started_at = phase_started_at + make_interval(secs => $2) \
      WHERE phase_deadline > to_timestamp($1) AND paused_at IS NULL",
    shift!("trivia_ambient_questions", "deadline"),
    // Daily boards expire 10 minutes after the last input.
    "UPDATE minigame_daily_wordle SET last_input_at = last_input_at + make_interval(secs => $2) \
      WHERE status = 'ACTIVE' AND last_input_at + interval '10 minutes' > to_timestamp($1)",
    "UPDATE minigame_daily_hangman SET last_input_at = last_input_at + make_interval(secs => $2) \
      WHERE status = 'ACTIVE' AND last_input_at + interval '10 minutes' > to_timestamp($1)",
];

async fn extend(
    tx: &mut Transaction<'_, Postgres>,
    from: f64,
    seconds: f64,
) -> Result<(), sqlx::Error> {
    for statement in SHIFTS {
        sqlx::query(statement)
            .bind(from)
            .bind(seconds)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

/// Locks the system row: `(paused since, seconds paused, last heartbeat, seconds since it)`.
async fn state(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<(Option<f64>, Option<f64>, f64, f64), sqlx::Error> {
    sqlx::query_as(
        "SELECT EXTRACT(EPOCH FROM paused_at)::float8, \
                EXTRACT(EPOCH FROM (clock_timestamp() - paused_at))::float8, \
                EXTRACT(EPOCH FROM heartbeat_at)::float8, \
                EXTRACT(EPOCH FROM (clock_timestamp() - heartbeat_at))::float8 \
           FROM minigame_system FOR UPDATE",
    )
    .fetch_one(&mut **tx)
    .await
}

/// Called at startup, before any Minigame input, and after a failed heartbeat: returns the downtime
/// given back, in seconds.
pub async fn minigames_recover_v1(pool: &PgPool) -> Result<Option<i64>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let (paused, _, beat, gap) = state(&mut tx).await?;
    PAUSED.store(paused.is_some(), Ordering::Relaxed);
    // An operator pause already covers the downtime; resume gives it back.
    let lost = paused.is_none() && gap > RESTART_GAP_SECONDS;
    if lost {
        extend(&mut tx, beat, gap).await?;
    }
    sqlx::query("UPDATE minigame_system SET heartbeat_at = clock_timestamp()")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(lost.then_some(gap as i64))
}

pub async fn minigames_heartbeat_v1(pool: &PgPool) -> Result<(), sqlx::Error> {
    let beat = if MISSED.load(Ordering::Relaxed) {
        minigames_recover_v1(pool).await.map(|_| ())
    } else {
        sqlx::query("UPDATE minigame_system SET heartbeat_at = clock_timestamp()")
            .execute(pool)
            .await
            .map(|_| ())
    };
    MISSED.store(beat.is_err(), Ordering::Relaxed);
    beat
}

/// Returns false when already paused.
pub async fn minigames_pause_v1(pool: &PgPool, operator: u64) -> Result<bool, sqlx::Error> {
    let changed = sqlx::query(
        "UPDATE minigame_system SET paused_at = clock_timestamp(), paused_by = $1 \
          WHERE paused_at IS NULL",
    )
    .bind(i64::try_from(operator).unwrap_or(0))
    .execute(pool)
    .await?;
    PAUSED.store(true, Ordering::Relaxed);
    Ok(changed.rows_affected() == 1)
}

/// Returns the seconds given back to running rounds, or `None` when not paused.
pub async fn minigames_resume_v1(pool: &PgPool) -> Result<Option<i64>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let (from, seconds, _, _) = state(&mut tx).await?;
    let lost = match (from, seconds) {
        (Some(from), Some(seconds)) => {
            extend(&mut tx, from, seconds).await?;
            sqlx::query("UPDATE minigame_system SET paused_at = NULL, paused_by = NULL")
                .execute(&mut *tx)
                .await?;
            Some(seconds as i64)
        }
        _ => None,
    };
    tx.commit().await?;
    PAUSED.store(false, Ordering::Relaxed);
    Ok(lost)
}
