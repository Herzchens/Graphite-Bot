//! Graphite Clan creation and membership lifecycle (Spec §59).
//!
//! Every change is one request-keyed operation serialized on the clan row. Weekly contribution is
//! derived from manual Activity EXP earned since the later of the week start and joining, so leaving
//! or being kicked removes it. Chat adds a third of its Account EXP. Name/tag charsets and invitation handling are PROPOSED.

use blake3::Hasher;
use graphite_core::OperationId;
use graphite_economy::{
    WalletSpendError, WalletSpendRequest, apply_wallet_spend, lock_new_wallet_spend_context,
    spendable_money,
};
use graphite_progression::{
    ActivityXpError, ActivityXpMutationKind, ActivityXpMutationRequest, account_level,
    apply_activity_xp_mutation,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{PgPool, Postgres, Row, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::request_operation::{
    RequestOperationError, RequestResolution, finalize_request_operation, lock_request_operation,
};
use crate::{
    CLAN_CREATE_ACTIVITY_EXP, CLAN_CREATE_MIN_ACCOUNT_LEVEL, CLAN_CREATE_MONEY, CLAN_MAX_MEMBERS,
    CLAN_MEMBER_COOLDOWN_HOURS, ClanPolicyError, clan_level_for_progress,
};

const POLICY_VERSION: i32 = 1;

#[derive(Debug, Error)]
pub enum ClanError {
    #[error("that player needs a registered, active account")]
    PlayerUnavailable,
    #[error("you are not in a clan")]
    NotInClan,
    #[error("already in a clan")]
    AlreadyInClan,
    #[error("no clan with that tag exists")]
    ClanNotFound,
    #[error("tags are 2-5 letters or digits; names are 3-32 letters, digits or spaces")]
    InvalidName,
    #[error("that clan name or tag is taken")]
    NameTaken,
    #[error("creating a clan requires Account Level {CLAN_CREATE_MIN_ACCOUNT_LEVEL}")]
    LevelTooLow,
    #[error("you need {required} {resource} for that")]
    Insufficient {
        resource: &'static str,
        required: i64,
    },
    #[error("you left a clan recently; wait before joining or creating another")]
    Cooldown,
    #[error("the clan was renamed recently; wait before renaming again")]
    RenameCooldown,
    #[error("pick an unfinished quest from 1 to 5")]
    QuestNotRerollable,
    #[error("a reroll vote is already open")]
    VoteAlreadyOpen,
    #[error("there is no open reroll vote")]
    NoOpenVote,
    #[error("you are not an eligible voter or already voted")]
    NotAVoter,
    #[error("nobody has contributed this week, so there are no voters")]
    NoVoters,
    #[error("the Owner cannot cover that reroll with Weekly Clan XP")]
    RerollUnaffordable,
    #[error("the free reroll is still unused; propose it normally")]
    EscalationNotNeeded,
    #[error("that clan is full")]
    Full,
    #[error("your role does not allow that")]
    NotAllowed,
    #[error("that player is not a member of your clan")]
    NotAMember,
    #[error("that clan is invite-only and you have no invitation")]
    InviteRequired,
    #[error("there is no pending application from that player")]
    NoApplication,
    #[error("the owner must transfer ownership or disband before leaving")]
    OwnerCannotLeave,
    #[error("clan management is frozen while the owner account is not active")]
    ManagementFrozen,
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error(transparent)]
    Operation(#[from] RequestOperationError),
    #[error(transparent)]
    Wallet(#[from] WalletSpendError),
    #[error(transparent)]
    Crate(#[from] crate::MobChestError),
    #[error(transparent)]
    Goods(#[from] graphite_items::StackDeliveryMutationError),
    #[error(transparent)]
    ActivityXp(#[from] ActivityXpError),
    #[error(transparent)]
    Policy(#[from] ClanPolicyError),
    #[error("serialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("database error: {0}")]
    Database(Box<sqlx::Error>),
}

impl From<sqlx::Error> for ClanError {
    fn from(value: sqlx::Error) -> Self {
        Self::Database(Box::new(value))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClanJoinMode {
    Open,
    Application,
    InviteOnly,
}

impl ClanJoinMode {
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Open => "OPEN",
            Self::Application => "APPLICATION",
            Self::InviteOnly => "INVITE_ONLY",
        }
    }
}

/// Targets are Discord user ids.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ClanAction {
    Create {
        tag: String,
        name: String,
    },
    /// Joins, accepts an invitation, or files an application depending on the clan mode.
    Join {
        tag: String,
    },
    Invite(u64),
    Approve(u64),
    Kick(u64),
    SetOfficer(u64, bool),
    Transfer(u64),
    SetMode(ClanJoinMode),
    Rename {
        tag: String,
        name: String,
    },
    Leave,
    Disband,
    /// Quest number 1-5; `escalate` pays the Owner surcharge instead of voting.
    Reroll {
        number: u8,
        escalate: bool,
    },
    Vote(bool),
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ClanReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub clan_id: Uuid,
    /// True when a join only filed an application, or a reroll vote is still open.
    pub pending: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClanMemberView {
    pub discord_user_id: u64,
    pub role: String,
    pub weekly_xp: i64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClanView {
    pub tag: String,
    pub name: String,
    pub join_mode: String,
    pub level: u8,
    pub progress_xp: i64,
    pub weekly_xp: i64,
    /// Highest contributors first.
    pub members: Vec<ClanMemberView>,
    /// This week's quests; completed rewards are included in `weekly_xp`.
    pub quests: Vec<ClanQuestView>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClanQuestView {
    pub template: String,
    pub goal: i64,
    pub progress: i64,
    pub reward_xp: i64,
}

struct Membership {
    clan_id: Uuid,
    role: String,
}

fn snowflake(id: u64) -> Result<i64, ClanError> {
    i64::try_from(id).map_err(|_| ClanError::SnowflakeOutOfRange)
}

async fn player_of(
    tx: &mut Transaction<'_, Postgres>,
    discord_user_id: u64,
) -> Result<Uuid, ClanError> {
    sqlx::query_scalar("SELECT id FROM players WHERE discord_user_id = $1 AND status = 'ACTIVE'")
        .bind(snowflake(discord_user_id)?)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(ClanError::PlayerUnavailable)
}

async fn membership(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
) -> Result<Option<Membership>, ClanError> {
    let row: Option<(Uuid, String)> =
        sqlx::query_as("SELECT clan_id, role FROM clan_members WHERE player_id = $1")
            .bind(player_id)
            .fetch_optional(&mut **tx)
            .await?;
    Ok(row.map(|(clan_id, role)| Membership { clan_id, role }))
}

/// Locks the clan row; every membership change of a clan goes through it.
async fn lock_clan(tx: &mut Transaction<'_, Postgres>, clan_id: Uuid) -> Result<String, ClanError> {
    sqlx::query_scalar(
        "SELECT join_mode FROM clans WHERE id = $1 AND disbanded_at IS NULL FOR UPDATE",
    )
    .bind(clan_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(ClanError::ClanNotFound)
}

/// Locks the actor's clan and re-reads the membership under that lock.
async fn lock_own_clan(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
) -> Result<Membership, ClanError> {
    let clan_id = membership(tx, player_id)
        .await?
        .ok_or(ClanError::NotInClan)?
        .clan_id;
    lock_clan(tx, clan_id).await?;
    membership(tx, player_id)
        .await?
        .filter(|member| member.clan_id == clan_id)
        .ok_or(ClanError::NotInClan)
}

async fn require_active_owner(
    tx: &mut Transaction<'_, Postgres>,
    clan_id: Uuid,
) -> Result<(), ClanError> {
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM clan_members m JOIN players p ON p.id = m.player_id \
          WHERE m.clan_id = $1 AND m.role = 'OWNER' AND p.status = 'ACTIVE')",
    )
    .bind(clan_id)
    .fetch_one(&mut **tx)
    .await?;
    if active {
        Ok(())
    } else {
        Err(ClanError::ManagementFrozen)
    }
}

async fn require_not_cooling_down(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
) -> Result<(), ClanError> {
    let cooling: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM clan_cooldowns WHERE player_id = $1 AND until > clock_timestamp())",
    )
    .bind(player_id)
    .fetch_one(&mut **tx)
    .await?;
    if cooling {
        Err(ClanError::Cooldown)
    } else {
        Ok(())
    }
}

async fn start_cooldown(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
) -> Result<(), ClanError> {
    sqlx::query(
        "INSERT INTO clan_cooldowns (player_id, until) \
         VALUES ($1, clock_timestamp() + make_interval(hours => $2)) \
         ON CONFLICT (player_id) DO UPDATE SET until = EXCLUDED.until",
    )
    .bind(player_id)
    .bind(i32::try_from(CLAN_MEMBER_COOLDOWN_HOURS).unwrap_or(48))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn add_member(
    tx: &mut Transaction<'_, Postgres>,
    clan_id: Uuid,
    player_id: Uuid,
) -> Result<(), ClanError> {
    let members: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM clan_members WHERE clan_id = $1")
        .bind(clan_id)
        .fetch_one(&mut **tx)
        .await?;
    if members >= i64::from(CLAN_MAX_MEMBERS) {
        return Err(ClanError::Full);
    }
    let inserted = sqlx::query(
        "INSERT INTO clan_members (player_id, clan_id, role) VALUES ($1, $2, 'MEMBER') \
         ON CONFLICT (player_id) DO NOTHING",
    )
    .bind(player_id)
    .bind(clan_id)
    .execute(&mut **tx)
    .await?;
    if inserted.rows_affected() != 1 {
        return Err(ClanError::AlreadyInClan);
    }
    sqlx::query("DELETE FROM clan_requests WHERE player_id = $1")
        .bind(player_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn put_request(
    tx: &mut Transaction<'_, Postgres>,
    clan_id: Uuid,
    player_id: Uuid,
    kind: &str,
) -> Result<(), ClanError> {
    sqlx::query(
        "INSERT INTO clan_requests (clan_id, player_id, kind) VALUES ($1, $2, $3) \
         ON CONFLICT (clan_id, player_id) DO UPDATE SET kind = EXCLUDED.kind",
    )
    .bind(clan_id)
    .bind(player_id)
    .bind(kind)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn has_request(
    tx: &mut Transaction<'_, Postgres>,
    clan_id: Uuid,
    player_id: Uuid,
    kind: &str,
) -> Result<bool, ClanError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM clan_requests WHERE clan_id = $1 AND player_id = $2 AND kind = $3)",
    )
    .bind(clan_id)
    .bind(player_id)
    .bind(kind)
    .fetch_one(&mut **tx)
    .await?)
}

fn valid_names(tag: &str, name: &str) -> bool {
    (2..=5).contains(&tag.len())
        && tag.bytes().all(|byte| byte.is_ascii_alphanumeric())
        && (3..=32).contains(&name.len())
        && name.trim() == name
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b' ')
}

/// PROPOSED rename values: the spec requires a fee, a cooldown and an old-name reservation.
pub const CLAN_RENAME_MONEY: i64 = 100_000;
const CLAN_RENAME_COOLDOWN_DAYS: i32 = 30;
const CLAN_NAME_RESERVATION_DAYS: i32 = 30;

/// Serializes every Tag/name claim, then rejects one held or reserved by another clan.
async fn claim_names(
    tx: &mut Transaction<'_, Postgres>,
    clan_id: Uuid,
    tag: &str,
    name: &str,
) -> Result<(), ClanError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('graphite.clan.names'))")
        .execute(&mut **tx)
        .await?;
    let taken: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM clans WHERE id <> $1 AND disbanded_at IS NULL \
                         AND (lower(tag) = lower($2) OR lower(name) = lower($3))) \
             OR EXISTS(SELECT 1 FROM clan_name_reservations WHERE clan_id <> $1 \
                         AND renamed_at > clock_timestamp() - make_interval(days => $4) \
                         AND (lower(tag) = lower($2) OR lower(name) = lower($3)))",
    )
    .bind(clan_id)
    .bind(tag)
    .bind(name)
    .bind(CLAN_NAME_RESERVATION_DAYS)
    .fetch_one(&mut **tx)
    .await?;
    if taken {
        Err(ClanError::NameTaken)
    } else {
        Ok(())
    }
}

async fn rename(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    player_id: Uuid,
    tag: &str,
    name: &str,
) -> Result<Uuid, ClanError> {
    if !valid_names(tag, name) {
        return Err(ClanError::InvalidName);
    }
    // Lock order: balance, then clan.
    let wallet = lock_new_wallet_spend_context(tx, operation_id, player_id)
        .await?
        .wallet;
    let me = lock_own_clan(tx, player_id).await?;
    if me.role != "OWNER" {
        return Err(ClanError::NotAllowed);
    }
    let cooling: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM clan_name_reservations WHERE clan_id = $1 \
            AND renamed_at > clock_timestamp() - make_interval(days => $2))",
    )
    .bind(me.clan_id)
    .bind(CLAN_RENAME_COOLDOWN_DAYS)
    .fetch_one(&mut **tx)
    .await?;
    if cooling {
        return Err(ClanError::RenameCooldown);
    }
    claim_names(tx, me.clan_id, tag, name).await?;
    if wallet < CLAN_RENAME_MONEY && spendable_money(tx, player_id).await? < CLAN_RENAME_MONEY {
        return Err(ClanError::Insufficient {
            resource: "Money in your Wallet",
            required: CLAN_RENAME_MONEY,
        });
    }
    sqlx::query(
        "INSERT INTO clan_name_reservations (clan_id, tag, name) \
         SELECT id, tag, name FROM clans WHERE id = $1",
    )
    .bind(me.clan_id)
    .execute(&mut **tx)
    .await?;
    sqlx::query("UPDATE clans SET tag = $2, name = $3 WHERE id = $1")
        .bind(me.clan_id)
        .bind(tag)
        .bind(name)
        .execute(&mut **tx)
        .await?;
    apply_wallet_spend(
        tx,
        &WalletSpendRequest {
            operation_id,
            player_id,
            amount: CLAN_RENAME_MONEY,
            source: "CLAN_RENAME".to_owned(),
            provenance: json!({"clan_id": me.clan_id}),
        },
    )
    .await?;
    Ok(me.clan_id)
}

async fn create(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    player_id: Uuid,
    tag: &str,
    name: &str,
) -> Result<Uuid, ClanError> {
    if !valid_names(tag, name) {
        return Err(ClanError::InvalidName);
    }
    // Lock order: balance, then progression.
    let wallet = lock_new_wallet_spend_context(tx, operation_id, player_id)
        .await?
        .wallet;
    let (account_xp, activity_xp): (i64, i64) = sqlx::query_as(
        "SELECT account_xp, activity_xp_points FROM player_progression WHERE player_id = $1 FOR UPDATE",
    )
    .bind(player_id)
    .fetch_one(&mut **tx)
    .await?;
    if membership(tx, player_id).await?.is_some() {
        return Err(ClanError::AlreadyInClan);
    }
    require_not_cooling_down(tx, player_id).await?;
    if account_level(account_xp).map_err(|_| ClanError::LevelTooLow)?
        < CLAN_CREATE_MIN_ACCOUNT_LEVEL
    {
        return Err(ClanError::LevelTooLow);
    }
    if wallet < CLAN_CREATE_MONEY && spendable_money(tx, player_id).await? < CLAN_CREATE_MONEY {
        return Err(ClanError::Insufficient {
            resource: "Money in your Wallet",
            required: CLAN_CREATE_MONEY,
        });
    }
    if activity_xp < CLAN_CREATE_ACTIVITY_EXP {
        return Err(ClanError::Insufficient {
            resource: "Activity EXP",
            required: CLAN_CREATE_ACTIVITY_EXP,
        });
    }
    let clan_id = OperationId::new().as_uuid();
    claim_names(tx, clan_id, tag, name).await?;
    let inserted =
        sqlx::query("INSERT INTO clans (id, tag, name) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING")
            .bind(clan_id)
            .bind(tag)
            .bind(name)
            .execute(&mut **tx)
            .await?;
    if inserted.rows_affected() != 1 {
        return Err(ClanError::NameTaken);
    }
    sqlx::query("INSERT INTO clan_members (player_id, clan_id, role) VALUES ($1, $2, 'OWNER')")
        .bind(player_id)
        .bind(clan_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM clan_requests WHERE player_id = $1")
        .bind(player_id)
        .execute(&mut **tx)
        .await?;
    apply_wallet_spend(
        tx,
        &WalletSpendRequest {
            operation_id,
            player_id,
            amount: CLAN_CREATE_MONEY,
            source: "CLAN_CREATE".to_owned(),
            provenance: json!({"clan_id": clan_id}),
        },
    )
    .await?;
    apply_activity_xp_mutation(
        tx,
        &ActivityXpMutationRequest {
            operation_id,
            player_id,
            mutation_key: "clan:create".to_owned(),
            kind: ActivityXpMutationKind::Spend,
            amount: CLAN_CREATE_ACTIVITY_EXP,
            source: "CLAN_CREATE".to_owned(),
            provenance: json!({"clan_id": clan_id}),
        },
    )
    .await?;
    Ok(clan_id)
}

/// Returns `(clan_id, pending_application)`.
async fn apply_action(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    player_id: Uuid,
    action: &ClanAction,
) -> Result<(Uuid, bool), ClanError> {
    match action {
        ClanAction::Create { tag, name } => {
            Ok((create(tx, operation_id, player_id, tag, name).await?, false))
        }
        ClanAction::Join { tag } => {
            let clan_id: Uuid = sqlx::query_scalar(
                "SELECT id FROM clans WHERE lower(tag) = lower($1) AND disbanded_at IS NULL",
            )
            .bind(tag)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(ClanError::ClanNotFound)?;
            let mode = lock_clan(tx, clan_id).await?;
            if membership(tx, player_id).await?.is_some() {
                return Err(ClanError::AlreadyInClan);
            }
            require_not_cooling_down(tx, player_id).await?;
            require_active_owner(tx, clan_id).await?;
            if mode == "OPEN" || has_request(tx, clan_id, player_id, "INVITE").await? {
                add_member(tx, clan_id, player_id).await?;
                Ok((clan_id, false))
            } else if mode == "APPLICATION" {
                put_request(tx, clan_id, player_id, "APPLICATION").await?;
                Ok((clan_id, true))
            } else {
                Err(ClanError::InviteRequired)
            }
        }
        ClanAction::Invite(target) | ClanAction::Approve(target) => {
            let target_id = player_of(tx, *target).await?;
            let me = lock_own_clan(tx, player_id).await?;
            require_active_owner(tx, me.clan_id).await?;
            if me.role == "MEMBER" {
                return Err(ClanError::NotAllowed);
            }
            if membership(tx, target_id).await?.is_some() {
                return Err(ClanError::AlreadyInClan);
            }
            if matches!(action, ClanAction::Invite(_)) {
                put_request(tx, me.clan_id, target_id, "INVITE").await?;
                Ok((me.clan_id, true))
            } else {
                if !has_request(tx, me.clan_id, target_id, "APPLICATION").await? {
                    return Err(ClanError::NoApplication);
                }
                require_not_cooling_down(tx, target_id).await?;
                add_member(tx, me.clan_id, target_id).await?;
                Ok((me.clan_id, false))
            }
        }
        ClanAction::Kick(target)
        | ClanAction::SetOfficer(target, _)
        | ClanAction::Transfer(target) => {
            // Kicked or demoted players may be inactive accounts.
            let target_id: Uuid =
                sqlx::query_scalar("SELECT id FROM players WHERE discord_user_id = $1")
                    .bind(snowflake(*target)?)
                    .fetch_optional(&mut **tx)
                    .await?
                    .ok_or(ClanError::NotAMember)?;
            let me = lock_own_clan(tx, player_id).await?;
            require_active_owner(tx, me.clan_id).await?;
            if me.role != "OWNER" || target_id == player_id {
                return Err(ClanError::NotAllowed);
            }
            membership(tx, target_id)
                .await?
                .filter(|member| member.clan_id == me.clan_id)
                .ok_or(ClanError::NotAMember)?;
            match action {
                ClanAction::Kick(_) => {
                    sqlx::query("DELETE FROM clan_members WHERE player_id = $1")
                        .bind(target_id)
                        .execute(&mut **tx)
                        .await?;
                }
                ClanAction::SetOfficer(_, officer) => {
                    set_role(tx, target_id, if *officer { "OFFICER" } else { "MEMBER" }).await?;
                }
                _ => {
                    player_of(tx, *target).await?;
                    set_role(tx, player_id, "MEMBER").await?;
                    set_role(tx, target_id, "OWNER").await?;
                }
            }
            Ok((me.clan_id, false))
        }
        ClanAction::Rename { tag, name } => {
            Ok((rename(tx, operation_id, player_id, tag, name).await?, false))
        }
        ClanAction::SetMode(mode) => {
            let me = lock_own_clan(tx, player_id).await?;
            if me.role != "OWNER" {
                return Err(ClanError::NotAllowed);
            }
            sqlx::query("UPDATE clans SET join_mode = $2 WHERE id = $1")
                .bind(me.clan_id)
                .bind(mode.code())
                .execute(&mut **tx)
                .await?;
            Ok((me.clan_id, false))
        }
        ClanAction::Reroll { number, escalate } => {
            let me = lock_own_clan(tx, player_id).await?;
            require_active_owner(tx, me.clan_id).await?;
            if me.role != "OWNER" {
                return Err(ClanError::NotAllowed);
            }
            let open =
                crate::clan_reroll::propose(tx, me.clan_id, player_id, *number, *escalate).await?;
            Ok((me.clan_id, open))
        }
        ClanAction::Vote(accept) => {
            let me = lock_own_clan(tx, player_id).await?;
            require_active_owner(tx, me.clan_id).await?;
            let open = crate::clan_reroll::vote(tx, me.clan_id, player_id, *accept).await?;
            Ok((me.clan_id, open))
        }
        ClanAction::Leave => {
            let me = lock_own_clan(tx, player_id).await?;
            if me.role == "OWNER" {
                return Err(ClanError::OwnerCannotLeave);
            }
            sqlx::query("DELETE FROM clan_members WHERE player_id = $1")
                .bind(player_id)
                .execute(&mut **tx)
                .await?;
            start_cooldown(tx, player_id).await?;
            Ok((me.clan_id, false))
        }
        ClanAction::Disband => {
            let me = lock_own_clan(tx, player_id).await?;
            if me.role != "OWNER" {
                return Err(ClanError::NotAllowed);
            }
            for table in ["clan_members", "clan_requests"] {
                let statement = format!("DELETE FROM {table} WHERE clan_id = $1");
                sqlx::query(sqlx::AssertSqlSafe(statement))
                    .bind(me.clan_id)
                    .execute(&mut **tx)
                    .await?;
            }
            sqlx::query("UPDATE clans SET disbanded_at = clock_timestamp() WHERE id = $1")
                .bind(me.clan_id)
                .execute(&mut **tx)
                .await?;
            start_cooldown(tx, player_id).await?;
            Ok((me.clan_id, false))
        }
    }
}

async fn set_role(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
    role: &str,
) -> Result<(), ClanError> {
    sqlx::query("UPDATE clan_members SET role = $2 WHERE player_id = $1")
        .bind(player_id)
        .bind(role)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub async fn commit_clan_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    action: &ClanAction,
) -> Result<ClanReceiptV1, ClanError> {
    let mut hasher = Hasher::new();
    hasher.update(b"graphite.operation.clan.v1\0");
    hasher.update(format!("{action:?}").as_bytes());
    let (operation_id, player_id) = match lock_request_operation::<ClanReceiptV1>(
        &mut tx,
        snowflake(discord_user_id)?,
        external_request_key,
        "CLAN",
        POLICY_VERSION,
        hasher.finalize().as_bytes(),
    )
    .await?
    {
        RequestResolution::Replay(receipt) => {
            tx.commit().await?;
            return Ok(receipt);
        }
        RequestResolution::Pending {
            operation_id,
            player_id,
        } => (operation_id, player_id),
    };
    player_of(&mut tx, discord_user_id).await?;
    let (clan_id, pending) = apply_action(&mut tx, operation_id, player_id, action).await?;
    let receipt = ClanReceiptV1 {
        operation_id,
        player_id,
        clan_id,
        pending,
    };
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "clan.updated",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

/// The caller's clan with this week's (Monday 00:00 Asia/Bangkok) derived contribution.
pub async fn load_clan(pool: &PgPool, discord_user_id: u64) -> Result<Option<ClanView>, ClanError> {
    let rows = sqlx::query(
        "SELECT c.tag, c.name, c.join_mode, c.progress_xp, p.discord_user_id, m.role, \
                (SELECT contribution FROM graphite_clan_contributions(c.id, \
                    date_trunc('week', now() AT TIME ZONE 'Asia/Bangkok') AT TIME ZONE 'Asia/Bangkok') k \
                  WHERE k.player_id = m.player_id) \
                    AS weekly_xp \
           FROM players me \
           JOIN clan_members mine ON mine.player_id = me.id \
           JOIN clans c ON c.id = mine.clan_id \
           JOIN clan_members m ON m.clan_id = c.id \
           JOIN players p ON p.id = m.player_id \
          WHERE me.discord_user_id = $1 \
          ORDER BY weekly_xp DESC, m.joined_at",
    )
    .bind(snowflake(discord_user_id)?)
    .fetch_all(pool)
    .await?;
    let Some(first) = rows.first() else {
        return Ok(None);
    };
    let members = rows
        .iter()
        .map(|row| {
            Ok(ClanMemberView {
                discord_user_id: u64::try_from(row.try_get::<i64, _>("discord_user_id")?)
                    .map_err(|_| ClanError::SnowflakeOutOfRange)?,
                role: row.try_get("role")?,
                weekly_xp: row.try_get("weekly_xp")?,
            })
        })
        .collect::<Result<Vec<_>, ClanError>>()?;
    let quests: Vec<(String, i64, i64, i64)> = sqlx::query_as(
        "SELECT q.template, q.goal, q.progress, q.reward_xp FROM players me \
           JOIN clan_members mine ON mine.player_id = me.id \
          CROSS JOIN LATERAL graphite_clan_quests(mine.clan_id, \
                date_trunc('week', now() AT TIME ZONE 'Asia/Bangkok') AT TIME ZONE 'Asia/Bangkok') q \
          WHERE me.discord_user_id = $1 ORDER BY q.slot",
    )
    .bind(snowflake(discord_user_id)?)
    .fetch_all(pool)
    .await?;
    let quests: Vec<ClanQuestView> = quests
        .into_iter()
        .map(|(template, goal, progress, reward_xp)| ClanQuestView {
            template,
            goal,
            progress: progress.min(goal),
            reward_xp,
        })
        .collect();
    let quest_xp: i64 = quests
        .iter()
        .filter(|quest| quest.progress >= quest.goal)
        .map(|quest| quest.reward_xp)
        .sum();
    Ok(Some(ClanView {
        tag: first.try_get("tag")?,
        name: first.try_get("name")?,
        join_mode: first.try_get("join_mode")?,
        level: clan_level_for_progress(first.try_get("progress_xp")?),
        progress_xp: first.try_get("progress_xp")?,
        weekly_xp: members.iter().map(|member| member.weekly_xp).sum::<i64>() + quest_xp,
        members,
        quests,
    }))
}
