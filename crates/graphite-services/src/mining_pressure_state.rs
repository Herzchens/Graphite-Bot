use sqlx::{Postgres, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::{
    MiningDepth, MiningGeologicalPressure, MiningGeologyError, MiningPressureContribution,
};

#[derive(Debug, Error)]
pub enum MiningPressureStateError {
    #[error(transparent)]
    Geology(#[from] MiningGeologyError),
    #[error("stored geological pressure state is malformed")]
    MalformedState,
    #[error("geological pressure must be locked in this transaction before it is disturbed")]
    NotLocked,
    #[error("geological pressure storage failed")]
    Database(Box<sqlx::Error>),
}

impl From<sqlx::Error> for MiningPressureStateError {
    fn from(value: sqlx::Error) -> Self {
        Self::Database(Box::new(value))
    }
}

/// Locks the `(player, depth)` pressure row, applies continuous recovery up to PostgreSQL's
/// transaction time, persists the recovered value and returns it for the roll that follows.
///
/// Elapsed time comes from the database clock (not the caller), is computed in whole
/// milliseconds, and the recovered value is written back with `last_recovered_at = now()` so
/// recovery is never counted twice. A rollback leaves the previous pressure and timestamp intact.
pub async fn lock_recovered_mining_pressure(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
    depth: MiningDepth,
) -> Result<MiningGeologicalPressure, MiningPressureStateError> {
    let depth_index = i16::from(depth.index());
    sqlx::query(
        "INSERT INTO player_mining_geological_pressure (player_id, depth_index) \
         VALUES ($1, $2) ON CONFLICT (player_id, depth_index) DO NOTHING",
    )
    .bind(player_id)
    .bind(depth_index)
    .execute(&mut **tx)
    .await?;
    let (stored, elapsed_millis): (i64, i64) = sqlx::query_as(
        "SELECT pressure_scaled, \
                GREATEST(0, FLOOR(EXTRACT(EPOCH FROM (now() - last_recovered_at)) * 1000))::BIGINT \
         FROM player_mining_geological_pressure \
         WHERE player_id = $1 AND depth_index = $2 FOR UPDATE",
    )
    .bind(player_id)
    .bind(depth_index)
    .fetch_one(&mut **tx)
    .await?;
    let stored = MiningGeologicalPressure::from_scaled(
        u64::try_from(stored).map_err(|_| MiningPressureStateError::MalformedState)?,
    )
    .map_err(|_| MiningPressureStateError::MalformedState)?;
    let recovered = stored.recovered(
        u64::try_from(elapsed_millis).map_err(|_| MiningPressureStateError::MalformedState)?,
    );
    write_pressure(tx, player_id, depth_index, recovered).await?;
    Ok(recovered)
}

/// Adds a committed result's disturbance to the pressure locked by
/// [`lock_recovered_mining_pressure`] in the same transaction and returns the new pressure.
pub async fn apply_mining_disturbance(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
    depth: MiningDepth,
    contribution: MiningPressureContribution,
) -> Result<MiningGeologicalPressure, MiningPressureStateError> {
    let depth_index = i16::from(depth.index());
    // The row lock taken above makes this read the value we just wrote and no one else can race.
    let stored: Option<i64> = sqlx::query_scalar(
        "SELECT pressure_scaled FROM player_mining_geological_pressure \
         WHERE player_id = $1 AND depth_index = $2 FOR UPDATE",
    )
    .bind(player_id)
    .bind(depth_index)
    .fetch_optional(&mut **tx)
    .await?;
    let stored = stored.ok_or(MiningPressureStateError::NotLocked)?;
    let current = MiningGeologicalPressure::from_scaled(
        u64::try_from(stored).map_err(|_| MiningPressureStateError::MalformedState)?,
    )
    .map_err(|_| MiningPressureStateError::MalformedState)?;
    let next = current.disturbed(depth, contribution)?;
    write_pressure(tx, player_id, depth_index, next).await?;
    Ok(next)
}

async fn write_pressure(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
    depth_index: i16,
    pressure: MiningGeologicalPressure,
) -> Result<(), MiningPressureStateError> {
    sqlx::query(
        "UPDATE player_mining_geological_pressure \
         SET pressure_scaled = $3, last_recovered_at = now(), updated_at = now() \
         WHERE player_id = $1 AND depth_index = $2",
    )
    .bind(player_id)
    .bind(depth_index)
    .bind(i64::try_from(pressure.scaled()).map_err(|_| MiningPressureStateError::MalformedState)?)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
