//! Operator-managed events (Spec §64, §65): DRAFT, SCHEDULED, ACTIVE, PAUSED, ENDED, CANCELLED.
//!
//! PROPOSED: only Activity EXP, action-speed and job-speed (processing) events exist
//! (Money-reward events need a whitelisted reward tag that no hook provides yet, so they are
//! refused). Smelting, Forge and Repair jobs keep the modifiers in force when they are confirmed. Concurrent Global,
//! Partner-guild and System events combine through the shared registry kernel: one counted entry
//! per stack group (default `<scope>:<family>`), additive across groups, clamped to the canonical
//! family cap. Instant operations evaluate events at commit time inside their own transaction;
//! the Partner guild comes from the transaction setting `graphite.guild_id`. Downtime: a shared
//! heartbeat row proves the service was up; any gap over 30 s extends every ACTIVE event by the
//! gap, so an event never loses usable time and no shard can pay on a stale clock. Ending or
//! cancelling an event never touches rewards that were already committed.

use sqlx::{PgPool, Postgres, Row, Transaction};
use thiserror::Error;

use crate::modifier_registry::{
    CombinedModifier, ModifierContext, ModifierEntry, ModifierFamily, ModifierKind, ModifierScope,
    combine_modifiers, modifier_applies, modifier_family_cap_bp,
};

const DOWNTIME_THRESHOLD_SECS: f64 = 30.0;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EventScope {
    Global,
    PartnerGuild(u64),
    System,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EventSpec {
    pub name: String,
    pub scope: EventScope,
    pub family: ModifierFamily,
    pub value_bp: i64,
    pub duration_secs: i64,
    pub automation_allowed: bool,
    /// Defaults to `<scope>:<family>`.
    pub stack_group: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Event {
    pub id: i64,
    pub name: String,
    pub scope: String,
    pub guild_id: Option<u64>,
    pub family: String,
    pub value_bp: i64,
    pub stack_group: String,
    pub automation_allowed: bool,
    pub state: String,
    pub duration_secs: i64,
    pub seconds_left: Option<i64>,
    pub compensated_secs: i64,
}

#[derive(Debug, Error)]
pub enum EventError {
    #[error("this family cannot be driven by events yet")]
    UnsupportedFamily,
    #[error("the value must be between 1 and the family cap in basis points")]
    BadValue,
    #[error("the duration must be between 1 minute and 30 days")]
    BadDuration,
    #[error("the name must be 1-80 characters")]
    BadName,
    #[error("no such event")]
    NotFound,
    #[error("that transition is not allowed from the event's current state")]
    InvalidTransition,
    #[error("invalid identifier")]
    InvalidId,
    #[error(transparent)]
    Modifier(#[from] crate::modifier_registry::ModifierError),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct EventBonus {
    pub applied_bp: i64,
    pub cap_applied: bool,
    pub event_ids: Vec<i64>,
}

const fn family_code(family: ModifierFamily) -> Option<&'static str> {
    match family {
        ModifierFamily::ActivityExp => Some("ACTIVITY_EXP"),
        ModifierFamily::ActionSpeed => Some("ACTION_SPEED"),
        ModifierFamily::ProcessingSpeed => Some("PROCESSING_SPEED"),
        _ => None,
    }
}

fn family_of(code: &str) -> Option<ModifierFamily> {
    match code {
        "ACTIVITY_EXP" => Some(ModifierFamily::ActivityExp),
        "ACTION_SPEED" => Some(ModifierFamily::ActionSpeed),
        "PROCESSING_SPEED" => Some(ModifierFamily::ProcessingSpeed),
        _ => None,
    }
}

macro_rules! cols {
    () => {
        "id, name, scope, guild_id, family, value_bp, stack_group, automation_allowed, state, \
         duration_secs, compensated_secs, \
         CASE state WHEN 'ACTIVE' THEN GREATEST(0, CEIL(EXTRACT(EPOCH FROM \
              (ends_at - clock_timestamp()))))::BIGINT \
              WHEN 'PAUSED' THEN remaining_secs END AS seconds_left"
    };
}

fn read(row: &sqlx::postgres::PgRow) -> Result<Event, EventError> {
    let guild: Option<i64> = row.try_get("guild_id")?;
    Ok(Event {
        id: row.try_get("id")?,
        name: row.try_get("name")?,
        scope: row.try_get("scope")?,
        guild_id: guild
            .map(|id| u64::try_from(id).map_err(|_| EventError::InvalidId))
            .transpose()?,
        family: row.try_get("family")?,
        value_bp: i64::from(row.try_get::<i32, _>("value_bp")?),
        stack_group: row.try_get("stack_group")?,
        automation_allowed: row.try_get("automation_allowed")?,
        state: row.try_get("state")?,
        duration_secs: row.try_get("duration_secs")?,
        seconds_left: row.try_get("seconds_left")?,
        compensated_secs: row.try_get("compensated_secs")?,
    })
}

pub async fn event_create_v1(
    pool: &PgPool,
    operator: u64,
    spec: &EventSpec,
) -> Result<Event, EventError> {
    let code = family_code(spec.family).ok_or(EventError::UnsupportedFamily)?;
    if !(1..=modifier_family_cap_bp(spec.family)).contains(&spec.value_bp) {
        return Err(EventError::BadValue);
    }
    if !(60..=30 * 86_400).contains(&spec.duration_secs) {
        return Err(EventError::BadDuration);
    }
    let name = spec.name.trim();
    if name.is_empty() || name.chars().count() > 80 || name.chars().any(char::is_control) {
        return Err(EventError::BadName);
    }
    let (scope, guild) = match spec.scope {
        EventScope::Global => ("GLOBAL", None),
        EventScope::System => ("SYSTEM", None),
        EventScope::PartnerGuild(id) => (
            "PARTNER_GUILD",
            Some(i64::try_from(id).map_err(|_| EventError::InvalidId)?),
        ),
    };
    let group = spec
        .stack_group
        .clone()
        .unwrap_or_else(|| format!("{scope}:{code}"));
    let row = sqlx::query(concat!(
        "INSERT INTO events (name, scope, guild_id, family, value_bp, stack_group, \
                automation_allowed, duration_secs, created_by) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) RETURNING ",
        cols!()
    ))
    .bind(name)
    .bind(scope)
    .bind(guild)
    .bind(code)
    .bind(i32::try_from(spec.value_bp).map_err(|_| EventError::BadValue)?)
    .bind(group)
    .bind(spec.automation_allowed)
    .bind(spec.duration_secs)
    .bind(i64::try_from(operator).map_err(|_| EventError::InvalidId)?)
    .fetch_one(pool)
    .await?;
    read(&row)
}

pub async fn event_get_v1(pool: &PgPool, id: i64) -> Result<Event, EventError> {
    let row = sqlx::query(concat!("SELECT ", cols!(), " FROM events WHERE id = $1"))
        .bind(id)
        .fetch_optional(pool)
        .await?
        .ok_or(EventError::NotFound)?;
    read(&row)
}

/// Events that are not finished, newest first.
pub async fn events_open_v1(pool: &PgPool) -> Result<Vec<Event>, EventError> {
    sqlx::query(concat!(
        "SELECT ",
        cols!(),
        " FROM events WHERE state IN ('DRAFT','SCHEDULED','ACTIVE','PAUSED') \
          ORDER BY id DESC LIMIT 25"
    ))
    .fetch_all(pool)
    .await?
    .iter()
    .map(read)
    .collect()
}

async fn transition(pool: &PgPool, id: i64, sql: &'static str) -> Result<Event, EventError> {
    match sqlx::query(sql).bind(id).fetch_optional(pool).await? {
        Some(row) => read(&row),
        None => {
            event_get_v1(pool, id).await?;
            Err(EventError::InvalidTransition)
        }
    }
}

/// DRAFT -> SCHEDULED, starting `in_secs` from now.
pub async fn event_schedule_v1(pool: &PgPool, id: i64, in_secs: i64) -> Result<Event, EventError> {
    if !(0..=365 * 86_400).contains(&in_secs) {
        return Err(EventError::BadDuration);
    }
    let row = sqlx::query(concat!(
        "UPDATE events SET state = 'SCHEDULED', version = version + 1, \
                starts_at = clock_timestamp() + make_interval(secs => $2) \
          WHERE id = $1 AND state = 'DRAFT' RETURNING ",
        cols!()
    ))
    .bind(id)
    .bind(i64_to_f64(in_secs))
    .fetch_optional(pool)
    .await?;
    match row {
        Some(row) => read(&row),
        None => {
            event_get_v1(pool, id).await?;
            Err(EventError::InvalidTransition)
        }
    }
}

#[allow(clippy::cast_precision_loss)]
const fn i64_to_f64(value: i64) -> f64 {
    value as f64
}

/// DRAFT or SCHEDULED -> ACTIVE now.
pub async fn event_start_v1(pool: &PgPool, id: i64) -> Result<Event, EventError> {
    transition(
        pool,
        id,
        concat!(
            "UPDATE events SET state = 'ACTIVE', activated_at = clock_timestamp(), starts_at = NULL, \
                    ends_at = clock_timestamp() + make_interval(secs => duration_secs::float8) \
              WHERE id = $1 AND state IN ('DRAFT','SCHEDULED') RETURNING ",
            cols!()
        ),
    )
    .await
}

/// ACTIVE -> PAUSED, keeping the unused duration.
pub async fn event_pause_v1(pool: &PgPool, id: i64) -> Result<Event, EventError> {
    transition(
        pool,
        id,
        concat!(
            "UPDATE events SET state = 'PAUSED', \
                    remaining_secs = GREATEST(0, CEIL(EXTRACT(EPOCH FROM \
                        (ends_at - clock_timestamp()))))::BIGINT, ends_at = NULL \
              WHERE id = $1 AND state = 'ACTIVE' RETURNING ",
            cols!()
        ),
    )
    .await
}

/// PAUSED -> ACTIVE with the saved duration.
pub async fn event_resume_v1(pool: &PgPool, id: i64) -> Result<Event, EventError> {
    transition(
        pool,
        id,
        concat!(
            "UPDATE events SET state = 'ACTIVE', \
                    ends_at = clock_timestamp() + make_interval(secs => remaining_secs::float8), \
                    remaining_secs = NULL \
              WHERE id = $1 AND state = 'PAUSED' RETURNING ",
            cols!()
        ),
    )
    .await
}

/// ACTIVE or PAUSED -> ENDED early.
pub async fn event_end_v1(pool: &PgPool, id: i64) -> Result<Event, EventError> {
    transition(
        pool,
        id,
        concat!(
            "UPDATE events SET state = 'ENDED', ended_at = clock_timestamp(), ends_at = NULL, \
                    remaining_secs = NULL \
              WHERE id = $1 AND state IN ('ACTIVE','PAUSED') RETURNING ",
            cols!()
        ),
    )
    .await
}

/// Any unfinished state -> CANCELLED. Rewards already committed are untouched.
pub async fn event_cancel_v1(pool: &PgPool, id: i64) -> Result<Event, EventError> {
    transition(
        pool,
        id,
        concat!(
            "UPDATE events SET state = 'CANCELLED', ended_at = clock_timestamp(), ends_at = NULL, \
                    remaining_secs = NULL, starts_at = NULL \
              WHERE id = $1 AND state IN ('DRAFT','SCHEDULED','ACTIVE','PAUSED') RETURNING ",
            cols!()
        ),
    )
    .await
}

/// What one tick changed, for operator announcements.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct EventTick {
    pub compensated_secs: i64,
    pub started: Vec<i64>,
    pub ended: Vec<i64>,
}

/// Heartbeat, downtime compensation, scheduled starts and expiry, in one transaction.
pub async fn events_tick_v1(pool: &PgPool) -> Result<EventTick, EventError> {
    let mut tick = EventTick::default();
    let mut tx = pool.begin().await?;
    let gap: f64 = sqlx::query_scalar(
        "SELECT EXTRACT(EPOCH FROM (clock_timestamp() - last_beat))::float8 \
           FROM event_clock FOR UPDATE",
    )
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query("UPDATE event_clock SET last_beat = clock_timestamp()")
        .execute(&mut *tx)
        .await?;
    if gap > DOWNTIME_THRESHOLD_SECS {
        let secs = gap.ceil();
        sqlx::query(
            "UPDATE events SET ends_at = ends_at + make_interval(secs => $1), \
                    compensated_secs = compensated_secs + $2 WHERE state = 'ACTIVE'",
        )
        .bind(secs)
        .bind(secs as i64)
        .execute(&mut *tx)
        .await?;
        // A scheduled start that fell inside the outage simply opens late; it keeps its full length.
        tick.compensated_secs = secs as i64;
    }
    tick.started = sqlx::query_scalar(
        "UPDATE events SET state = 'ACTIVE', activated_at = clock_timestamp(), starts_at = NULL, \
                ends_at = clock_timestamp() + make_interval(secs => duration_secs::float8) \
          WHERE state = 'SCHEDULED' AND starts_at <= clock_timestamp() RETURNING id",
    )
    .fetch_all(&mut *tx)
    .await?;
    tick.ended = sqlx::query_scalar(
        "UPDATE events SET state = 'ENDED', ended_at = clock_timestamp(), ends_at = NULL \
          WHERE state = 'ACTIVE' AND ends_at <= clock_timestamp() RETURNING id",
    )
    .fetch_all(&mut *tx)
    .await?;
    announce_started(&mut tx).await?;
    tx.commit().await?;
    Ok(tick)
}

/// Tells players seen in the last 14 days about each event once, when it is ACTIVE.
async fn announce_started(tx: &mut Transaction<'_, Postgres>) -> Result<(), sqlx::Error> {
    sqlx::query(
        "WITH due AS (UPDATE events SET announced_at = clock_timestamp() \
              WHERE state = 'ACTIVE' AND announced_at IS NULL RETURNING id, name, guild_id), \
         recent AS (SELECT DISTINCT player_id FROM operations \
              WHERE state = 'COMMITTED' AND committed_at > now() - INTERVAL '14 days' \
                AND kind NOT IN ('ACHIEVEMENT_REWARD', 'CLAN_WEEKLY_REWARD', 'LOTTERY_PRIZE') \
                AND EXISTS (SELECT 1 FROM due)) \
         INSERT INTO notifications (player_id, category, kind, event_key, params) \
         SELECT p.id, 'EVENT', 'EVENT_STARTED', 'event:' || d.id, jsonb_build_object('name', d.name) \
           FROM due d CROSS JOIN recent r JOIN players p ON p.id = r.player_id AND p.status = 'ACTIVE' \
          WHERE (d.guild_id IS NULL OR EXISTS (SELECT 1 FROM guild_players g \
                    WHERE g.guild_id = d.guild_id AND g.player_id = p.id)) \
            AND NOT EXISTS (SELECT 1 FROM notification_preferences f \
                    WHERE f.player_id = p.id AND f.category = 'EVENT' AND f.mode = 'OFF') \
         ON CONFLICT (player_id, event_key) DO NOTHING",
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Binds the Partner guild context to the transaction (`graphite.guild_id`).
pub async fn set_event_guild_context_v1(
    tx: &mut Transaction<'_, Postgres>,
    guild_id: u64,
) -> Result<(), EventError> {
    sqlx::query("SELECT set_config('graphite.guild_id', $1, TRUE)")
        .bind(guild_id.to_string())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The combined, capped event bonus for `family` at the transaction's commit time.
pub async fn event_bonus_v1(
    tx: &mut Transaction<'_, Postgres>,
    family: ModifierFamily,
    automation: bool,
) -> Result<EventBonus, EventError> {
    bonus_with(tx, family, automation, None).await
}

/// How long a job confirmed now takes: `base` (any time unit) divided by one plus the job-speed
/// bonus, rounded half up.
pub(crate) async fn job_duration(
    tx: &mut Transaction<'_, Postgres>,
    base: i64,
) -> Result<i64, EventError> {
    let bonus = event_bonus_v1(tx, ModifierFamily::ProcessingSpeed, false).await?;
    Ok(sped_up(base, bonus.applied_bp))
}

fn sped_up(base: i64, bonus_bp: i64) -> i64 {
    let divisor = i128::from(10_000 + bonus_bp.max(0));
    let scaled = (i128::from(base) * 20_000 + divisor) / (divisor * 2);
    i64::try_from(scaled).unwrap_or(base).max(1)
}

/// The bonus on Activity EXP a player earns by hand: active events and their Rebirth bonus
/// (Spec §50) in the one capped bucket. Automation keeps its own fixed share and does not use it.
pub(crate) async fn activity_xp_gain_bonus(
    tx: &mut Transaction<'_, Postgres>,
    player_id: uuid::Uuid,
) -> Result<EventBonus, EventError> {
    let rebirths: i64 = sqlx::query_scalar("SELECT rebirth_count FROM players WHERE id = $1")
        .bind(player_id)
        .fetch_one(&mut **tx)
        .await?;
    let ppm =
        graphite_progression::rebirth_aexp_bonus_ppm(u64::try_from(rebirths).unwrap_or_default())
            .unwrap_or_default();
    let rebirth = (ppm > 0).then(|| ModifierEntry {
        source: "rebirth".to_owned(),
        family: ModifierFamily::ActivityExp,
        stack_group: "rebirth".to_owned(),
        value_bp: ppm / 100,
    });
    bonus_with(tx, ModifierFamily::ActivityExp, false, rebirth).await
}

async fn bonus_with(
    tx: &mut Transaction<'_, Postgres>,
    family: ModifierFamily,
    automation: bool,
    extra: Option<ModifierEntry>,
) -> Result<EventBonus, EventError> {
    let Some(code) = family_code(family) else {
        return Ok(EventBonus::default());
    };
    let rows = sqlx::query(
        "SELECT id, scope, value_bp, stack_group, automation_allowed FROM events \
          WHERE state = 'ACTIVE' AND ends_at > clock_timestamp() AND family = $1 \
            AND (scope <> 'PARTNER_GUILD' \
                 OR guild_id = NULLIF(current_setting('graphite.guild_id', TRUE), '')::BIGINT) \
          ORDER BY id",
    )
    .bind(code)
    .fetch_all(&mut **tx)
    .await?;
    let mut entries: Vec<ModifierEntry> = extra.into_iter().collect();
    let mut ids = Vec::new();
    for row in &rows {
        let scope = match row.try_get::<String, _>("scope")?.as_str() {
            "PARTNER_GUILD" => ModifierScope::PartnerGuild,
            "SYSTEM" => ModifierScope::System,
            _ => ModifierScope::Global,
        };
        let kind = match (scope, family) {
            (ModifierScope::PartnerGuild, _) => ModifierKind::Partner,
            (_, ModifierFamily::ActionSpeed | ModifierFamily::ProcessingSpeed) => {
                ModifierKind::Speed
            }
            _ => ModifierKind::ExpEvent,
        };
        let applies = modifier_applies(
            kind,
            ModifierContext {
                is_automation: automation,
                automation_allowed: row.try_get("automation_allowed")?,
                scope,
                // The query already restricted Partner events to the transaction's guild.
                in_partner_guild_context: true,
            },
        );
        if !applies {
            continue;
        }
        let id: i64 = row.try_get("id")?;
        ids.push(id);
        entries.push(ModifierEntry {
            source: format!("event:{id}"),
            family,
            stack_group: row.try_get("stack_group")?,
            value_bp: i64::from(row.try_get::<i32, _>("value_bp")?),
        });
    }
    let CombinedModifier {
        applied_bp,
        cap_applied,
        ..
    } = combine_modifiers(family, &entries)?;
    Ok(EventBonus {
        applied_bp,
        cap_applied,
        event_ids: ids,
    })
}

/// Family of a stored event, for display.
#[must_use]
pub fn event_family(event: &Event) -> Option<ModifierFamily> {
    family_of(&event.family)
}

#[cfg(test)]
mod tests {
    use super::sped_up;

    #[test]
    fn job_speed_shortens_and_never_lengthens_or_reaches_zero() {
        assert_eq!(sped_up(20_000, 0), 20_000);
        assert_eq!(sped_up(20_000, 3_333), 15_000);
        assert_eq!(sped_up(900, 2_500), 720);
        assert_eq!(sped_up(1, 3_333), 1);
        assert_eq!(sped_up(100, -500), 100);
    }
}
