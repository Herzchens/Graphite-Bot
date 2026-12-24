use sqlx::{Postgres, Transaction};
use thiserror::Error;
use uuid::Uuid;

/// Repeatable manual reward actions that share the persisted per-player cooldown table.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ManualActionKind {
    Fish,
    Mine,
}

impl ManualActionKind {
    const fn as_db(self) -> &'static str {
        match self {
            Self::Fish => "FISH",
            Self::Mine => "MINE",
        }
    }
}

/// The base cooldown, which changing the activity always takes in full.
const SWITCH_MILLIS: u32 = 10_000;

#[derive(Debug, Error)]
pub enum ManualActionCooldownError {
    #[error("manual action is on cooldown for another {remaining_millis} ms")]
    Active { remaining_millis: u64 },
    #[error("manual action cooldown must be positive and fit the supported range")]
    InvalidCooldown,
    #[error("manual action cooldown storage failed")]
    Database(Box<sqlx::Error>),
}

impl From<sqlx::Error> for ManualActionCooldownError {
    fn from(value: sqlx::Error) -> Self {
        Self::Database(Box::new(value))
    }
}

/// Rejects the action while the persisted cooldown is active, otherwise arms the next one.
///
/// PROPOSED lifecycle (replaceable by the owner's cooldown study): the caller-owned transaction
/// serializes on the `(player, action)` row, compares the stored `ready_at` to PostgreSQL's
/// transaction timestamp, and writes `ready_at = transaction time + cooldown_millis` in the same
/// transaction as the terminal outcome. A rollback therefore never arms a cooldown, a committed
/// request replays before reaching this function, and the clock is one authoritative database
/// source rather than caller-supplied time.
pub async fn enforce_and_arm_manual_action_cooldown(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    player_id: Uuid,
    action: ManualActionKind,
    cooldown_millis: u32,
) -> Result<(), ManualActionCooldownError> {
    if cooldown_millis == 0 {
        return Err(ManualActionCooldownError::InvalidCooldown);
    }
    // Speed bonuses shorten only the wait for the same activity: switching between Mining and Fishing
    // takes the full base from the last action (Spec, "Command cooldown semantics"). The caller holds
    // the player's lock, so the other row cannot be armed meanwhile.
    let switching: Option<i64> = sqlx::query_scalar(
        "SELECT CEIL($3 - EXTRACT(EPOCH FROM (now() - updated_at)) * 1000)::BIGINT \
         FROM player_manual_action_cooldowns \
         WHERE player_id = $1 AND action <> $2 AND armed_by_operation_id <> $4",
    )
    .bind(player_id)
    .bind(action.as_db())
    .bind(f64::from(SWITCH_MILLIS))
    .bind(operation_id)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some(remaining_millis) = switching.and_then(|left| u64::try_from(left).ok())
        && remaining_millis > 0
    {
        return Err(ManualActionCooldownError::Active { remaining_millis });
    }
    sqlx::query(
        "INSERT INTO player_manual_action_cooldowns (player_id, action, ready_at, armed_by_operation_id) \
         VALUES ($1, $2, now() - interval '1 millisecond', $3) ON CONFLICT (player_id, action) DO NOTHING",
    )
    .bind(player_id)
    .bind(action.as_db())
    .bind(operation_id)
    .execute(&mut **tx)
    .await?;

    let remaining_millis: i64 = sqlx::query_scalar(
        "SELECT GREATEST(0, CEIL(EXTRACT(EPOCH FROM (ready_at - now())) * 1000))::BIGINT \
         FROM player_manual_action_cooldowns WHERE player_id = $1 AND action = $2 FOR UPDATE",
    )
    .bind(player_id)
    .bind(action.as_db())
    .fetch_one(&mut **tx)
    .await?;
    if remaining_millis > 0 {
        return Err(ManualActionCooldownError::Active {
            remaining_millis: u64::try_from(remaining_millis)
                .map_err(|_| ManualActionCooldownError::InvalidCooldown)?,
        });
    }

    sqlx::query(
        "UPDATE player_manual_action_cooldowns \
         SET ready_at = now() + ($3::float8 * interval '1 millisecond'), armed_by_operation_id = $4, updated_at = now() \
         WHERE player_id = $1 AND action = $2",
    )
    .bind(player_id)
    .bind(action.as_db())
    .bind(f64::from(cooldown_millis))
    .bind(operation_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
