//! The notification inbox (Spec §68). Database triggers (migration 0091) write a row in the same
//! transaction as a sale, payment, trade, draw or case decision, so none is lost; finished jobs are
//! found by [`collect_ready_notifications_v1`]. The inbox keeps every row whether or not a DM works.
//!
//! PROPOSED: the default is the inbox alone, plus a DM for SECURITY and SYSTEM. Sales of the same
//! seller join one row until it is read or sent, and a row waits 30 seconds before it is sent.

use serde_json::Value;
use sqlx::PgPool;
use thiserror::Error;
use uuid::Uuid;

pub const NOTIFICATION_CATEGORIES: [&str; 11] = [
    "QUEST",
    "MARKET",
    "TRADE",
    "CLAN",
    "AUTOMATION",
    "PROCESSING",
    "EVENT",
    "ECONOMY",
    "ACHIEVEMENT",
    "SECURITY",
    "SYSTEM",
];
const INBOX_PAGE: i64 = 10;
const RETENTION_DAYS: i32 = 90;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NotificationMode {
    Off,
    Inbox,
    DirectMessage,
    Channel,
    Both,
}

impl NotificationMode {
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text.to_ascii_lowercase().as_str() {
            "off" => Self::Off,
            "inbox" => Self::Inbox,
            "dm" => Self::DirectMessage,
            "channel" => Self::Channel,
            "both" => Self::Both,
            _ => return None,
        })
    }

    const fn code(self) -> &'static str {
        match self {
            Self::Off => "OFF",
            Self::Inbox => "INBOX",
            Self::DirectMessage => "DM",
            Self::Channel => "CHANNEL",
            Self::Both => "BOTH",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Notification {
    pub category: String,
    pub kind: String,
    pub params: Value,
    pub events: i64,
    pub amount: i64,
    /// Unix seconds.
    pub created_at: i64,
    pub unread: bool,
}

type NotificationRow = (String, String, Value, i64, i64, i64, bool);

impl From<NotificationRow> for Notification {
    fn from((category, kind, params, events, amount, created_at, unread): NotificationRow) -> Self {
        Self {
            category,
            kind,
            params,
            events,
            amount,
            created_at,
            unread,
        }
    }
}

/// One row to send now.
#[derive(Clone, Debug, PartialEq)]
pub struct NotificationDelivery {
    pub discord_user_id: u64,
    pub direct_message: bool,
    pub channel_id: Option<u64>,
    pub notification: Notification,
}

#[derive(Debug, Error)]
pub enum NotificationError {
    #[error("there is no such category")]
    UnknownCategory,
    #[error("security and system notices cannot be turned off")]
    CannotTurnOff,
    #[error("your account does not exist")]
    PlayerNotFound,
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
}

fn snowflake(id: u64) -> Result<i64, NotificationError> {
    i64::try_from(id).map_err(|_| NotificationError::SnowflakeOutOfRange)
}

/// The latest rows, newest first, which count as read from now on, and how many older ones are
/// still unread.
pub async fn read_notifications_v1(
    pool: &PgPool,
    discord_user_id: u64,
) -> Result<(Vec<Notification>, i64), NotificationError> {
    let actor = snowflake(discord_user_id)?;
    let mut tx = pool.begin().await?;
    let rows: Vec<NotificationRow> = sqlx::query_as(
        "WITH page AS ( \
             SELECT n.id, n.read_at IS NULL AS unread FROM notifications n \
               JOIN players p ON p.id = n.player_id \
              WHERE p.discord_user_id = $1 ORDER BY n.id DESC LIMIT $2), \
         marked AS ( \
             UPDATE notifications n SET read_at = COALESCE(n.read_at, clock_timestamp()) \
               FROM page WHERE n.id = page.id \
             RETURNING n.id, n.category, n.kind, n.params, n.events, n.amount, \
                       EXTRACT(EPOCH FROM n.created_at)::BIGINT AS created_at, page.unread) \
         SELECT category, kind, params, events, amount, created_at, unread \
           FROM marked ORDER BY id DESC",
    )
    .bind(actor)
    .bind(INBOX_PAGE)
    .fetch_all(&mut *tx)
    .await?;
    let older: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM notifications n JOIN players p ON p.id = n.player_id \
          WHERE p.discord_user_id = $1 AND n.read_at IS NULL",
    )
    .bind(actor)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((rows.into_iter().map(Notification::from).collect(), older))
}

/// `channel_id` is where a CHANNEL or BOTH mode posts.
pub async fn set_notification_mode_v1(
    pool: &PgPool,
    discord_user_id: u64,
    category: &str,
    mode: NotificationMode,
    channel_id: u64,
) -> Result<(), NotificationError> {
    let category = category.to_ascii_uppercase();
    if !NOTIFICATION_CATEGORIES.contains(&category.as_str()) {
        return Err(NotificationError::UnknownCategory);
    }
    if mode == NotificationMode::Off && matches!(category.as_str(), "SECURITY" | "SYSTEM") {
        return Err(NotificationError::CannotTurnOff);
    }
    let channel = matches!(mode, NotificationMode::Channel | NotificationMode::Both)
        .then(|| snowflake(channel_id))
        .transpose()?;
    let changed = sqlx::query(
        "INSERT INTO notification_preferences (player_id, category, mode, channel_id) \
         SELECT id, $2, $3, $4 FROM players WHERE discord_user_id = $1 AND status <> 'DELETED' \
         ON CONFLICT (player_id, category) \
         DO UPDATE SET mode = EXCLUDED.mode, channel_id = EXCLUDED.channel_id",
    )
    .bind(snowflake(discord_user_id)?)
    .bind(category)
    .bind(mode.code())
    .bind(channel)
    .execute(pool)
    .await?;
    if changed.rows_affected() == 1 {
        Ok(())
    } else {
        Err(NotificationError::PlayerNotFound)
    }
}

/// Reports jobs and automation trips that finished since the last call.
pub async fn collect_ready_notifications_v1(pool: &PgPool) -> Result<(), sqlx::Error> {
    // A row whose category is off is not written, so those players are left out here too.
    sqlx::query(
        "SELECT graphite_notify(r.player_id, r.category, r.kind, r.event_key) \
           FROM ( \
             SELECT j.player_id, 'PROCESSING' AS category, 'JOB_READY_' || j.service_kind AS kind, \
                    'job:' || j.id AS event_key \
               FROM service_jobs j \
               LEFT JOIN forge_jobs f ON f.job_id = j.id \
               LEFT JOIN repair_jobs r ON r.job_id = j.id \
               LEFT JOIN advanced_forge_jobs a ON a.job_id = j.id \
               LEFT JOIN smelt_jobs s ON s.job_id = j.id \
              WHERE j.state = 'RUNNING' \
                AND COALESCE(f.ready_at, r.ready_at, a.ready_at, \
                             s.started_at + make_interval(secs => s.units * s.unit_millis / 1000.0)) \
                    <= now() \
             UNION ALL \
             SELECT player_id, 'AUTOMATION', 'TRIP_READY_' || machine, \
                    'trip:' || machine || ':' || EXTRACT(EPOCH FROM ends_at) \
               FROM automation_trips WHERE ends_at <= now()) r \
          WHERE NOT EXISTS (SELECT 1 FROM notifications n \
                             WHERE n.player_id = r.player_id AND n.event_key = r.event_key)",
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Takes the rows that are due to be sent. A row is given out once: it stays in the inbox, so a DM
/// that fails is not tried again.
pub async fn take_notification_deliveries_v1(
    pool: &PgPool,
) -> Result<Vec<NotificationDelivery>, sqlx::Error> {
    type Row = (
        i64,
        String,
        Option<i64>,
        String,
        String,
        Value,
        i64,
        i64,
        i64,
    );
    // Rows that nobody wants sent are closed in bulk, or a busy hour of them would keep the
    // messages waiting.
    sqlx::query(
        "UPDATE notifications n SET delivered_at = clock_timestamp() \
           FROM (SELECT w.id FROM notifications w \
                   LEFT JOIN notification_preferences f \
                     ON f.player_id = w.player_id AND f.category = w.category \
                  WHERE w.delivered_at IS NULL \
                    AND w.created_at <= clock_timestamp() - INTERVAL '30 seconds' \
                    AND COALESCE(f.mode, CASE WHEN w.category IN ('SECURITY', 'SYSTEM') \
                                              THEN 'DM' ELSE 'INBOX' END) IN ('INBOX', 'OFF') \
                  ORDER BY w.created_at LIMIT 5000 FOR UPDATE OF w SKIP LOCKED) quiet \
          WHERE n.id = quiet.id",
    )
    .execute(pool)
    .await?;
    let rows: Vec<Row> = sqlx::query_as(
        "UPDATE notifications n SET delivered_at = clock_timestamp() \
           FROM (SELECT w.id, p.discord_user_id, f.channel_id, \
                        COALESCE(f.mode, CASE WHEN w.category IN ('SECURITY', 'SYSTEM') \
                                              THEN 'DM' ELSE 'INBOX' END) AS mode \
                   FROM notifications w JOIN players p ON p.id = w.player_id \
                   LEFT JOIN notification_preferences f \
                     ON f.player_id = w.player_id AND f.category = w.category \
                  WHERE w.delivered_at IS NULL \
                    AND w.created_at <= clock_timestamp() - INTERVAL '30 seconds' \
                    AND COALESCE(f.mode, CASE WHEN w.category IN ('SECURITY', 'SYSTEM') \
                                              THEN 'DM' ELSE 'INBOX' END) NOT IN ('INBOX', 'OFF') \
                  ORDER BY w.created_at LIMIT 25 FOR UPDATE OF w SKIP LOCKED) due \
          WHERE n.id = due.id \
      RETURNING due.discord_user_id, due.mode, due.channel_id, n.category, n.kind, n.params, \
                n.events, n.amount, EXTRACT(EPOCH FROM n.created_at)::BIGINT",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .filter(|row| !matches!(row.1.as_str(), "INBOX" | "OFF"))
        .filter_map(
            |(user, mode, channel, category, kind, params, events, amount, created_at)| {
                Some(NotificationDelivery {
                    discord_user_id: u64::try_from(user).ok()?,
                    direct_message: mode != "CHANNEL",
                    channel_id: channel.and_then(|channel| u64::try_from(channel).ok()),
                    notification: Notification {
                        category,
                        kind,
                        params,
                        events,
                        amount,
                        created_at,
                        unread: true,
                    },
                })
            },
        )
        .collect())
}

/// Deletes read rows after 90 days, except security notices (PROPOSED). A finished job that is still
/// not collected keeps its row, or it would be reported again.
pub async fn purge_notifications_v1(pool: &PgPool) -> Result<u64, sqlx::Error> {
    Ok(sqlx::query(
        "DELETE FROM notifications \
          WHERE read_at < now() - make_interval(days => $1) \
            AND category NOT IN ('SECURITY', 'SYSTEM', 'PROCESSING', 'AUTOMATION')",
    )
    .bind(RETENTION_DAYS)
    .execute(pool)
    .await?
    .rows_affected())
}

/// Tells one player about something that has no database row of its own to hang a trigger on.
pub(crate) async fn notify(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    player_id: Uuid,
    category: &str,
    kind: &str,
    event_key: &str,
    params: Value,
    amount: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT graphite_notify($1, $2, $3, $4, $5, $6)")
        .bind(player_id)
        .bind(category)
        .bind(kind)
        .bind(event_key)
        .bind(params)
        .bind(amount)
        .execute(&mut **tx)
        .await?;
    Ok(())
}
