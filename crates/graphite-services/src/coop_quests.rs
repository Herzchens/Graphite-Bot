//! Co-op contracts, the global weekly objective and the server weekly quest (Spec §53.1, §77.8).
//!
//! All three count committed manual actions; Automation never contributes. Contract durations, the
//! unit adapter, the world event and every server quest number are PROPOSED
//! (`docs/PLAN_DEVIATIONS.md`).

use blake3::Hasher;
use graphite_core::OperationId;
use graphite_progression::lock_account_xp_settlement_context;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{PgPool, Postgres, Row, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::quest_board::{QuestPayout, difficulty_code, difficulty_for, pay_quest_reward};
use crate::request_operation::{
    RequestOperationError, RequestResolution, finalize_request_operation, lock_request_operation,
};
use crate::{
    COOP_MAX_CLAIMS_PER_DAY, COOP_MAX_PARTY, COOP_MIN_PARTY, QuestBoard, QuestBoardError,
    QuestDifficulty, QuestPolicyError, QuestReward, coop_goal, coop_member_reward_component,
    coop_total_reward, quest_base_reward,
};

const TEMPLATES: [&str; 4] = [
    "FISH_CASTS",
    "MINE_EXPEDITIONS",
    "MINE_BLOCKS",
    "KILL_MONSTERS",
];
pub const GUILD_QUEST_GOAL: i64 = 500;
pub const GUILD_QUEST_MIN_MEMBERS: i64 = 3;
pub const GUILD_QUEST_MIN_ACTIONS: i64 = 25;

#[derive(Debug, Error)]
pub enum CoopError {
    #[error("your account does not exist")]
    PlayerNotFound,
    #[error("your account is not active")]
    NotActive,
    #[error("pick contract 1, 2 or 3")]
    InvalidSlot,
    #[error("no open party has that code")]
    NoParty,
    #[error("that party is full")]
    PartyFull,
    #[error("you are already in a party")]
    AlreadyInParty,
    #[error("you are not in a party")]
    NotInParty,
    #[error("the contract has started, so its roster is locked")]
    Started,
    #[error("only the party's creator can start it")]
    NotOwner,
    #[error("a contract needs at least {COOP_MIN_PARTY} people")]
    TooFewMembers,
    #[error("you have no finished contract to claim")]
    NothingToClaim,
    #[error("you can claim {COOP_MAX_CLAIMS_PER_DAY} contracts a day")]
    ClaimLimit,
    #[error("the server has not finished this week's quest")]
    GuildQuestUnfinished,
    #[error("you need {GUILD_QUEST_MIN_ACTIONS} actions in this server this week")]
    GuildShareTooSmall,
    #[error("you already claimed a server quest this week")]
    GuildQuestClaimed,
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error("a stored contract is invalid")]
    InvalidStoredContract,
    #[error(transparent)]
    Policy(#[from] QuestPolicyError),
    #[error(transparent)]
    Reward(#[from] QuestBoardError),
    #[error(transparent)]
    Settlement(#[from] graphite_progression::AccountXpSettlementError),
    #[error(transparent)]
    Operation(#[from] RequestOperationError),
    #[error("serialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("database error: {0}")]
    Database(Box<sqlx::Error>),
}

impl From<sqlx::Error> for CoopError {
    fn from(value: sqlx::Error) -> Self {
        Self::Database(Box::new(value))
    }
}

/// One of today's three contracts, the same for everyone.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CoopOffer {
    pub template: &'static str,
    pub difficulty: &'static str,
    /// For a party of two.
    pub goal: i64,
    pub reward: QuestReward,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CoopMember {
    pub discord_user_id: u64,
    pub units: i64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CoopParty {
    pub code: String,
    pub public: bool,
    pub template: String,
    pub difficulty: String,
    /// `None` until the party starts.
    pub goal: Option<i64>,
    pub ends_at_unix: Option<i64>,
    /// The creator first.
    pub members: Vec<CoopMember>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CoopView {
    pub offers: Vec<CoopOffer>,
    pub party: Option<CoopParty>,
    pub claimable: i64,
    pub claimed_today: i64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum CoopAction {
    /// Opens a party for today's contract `slot`; a public one can be found through the queue.
    Create {
        slot: u8,
        public: bool,
    },
    /// Joins the oldest public party for the contract, or opens one.
    Queue {
        slot: u8,
    },
    Join {
        code: String,
    },
    Start,
    Leave,
    /// Claims the oldest finished contract. Without the minimum share it pays nothing.
    Claim,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CoopReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    /// The party's invite code.
    pub code: String,
    pub members: i64,
    pub started: bool,
    pub money: i64,
    pub activity_xp: i64,
    pub account_xp: i64,
    pub wallet_after: Option<i64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GlobalObjective {
    pub progress: i64,
    pub target: i64,
    pub completed: bool,
    pub ends_at_unix: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GuildQuest {
    pub progress: i64,
    pub members: i64,
    pub yours: i64,
    pub claimed: bool,
    pub ends_at_unix: i64,
}

impl GuildQuest {
    #[must_use]
    pub const fn finished(&self) -> bool {
        self.progress >= GUILD_QUEST_GOAL && self.members >= GUILD_QUEST_MIN_MEMBERS
    }
}

/// Adapter v1: how many contract units `raw` template progress is worth, so that the four
/// objectives take about the same effort.
fn units(template: &str, raw: i64) -> i64 {
    match template {
        "MINE_BLOCKS" => raw / 3,
        "KILL_MONSTERS" => raw.saturating_mul(5),
        _ => raw,
    }
}

fn offer(day: i64, slot: u8) -> (&'static str, QuestDifficulty) {
    let mut hasher = Hasher::new_derive_key("graphite.coop-board.v1");
    hasher.update(&day.to_be_bytes());
    let seed = *hasher.finalize().as_bytes();
    let template = TEMPLATES[(usize::from(seed[0]) + usize::from(slot)) % TEMPLATES.len()];
    (template, difficulty_for(seed[1 + usize::from(slot)]))
}

fn difficulty(code: &str) -> Result<QuestDifficulty, CoopError> {
    [
        QuestDifficulty::Easy,
        QuestDifficulty::Normal,
        QuestDifficulty::Hard,
        QuestDifficulty::Rare,
    ]
    .into_iter()
    .find(|difficulty| difficulty_code(*difficulty) == code)
    .ok_or(CoopError::InvalidStoredContract)
}

/// Midnight today in Asia/Bangkok, as epoch seconds.
async fn today(tx: &mut Transaction<'_, Postgres>) -> Result<i64, CoopError> {
    Ok(sqlx::query_scalar(
        "SELECT EXTRACT(EPOCH FROM date_trunc('day', now() AT TIME ZONE 'Asia/Bangkok') \
         AT TIME ZONE 'Asia/Bangkok')::BIGINT",
    )
    .fetch_one(&mut **tx)
    .await?)
}

/// The player's live contract, brought up to date: a party that never started ends with its day, and
/// a started one completes at its goal or closes at its deadline. Locks the contract.
async fn refresh(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
) -> Result<Option<Uuid>, CoopError> {
    let Some(row) = sqlx::query(
        "SELECT c.id, c.state, c.template, c.goal, c.day_start < to_timestamp($2) AS old_day, \
                c.ends_at <= now() AS ended \
           FROM coop_contracts c JOIN coop_members m ON m.contract_id = c.id \
          WHERE m.player_id = $1 AND c.state IN ('FORMING', 'ACTIVE') FOR UPDATE OF c",
    )
    .bind(player_id)
    .bind(today(tx).await? as f64)
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Ok(None);
    };
    let id: Uuid = row.try_get("id")?;
    let state = if row.try_get::<String, _>("state")? == "FORMING" {
        row.try_get::<bool, _>("old_day")?.then_some("CLOSED")
    } else {
        let template: String = row.try_get("template")?;
        let members: Vec<(Uuid, i64)> = sqlx::query_as(PROGRESS)
            .bind(id)
            .fetch_all(&mut **tx)
            .await?;
        let shares: Vec<i64> = members
            .iter()
            .map(|(_, raw)| units(&template, *raw))
            .collect();
        if shares.iter().sum::<i64>() >= row.try_get::<i64, _>("goal")? {
            for ((member, _), share) in members.iter().zip(&shares) {
                sqlx::query(
                    "UPDATE coop_members SET contribution = $3 \
                      WHERE contract_id = $1 AND player_id = $2",
                )
                .bind(id)
                .bind(member)
                .bind(share)
                .execute(&mut **tx)
                .await?;
            }
            Some("COMPLETED")
        } else {
            row.try_get::<bool, _>("ended")?.then_some("CLOSED")
        }
    };
    let Some(state) = state else {
        return Ok(Some(id));
    };
    sqlx::query("UPDATE coop_contracts SET state = $2 WHERE id = $1")
        .bind(id)
        .bind(state)
        .execute(&mut **tx)
        .await?;
    Ok(None)
}

const PROGRESS: &str = "SELECT m.player_id, CASE WHEN c.started_at IS NULL THEN 0 ELSE \
        graphite_quest_progress(m.player_id, c.template, c.started_at, c.ends_at) END \
   FROM coop_members m JOIN coop_contracts c ON c.id = m.contract_id \
  WHERE c.id = $1 ORDER BY m.player_id <> c.owner_id, m.joined_at";

pub async fn load_coop_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
) -> Result<CoopView, CoopError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| CoopError::SnowflakeOutOfRange)?;
    let player_id: Uuid = sqlx::query_scalar(
        "SELECT id FROM players WHERE discord_user_id = $1 AND status <> 'DELETED'",
    )
    .bind(actor)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(CoopError::PlayerNotFound)?;
    let day = today(&mut tx).await?;
    let offers = (0..3)
        .map(|slot| {
            let (template, difficulty) = offer(day, slot);
            Ok(CoopOffer {
                template,
                difficulty: difficulty_code(difficulty),
                goal: coop_goal(difficulty, COOP_MIN_PARTY)?,
                reward: coop_total_reward(difficulty, COOP_MIN_PARTY)?,
            })
        })
        .collect::<Result<_, CoopError>>()?;
    let party = match refresh(&mut tx, player_id).await? {
        None => None,
        Some(id) => {
            let row = sqlx::query(
                "SELECT code, is_public, template, difficulty, goal, \
                        EXTRACT(EPOCH FROM ends_at)::BIGINT AS ends_at \
                   FROM coop_contracts WHERE id = $1",
            )
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
            let template: String = row.try_get("template")?;
            let progress: Vec<(Uuid, i64)> = sqlx::query_as(PROGRESS)
                .bind(id)
                .fetch_all(&mut *tx)
                .await?;
            let mut members = Vec::with_capacity(progress.len());
            for (member, raw) in progress {
                let discord: i64 =
                    sqlx::query_scalar("SELECT discord_user_id FROM players WHERE id = $1")
                        .bind(member)
                        .fetch_one(&mut *tx)
                        .await?;
                members.push(CoopMember {
                    discord_user_id: discord.unsigned_abs(),
                    units: units(&template, raw),
                });
            }
            Some(CoopParty {
                code: row.try_get("code")?,
                public: row.try_get("is_public")?,
                difficulty: row.try_get("difficulty")?,
                goal: row.try_get("goal")?,
                ends_at_unix: row.try_get("ends_at")?,
                template,
                members,
            })
        }
    };
    let (claimable, claimed_today): (i64, i64) = sqlx::query_as(
        "SELECT COUNT(*) FILTER (WHERE m.claimed_at IS NULL AND c.state = 'COMPLETED' \
                    AND m.contribution * 2 * c.party_size >= (SELECT SUM(a.contribution) \
                        FROM coop_members a WHERE a.contract_id = c.id)), \
                COUNT(*) FILTER (WHERE m.claimed_at >= to_timestamp($2)) \
           FROM coop_members m JOIN coop_contracts c ON c.id = m.contract_id WHERE m.player_id = $1",
    )
    .bind(player_id)
    .bind(day as f64)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(CoopView {
        offers,
        party,
        claimable,
        claimed_today,
    })
}

pub async fn commit_coop_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    action: &CoopAction,
) -> Result<CoopReceiptV1, CoopError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| CoopError::SnowflakeOutOfRange)?;
    let mut hasher = Hasher::new_derive_key("graphite.operation.coop.v1");
    hasher.update(&serde_json::to_vec(action)?);
    let (operation_id, player_id) = match lock_request_operation::<CoopReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        "COOP_CONTRACT",
        1,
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
    // Balance, progression and player first: this serializes everything one person does here.
    let context = lock_account_xp_settlement_context(&mut tx, operation_id, player_id).await?;
    let status: String =
        sqlx::query_scalar("SELECT status FROM players WHERE id = $1 FOR NO KEY UPDATE")
            .bind(player_id)
            .fetch_one(&mut *tx)
            .await?;
    if status != "ACTIVE" {
        return Err(CoopError::NotActive);
    }
    let live = refresh(&mut tx, player_id).await?;
    let mut receipt = CoopReceiptV1 {
        operation_id,
        player_id,
        code: String::new(),
        members: 0,
        started: false,
        money: 0,
        activity_xp: 0,
        account_xp: 0,
        wallet_after: None,
    };
    let contract = match action {
        CoopAction::Claim => claim(&mut tx, &mut receipt, context.wallet).await?,
        CoopAction::Start | CoopAction::Leave => {
            let id = live.ok_or(CoopError::NotInParty)?;
            if *action == CoopAction::Start {
                start(&mut tx, id, player_id).await?;
            } else {
                leave(&mut tx, id, player_id).await?;
            }
            id
        }
        CoopAction::Create { .. } | CoopAction::Queue { .. } | CoopAction::Join { .. } => {
            if live.is_some() {
                return Err(CoopError::AlreadyInParty);
            }
            enter(&mut tx, player_id, action).await?
        }
    };
    let (code, started, members): (String, bool, i64) = sqlx::query_as(
        "SELECT c.code, c.started_at IS NOT NULL, \
                (SELECT COUNT(*) FROM coop_members m WHERE m.contract_id = c.id) \
           FROM coop_contracts c WHERE c.id = $1",
    )
    .bind(contract)
    .fetch_one(&mut *tx)
    .await?;
    (receipt.code, receipt.started, receipt.members) = (code, started, members);
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "coop.changed",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

/// Joins a party or opens one; returns its contract.
async fn enter(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
    action: &CoopAction,
) -> Result<Uuid, CoopError> {
    let day = today(tx).await?;
    let found: Option<(Uuid, i64)> = match action {
        CoopAction::Join { code } => {
            let id: Uuid = sqlx::query_scalar(
                "SELECT id FROM coop_contracts WHERE code = $1 AND state = 'FORMING' \
                    AND day_start = to_timestamp($2) FOR UPDATE",
            )
            .bind(code.trim().to_ascii_uppercase())
            .bind(day as f64)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(CoopError::NoParty)?;
            Some((id, members(tx, id).await?))
        }
        CoopAction::Queue { slot } => {
            // The oldest public party with room; one that someone else is changing is skipped.
            let id: Option<Uuid> = sqlx::query_scalar(
                "SELECT c.id FROM coop_contracts c \
                  WHERE c.state = 'FORMING' AND c.is_public AND c.slot = $1 \
                    AND c.day_start = to_timestamp($2) \
                    AND (SELECT COUNT(*) FROM coop_members m WHERE m.contract_id = c.id) < $3 \
                  ORDER BY c.created_at LIMIT 1 FOR UPDATE SKIP LOCKED",
            )
            .bind(i16::from(*slot))
            .bind(day as f64)
            .bind(i64::from(COOP_MAX_PARTY))
            .fetch_optional(&mut **tx)
            .await?;
            match id {
                Some(id) => Some((id, members(tx, id).await?)),
                None => None,
            }
        }
        _ => None,
    };
    let id = if let Some((id, members)) = found {
        if members >= i64::from(COOP_MAX_PARTY) {
            return Err(CoopError::PartyFull);
        }
        id
    } else {
        let (slot, public) = match action {
            CoopAction::Create { slot, public } => (*slot, *public),
            CoopAction::Queue { slot } => (*slot, true),
            _ => return Err(CoopError::NoParty),
        };
        if slot > 2 {
            return Err(CoopError::InvalidSlot);
        }
        let (template, difficulty) = offer(day, slot);
        let id = OperationId::new().as_uuid();
        sqlx::query(
            "INSERT INTO coop_contracts (id, code, day_start, slot, template, difficulty, \
                is_public, owner_id) VALUES ($1, $2, to_timestamp($3), $4, $5, $6, $7, $8)",
        )
        .bind(id)
        .bind(invite_code())
        .bind(day as f64)
        .bind(i16::from(slot))
        .bind(template)
        .bind(difficulty_code(difficulty))
        .bind(public)
        .bind(player_id)
        .execute(&mut **tx)
        .await?;
        id
    };
    sqlx::query("INSERT INTO coop_members (contract_id, player_id) VALUES ($1, $2)")
        .bind(id)
        .bind(player_id)
        .execute(&mut **tx)
        .await?;
    Ok(id)
}

/// Eight characters from an alphabet without look-alikes: 40 random bits.
fn invite_code() -> String {
    const ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    graphite_core::RootSeed::generate().as_bytes()[..8]
        .iter()
        .map(|byte| char::from(ALPHABET[usize::from(byte % 32)]))
        .collect()
}

async fn members(tx: &mut Transaction<'_, Postgres>, contract: Uuid) -> Result<i64, CoopError> {
    Ok(
        sqlx::query_scalar("SELECT COUNT(*) FROM coop_members WHERE contract_id = $1")
            .bind(contract)
            .fetch_one(&mut **tx)
            .await?,
    )
}

async fn start(
    tx: &mut Transaction<'_, Postgres>,
    contract: Uuid,
    player_id: Uuid,
) -> Result<(), CoopError> {
    let (owner, state, code): (Uuid, String, String) =
        sqlx::query_as("SELECT owner_id, state, difficulty FROM coop_contracts WHERE id = $1")
            .bind(contract)
            .fetch_one(&mut **tx)
            .await?;
    if state != "FORMING" {
        return Err(CoopError::Started);
    }
    if owner != player_id {
        return Err(CoopError::NotOwner);
    }
    let size =
        u8::try_from(members(tx, contract).await?).map_err(|_| CoopError::InvalidStoredContract)?;
    if size < COOP_MIN_PARTY {
        return Err(CoopError::TooFewMembers);
    }
    sqlx::query(
        "UPDATE coop_contracts SET state = 'ACTIVE', party_size = $2, goal = $3, \
                started_at = now(), ends_at = now() + INTERVAL '24 hours' WHERE id = $1",
    )
    .bind(contract)
    .bind(i16::from(size))
    .bind(coop_goal(difficulty(&code)?, size)?)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Leaves a party that has not started. The next member takes it over; an empty one closes.
async fn leave(
    tx: &mut Transaction<'_, Postgres>,
    contract: Uuid,
    player_id: Uuid,
) -> Result<(), CoopError> {
    let state: String = sqlx::query_scalar("SELECT state FROM coop_contracts WHERE id = $1")
        .bind(contract)
        .fetch_one(&mut **tx)
        .await?;
    if state != "FORMING" {
        return Err(CoopError::Started);
    }
    sqlx::query("DELETE FROM coop_members WHERE contract_id = $1 AND player_id = $2")
        .bind(contract)
        .bind(player_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "UPDATE coop_contracts c SET \
                state = CASE WHEN n.player_id IS NULL THEN 'CLOSED' ELSE c.state END, \
                owner_id = CASE WHEN c.owner_id = $2 THEN COALESCE(n.player_id, c.owner_id) \
                                ELSE c.owner_id END \
           FROM (SELECT (SELECT player_id FROM coop_members WHERE contract_id = $1 \
                          ORDER BY joined_at LIMIT 1) AS player_id) n WHERE c.id = $1",
    )
    .bind(contract)
    .bind(player_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn claim(
    tx: &mut Transaction<'_, Postgres>,
    receipt: &mut CoopReceiptV1,
    wallet: i64,
) -> Result<Uuid, CoopError> {
    let day = today(tx).await?;
    let claimed: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM coop_members WHERE player_id = $1 AND claimed_at >= to_timestamp($2)",
    )
    .bind(receipt.player_id)
    .bind(day as f64)
    .fetch_one(&mut **tx)
    .await?;
    if claimed >= i64::from(COOP_MAX_CLAIMS_PER_DAY) {
        return Err(CoopError::ClaimLimit);
    }
    let rows: Vec<(Uuid, String, i16, i64, i64)> = sqlx::query_as(
        "SELECT c.id, c.difficulty, c.party_size, m.contribution, \
                (SELECT SUM(a.contribution) FROM coop_members a WHERE a.contract_id = c.id)::BIGINT \
           FROM coop_members m JOIN coop_contracts c ON c.id = m.contract_id \
          WHERE m.player_id = $1 AND m.claimed_at IS NULL AND c.state = 'COMPLETED' \
          ORDER BY c.started_at, c.id FOR UPDATE OF m",
    )
    .bind(receipt.player_id)
    .fetch_all(&mut **tx)
    .await?;
    for (id, code, size, share, total) in rows {
        let size = u8::try_from(size).map_err(|_| CoopError::InvalidStoredContract)?;
        let budget = coop_total_reward(difficulty(&code)?, size)?;
        let part = |component| coop_member_reward_component(size, component, share, total);
        // Below the minimum share there is no reward, and the contract does not use up a claim.
        let (Some(money), Some(aexp), Some(account_xp)) = (
            part(budget.money)?,
            part(budget.aexp)?,
            part(budget.account_xp)?,
        ) else {
            continue;
        };
        let QuestPayout {
            activity_xp,
            wallet_after,
            ..
        } = pay_quest_reward(
            tx,
            receipt.operation_id,
            receipt.player_id,
            wallet,
            QuestReward {
                money,
                aexp,
                account_xp,
            },
            &json!({"coop_contract": id}),
        )
        .await?;
        sqlx::query(
            "UPDATE coop_members SET claimed_at = now(), claimed_operation_id = $3 \
              WHERE contract_id = $1 AND player_id = $2",
        )
        .bind(id)
        .bind(receipt.player_id)
        .bind(receipt.operation_id)
        .execute(&mut **tx)
        .await?;
        receipt.money = money;
        receipt.activity_xp = activity_xp;
        receipt.account_xp = account_xp;
        receipt.wallet_after = Some(wallet_after);
        return Ok(id);
    }
    Err(CoopError::NothingToClaim)
}

/// Completes started contracts that nobody is looking at, then tells people what they can claim.
pub async fn quest_ready_sweep_v1(pool: &PgPool) -> Result<(), CoopError> {
    let members: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT ON (c.id) m.player_id FROM coop_contracts c \
           JOIN coop_members m ON m.contract_id = c.id WHERE c.state = 'ACTIVE' ORDER BY c.id",
    )
    .fetch_all(pool)
    .await?;
    let mut failure = None;
    for member in members {
        // One broken contract must not stop the others.
        let done = async {
            let mut tx = pool.begin().await?;
            refresh(&mut tx, member).await?;
            Ok(tx.commit().await?)
        };
        if let Err(error) = done.await {
            failure.get_or_insert(error);
        }
    }
    // Outside the contract locks, so no player row is touched while one is held.
    sqlx::query(
        "SELECT graphite_notify(m.player_id, 'QUEST', 'COOP_COMPLETE', 'coop:' || c.id) \
           FROM coop_members m JOIN coop_contracts c ON c.id = m.contract_id \
           JOIN players p ON p.id = m.player_id AND p.status = 'ACTIVE' \
          WHERE c.state = 'COMPLETED' AND c.ends_at > now() - INTERVAL '7 days' \
            AND m.claimed_at IS NULL \
            AND m.contribution * 2 * c.party_size >= (SELECT SUM(a.contribution) \
                    FROM coop_members a WHERE a.contract_id = c.id) \
            AND NOT EXISTS (SELECT 1 FROM notifications n \
                    WHERE n.player_id = m.player_id AND n.event_key = 'coop:' || c.id)",
    )
    .execute(pool)
    .await?;
    // One notice a week, as there is one claim a week.
    sqlx::query(
        "SELECT graphite_notify(r.player_id, 'QUEST', 'GUILD_QUEST_COMPLETE', r.event_key) \
           FROM (SELECT DISTINCT g.player_id, \
                        'guild-quest:' || EXTRACT(EPOCH FROM g.week_start) AS event_key \
                   FROM guild_weekly_actions g \
                   JOIN players p ON p.id = g.player_id AND p.status = 'ACTIVE' \
                  WHERE g.week_start = graphite_week_start() AND g.actions >= $3 \
                    AND g.guild_id IN (SELECT guild_id FROM guild_weekly_actions \
                            WHERE week_start = graphite_week_start() GROUP BY guild_id \
                            HAVING SUM(actions) >= $1 AND COUNT(*) >= $2) \
                    AND NOT EXISTS (SELECT 1 FROM guild_weekly_actions c \
                            WHERE c.player_id = g.player_id AND c.week_start = g.week_start \
                              AND c.claimed_operation_id IS NOT NULL)) r \
          WHERE NOT EXISTS (SELECT 1 FROM notifications n \
                    WHERE n.player_id = r.player_id AND n.event_key = r.event_key)",
    )
    .bind(GUILD_QUEST_GOAL)
    .bind(GUILD_QUEST_MIN_MEMBERS)
    .bind(GUILD_QUEST_MIN_ACTIONS)
    .execute(pool)
    .await?;
    failure.map_or(Ok(()), Err)
}

/// Opens this week's objective and starts the world event of one that reached its target.
pub async fn global_objective_tick_v1(pool: &PgPool) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT graphite_global_objective_tick()")
        .fetch_one(pool)
        .await
}

/// `None` until the maintenance worker has opened this week's objective.
pub async fn load_global_objective_v1(
    pool: &PgPool,
) -> Result<Option<GlobalObjective>, sqlx::Error> {
    let row: Option<(i64, i64, bool, i64)> = sqlx::query_as(
        "SELECT (SELECT COALESCE(SUM(a.actions), 0)::BIGINT \
                   FROM graphite_manual_actions(g.week_start, g.week_start + INTERVAL '7 days') a), \
                g.target, g.completed_at IS NOT NULL, \
                EXTRACT(EPOCH FROM g.week_start + INTERVAL '7 days')::BIGINT \
           FROM global_objectives g WHERE g.week_start = graphite_week_start()",
    )
    .fetch_optional(pool)
    .await?;
    Ok(row.map(
        |(progress, target, completed, ends_at_unix)| GlobalObjective {
            progress,
            target,
            completed,
            ends_at_unix,
        },
    ))
}

const GUILD_QUEST: &str = "SELECT COALESCE(SUM(g.actions), 0)::BIGINT, COUNT(*), \
        COALESCE(SUM(g.actions) FILTER (WHERE p.discord_user_id = $2), 0)::BIGINT, \
        EXISTS(SELECT 1 FROM guild_weekly_actions c JOIN players q ON q.id = c.player_id \
                WHERE q.discord_user_id = $2 AND c.week_start = graphite_week_start() \
                  AND c.claimed_operation_id IS NOT NULL), \
        EXTRACT(EPOCH FROM graphite_week_start() + INTERVAL '7 days')::BIGINT \
   FROM guild_weekly_actions g JOIN players p ON p.id = g.player_id \
  WHERE g.guild_id = $1 AND g.week_start = graphite_week_start()";

fn guild_quest(
    (progress, members, yours, claimed, ends_at_unix): (i64, i64, i64, bool, i64),
) -> GuildQuest {
    GuildQuest {
        progress,
        members,
        yours,
        claimed,
        ends_at_unix,
    }
}

pub async fn load_guild_quest_v1(
    pool: &PgPool,
    guild_id: u64,
    discord_user_id: u64,
) -> Result<GuildQuest, CoopError> {
    let id = |value: u64| i64::try_from(value).map_err(|_| CoopError::SnowflakeOutOfRange);
    Ok(guild_quest(
        sqlx::query_as(GUILD_QUEST)
            .bind(id(guild_id)?)
            .bind(id(discord_user_id)?)
            .fetch_one(pool)
            .await?,
    ))
}

/// Pays the caller's reward for this week's finished server quest, once per person and week.
pub async fn commit_guild_quest_claim_v1(
    mut tx: Transaction<'_, Postgres>,
    guild_id: u64,
    discord_user_id: u64,
    external_request_key: &str,
) -> Result<CoopReceiptV1, CoopError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| CoopError::SnowflakeOutOfRange)?;
    let guild = i64::try_from(guild_id).map_err(|_| CoopError::SnowflakeOutOfRange)?;
    let mut hasher = Hasher::new_derive_key("graphite.operation.guild-quest-claim.v1");
    hasher.update(&guild.to_be_bytes());
    let (operation_id, player_id) = match lock_request_operation::<CoopReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        "GUILD_QUEST_CLAIM",
        1,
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
    let context = lock_account_xp_settlement_context(&mut tx, operation_id, player_id).await?;
    let quest = guild_quest(
        sqlx::query_as(GUILD_QUEST)
            .bind(guild)
            .bind(actor)
            .fetch_one(&mut *tx)
            .await?,
    );
    if quest.claimed {
        return Err(CoopError::GuildQuestClaimed);
    }
    if !quest.finished() {
        return Err(CoopError::GuildQuestUnfinished);
    }
    if quest.yours < GUILD_QUEST_MIN_ACTIONS {
        return Err(CoopError::GuildShareTooSmall);
    }
    sqlx::query(
        "UPDATE guild_weekly_actions SET claimed_operation_id = $3 \
          WHERE guild_id = $1 AND player_id = $2 AND week_start = graphite_week_start()",
    )
    .bind(guild)
    .bind(player_id)
    .bind(operation_id)
    .execute(&mut *tx)
    .await?;
    let reward = quest_base_reward(QuestBoard::Weekly, QuestDifficulty::Normal);
    let payout = pay_quest_reward(
        &mut tx,
        operation_id,
        player_id,
        context.wallet,
        reward,
        &json!({"guild_quest": guild}),
    )
    .await?;
    let receipt = CoopReceiptV1 {
        operation_id,
        player_id,
        code: String::new(),
        members: quest.members,
        started: true,
        money: reward.money,
        activity_xp: payout.activity_xp,
        account_xp: reward.account_xp,
        wallet_after: Some(payout.wallet_after),
    };
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "guild_quest.claimed",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_day_offers_three_different_objectives() {
        for day in (0..200).map(|day| day * 86_400) {
            let offers = [0, 1, 2].map(|slot| offer(day, slot).0);
            assert!(offers[0] != offers[1] && offers[1] != offers[2] && offers[0] != offers[2]);
        }
    }

    #[test]
    fn invite_codes_are_short_and_unambiguous() {
        let code = invite_code();
        assert_eq!(code.len(), 8);
        assert!(!code.contains(['0', 'O', '1', 'I']));
        assert_ne!(code, invite_code());
    }
}
