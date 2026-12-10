//! Human-reviewed content reports for Two Truths and a Lie (Spec §93.15 "UGC moderation/reporting").
//!
//! PROPOSED: a participant or any channel spectator reports the statements of the round in
//! progress (voting or reveal) with a category and an optional note. A reporter gets one report
//! per round and at most five per 24 hours. The reporter is stored for operators only. Reports
//! never punish anyone: an operator closes each as ACTIONED or DISMISSED, and any sanction goes
//! through an enforcement case. Evidence is kept 30 days after closure, longer only under a hold.

use sqlx::{PgPool, Row};
use thiserror::Error;
use uuid::Uuid;

const REPORTS_PER_DAY: i64 = 5;
const NOTE_LIMIT: usize = 300;
const GAME: &str = "TWO_TRUTHS";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReportCategory {
    Harassment,
    Offensive,
    Privacy,
    Spam,
    Other,
}

impl ReportCategory {
    const fn code(self) -> &'static str {
        match self {
            Self::Harassment => "HARASSMENT",
            Self::Offensive => "OFFENSIVE",
            Self::Privacy => "PRIVACY",
            Self::Spam => "SPAM",
            Self::Other => "OTHER",
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text.to_ascii_lowercase().as_str() {
            "harassment" => Self::Harassment,
            "offensive" => Self::Offensive,
            "privacy" => Self::Privacy,
            "spam" => Self::Spam,
            "other" => Self::Other,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReportOutcome {
    Actioned,
    Dismissed,
}

impl ReportOutcome {
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text.to_ascii_lowercase().as_str() {
            "actioned" => Some(Self::Actioned),
            "dismissed" => Some(Self::Dismissed),
            _ => None,
        }
    }

    const fn code(self) -> &'static str {
        match self {
            Self::Actioned => "ACTIONED",
            Self::Dismissed => "DISMISSED",
        }
    }
}

#[derive(Debug, Error)]
pub enum ReportError {
    #[error("there is no round to report in this channel right now")]
    NothingToReport,
    #[error("you cannot report your own statements")]
    OwnContent,
    #[error("you already reported this round")]
    Duplicate,
    #[error("you have reached the daily report limit")]
    RateLimited,
    #[error("the note must be at most 300 characters without control characters")]
    BadNote,
    #[error("no such report")]
    NotFound,
    #[error("that report is already closed")]
    Closed,
    #[error("invalid identifier")]
    InvalidId,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// An operator's view of one report; `reporter` must never leave operator-only surfaces.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContentReport {
    pub id: i64,
    pub match_id: Uuid,
    pub channel: u64,
    pub author: u64,
    pub reporter: u64,
    pub reporter_role: String,
    pub category: String,
    pub note: String,
    pub evidence: Vec<String>,
    pub status: String,
    pub held: bool,
}

fn id_of(value: u64) -> Result<i64, ReportError> {
    i64::try_from(value).map_err(|_| ReportError::InvalidId)
}

fn unid(value: i64) -> Result<u64, ReportError> {
    u64::try_from(value).map_err(|_| ReportError::InvalidId)
}

/// Files a report on the Two Truths round in `channel_id`; returns the report number.
pub async fn report_truths_v1(
    pool: &PgPool,
    channel_id: u64,
    reporter: u64,
    category: ReportCategory,
    note: &str,
) -> Result<i64, ReportError> {
    let note = note.trim();
    if note.chars().count() > NOTE_LIMIT || note.chars().any(char::is_control) {
        return Err(ReportError::BadNote);
    }
    let (channel, reporter) = (id_of(channel_id)?, id_of(reporter)?);
    let mut tx = pool.begin().await?;
    let round = sqlx::query(
        "SELECT m.id, m.guild_id, s.author_seat, s.statements, \
                (SELECT discord_user_id FROM minigame_match_players p \
                  WHERE p.match_id = m.id AND p.seat = s.author_seat) AS author, \
                EXISTS(SELECT 1 FROM minigame_match_players p \
                        WHERE p.match_id = m.id AND p.discord_user_id = $2) AS participant \
           FROM minigame_matches m JOIN minigame_truths_state s ON s.match_id = m.id \
          WHERE m.channel_id = $1 AND m.state = 'ACTIVE' AND m.game = $3 \
            AND s.phase IN ('VOTE', 'REVEAL') AND cardinality(s.statements) > 0",
    )
    .bind(channel)
    .bind(reporter)
    .bind(GAME)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(ReportError::NothingToReport)?;
    let author: Option<i64> = round.try_get("author")?;
    let author = author.ok_or(ReportError::NothingToReport)?;
    if author == reporter {
        return Err(ReportError::OwnContent);
    }
    // Serialize one reporter's filings so the daily limit cannot be raced.
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(reporter)
        .execute(&mut *tx)
        .await?;
    let recent: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM content_reports \
          WHERE reporter_discord = $1 AND created_at > clock_timestamp() - interval '24 hours'",
    )
    .bind(reporter)
    .fetch_one(&mut *tx)
    .await?;
    if recent >= REPORTS_PER_DAY {
        return Err(ReportError::RateLimited);
    }
    let participant: bool = round.try_get("participant")?;
    let id: Option<i64> = sqlx::query_scalar(
        "INSERT INTO content_reports (source, match_id, round_seat, guild_id, channel_id, \
                author_discord, reporter_discord, reporter_role, category, note, evidence) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) \
         ON CONFLICT (reporter_discord, match_id, round_seat) DO NOTHING RETURNING id",
    )
    .bind(GAME)
    .bind(round.try_get::<Uuid, _>("id")?)
    .bind(round.try_get::<i32, _>("author_seat")?)
    .bind(round.try_get::<i64, _>("guild_id")?)
    .bind(channel)
    .bind(author)
    .bind(reporter)
    .bind(if participant {
        "PARTICIPANT"
    } else {
        "SPECTATOR"
    })
    .bind(category.code())
    .bind(note)
    .bind(round.try_get::<Vec<String>, _>("statements")?)
    .fetch_optional(&mut *tx)
    .await?;
    let id = id.ok_or(ReportError::Duplicate)?;
    tx.commit().await?;
    Ok(id)
}

fn read(row: &sqlx::postgres::PgRow) -> Result<ContentReport, ReportError> {
    Ok(ContentReport {
        id: row.try_get("id")?,
        match_id: row.try_get("match_id")?,
        channel: unid(row.try_get("channel_id")?)?,
        author: unid(row.try_get("author_discord")?)?,
        reporter: unid(row.try_get("reporter_discord")?)?,
        reporter_role: row.try_get("reporter_role")?,
        category: row.try_get("category")?,
        note: row.try_get("note")?,
        evidence: row.try_get("evidence")?,
        status: row.try_get("status")?,
        held: row.try_get("held")?,
    })
}

macro_rules! cols {
    () => {
        "id, match_id, channel_id, author_discord, reporter_discord, reporter_role, category, \
         note, evidence, status, held"
    };
}

/// Open reports, oldest first.
pub async fn reports_open_v1(pool: &PgPool, limit: i64) -> Result<Vec<ContentReport>, ReportError> {
    sqlx::query(concat!(
        "SELECT ",
        cols!(),
        " FROM content_reports WHERE status = 'OPEN' ORDER BY created_at, id LIMIT $1"
    ))
    .bind(limit.clamp(1, 25))
    .fetch_all(pool)
    .await?
    .iter()
    .map(read)
    .collect()
}

pub async fn report_get_v1(pool: &PgPool, id: i64) -> Result<ContentReport, ReportError> {
    let row = sqlx::query(concat!(
        "SELECT ",
        cols!(),
        " FROM content_reports WHERE id = $1"
    ))
    .bind(id)
    .fetch_optional(pool)
    .await?
    .ok_or(ReportError::NotFound)?;
    read(&row)
}

/// A human closes a report. This never sanctions anyone by itself.
pub async fn report_close_v1(
    pool: &PgPool,
    operator: u64,
    id: i64,
    outcome: ReportOutcome,
) -> Result<ContentReport, ReportError> {
    let operator = id_of(operator)?;
    let row = sqlx::query(concat!(
        "UPDATE content_reports SET status = $2, closed_at = clock_timestamp(), closed_by = $3, \
                retain_until = clock_timestamp() + interval '30 days' \
          WHERE id = $1 AND status = 'OPEN' RETURNING ",
        cols!()
    ))
    .bind(id)
    .bind(outcome.code())
    .bind(operator)
    .fetch_optional(pool)
    .await?;
    match row {
        Some(row) => read(&row),
        None => {
            report_get_v1(pool, id).await?;
            Err(ReportError::Closed)
        }
    }
}

/// Sets or clears the appeal/legal hold that keeps the evidence past the retention window.
pub async fn report_hold_v1(
    pool: &PgPool,
    id: i64,
    held: bool,
) -> Result<ContentReport, ReportError> {
    let row = sqlx::query(concat!(
        "UPDATE content_reports SET held = $2 WHERE id = $1 RETURNING ",
        cols!()
    ))
    .bind(id)
    .bind(held)
    .fetch_optional(pool)
    .await?
    .ok_or(ReportError::NotFound)?;
    read(&row)
}

/// Deletes closed, unheld reports whose 30-day retention has elapsed; returns how many.
pub async fn reports_purge_v1(pool: &PgPool) -> Result<u64, ReportError> {
    Ok(sqlx::query(
        "DELETE FROM content_reports \
          WHERE status <> 'OPEN' AND NOT held AND retain_until <= clock_timestamp()",
    )
    .execute(pool)
    .await?
    .rows_affected())
}
