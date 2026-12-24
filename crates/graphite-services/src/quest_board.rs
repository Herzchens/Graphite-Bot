//! Daily and Weekly player Quest boards (Spec §53, §77.4).
//!
//! Boards are generated lazily and deterministically for the current Asia/Bangkok period. Progress
//! is derived from committed manual operations (never from Automation, Pay, Trade or Market), so it
//! needs no hook in the activity settlements. Claiming pays every completed quest in one
//! request-keyed operation with one ledger leg. Difficulty weights, objective goals and the template
//! pool are PROPOSED (`docs/PLAN_DEVIATIONS.md`), as is the sealed container a Rare quest adds.

use blake3::Hasher;
use graphite_core::OperationId;
use graphite_economy::{
    WalletSpendError, WalletSpendRequest, apply_wallet_spend, lock_new_wallet_spend_context,
};
use graphite_items::{
    StackDeliveryMutationError, StackDeliveryMutationRequest, apply_stack_delivery_mutation,
};
use graphite_progression::{
    AccountXpSettlementError, AccountXpSettlementRequest, ActivityXpError, ActivityXpMutationKind,
    ActivityXpMutationRequest, apply_account_xp_settlement_with_deferred_ledger,
    apply_activity_xp_mutation, lock_account_xp_settlement_context,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Postgres, Row, Transaction};
use thiserror::Error;
use uuid::Uuid;

use crate::request_operation::{
    RequestOperationError, RequestResolution, child_operation, close_child_operation,
    finalize_request_operation, lock_request_operation,
};
use crate::{
    DAILY_QUEST_SLOTS, QuestBoard, QuestDifficulty, QuestRerollCost, QuestReward,
    WEEKLY_QUEST_SLOTS, quest_base_reward, quest_reroll_cost,
};

pub const QUEST_CLAIM_OPERATION_KIND: &str = "QUEST_CLAIM";
pub const QUEST_REROLL_OPERATION_KIND: &str = "QUEST_REROLL";
pub const QUEST_OPERATION_POLICY_VERSION: i32 = 1;

const TEMPLATES: [&str; 4] = [
    "MINE_EXPEDITIONS",
    "MINE_BLOCKS",
    "FISH_CASTS",
    "KILL_MONSTERS",
];
const WEEKLY_GOAL_MULTIPLIER: i64 = 5;

#[derive(Debug, Error)]
pub enum QuestBoardError {
    #[error("your account does not exist")]
    PlayerNotFound,
    #[error("you have no completed quest to claim")]
    NothingToClaim,
    #[error("that quest slot does not exist")]
    InvalidSlot,
    #[error("completed or claimed quests cannot be rerolled")]
    NotRerollable,
    #[error("no rerolls left until this board resets")]
    RerollsExhausted,
    #[error("Discord snowflake is outside the signed database range")]
    SnowflakeOutOfRange,
    #[error("a stored quest is invalid")]
    InvalidStoredQuest,
    #[error("arithmetic overflow")]
    Overflow,
    #[error(transparent)]
    Operation(#[from] RequestOperationError),
    #[error(transparent)]
    Wallet(#[from] WalletSpendError),
    #[error(transparent)]
    AccountXp(#[from] AccountXpSettlementError),
    #[error(transparent)]
    ActivityXp(#[from] ActivityXpError),
    #[error("serialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error(transparent)]
    Event(#[from] crate::EventError),
    #[error(transparent)]
    Delivery(#[from] StackDeliveryMutationError),
    #[error("database error: {0}")]
    Database(Box<sqlx::Error>),
}

impl From<sqlx::Error> for QuestBoardError {
    fn from(value: sqlx::Error) -> Self {
        Self::Database(Box::new(value))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QuestView {
    pub board: String,
    pub slot: u8,
    pub template: String,
    pub difficulty: String,
    pub goal: i64,
    /// Capped at `goal`.
    pub progress: i64,
    pub reward_money: i64,
    pub reward_aexp: i64,
    pub reward_account_xp: i64,
    pub claimed: bool,
    /// False for a completed quest carried over from an ended period.
    pub current: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct QuestClaimReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub quests_claimed: u32,
    pub money: i64,
    pub activity_xp: i64,
    pub account_xp: i64,
    pub level_money_reward: i64,
    pub wallet_after: i64,
    /// Sealed containers from Rare quests, as `(item, quantity)`.
    #[serde(default)]
    pub containers: Vec<(String, i64)>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct QuestRerollReceiptV1 {
    pub operation_id: Uuid,
    pub player_id: Uuid,
    pub slot: u8,
    pub cost: i64,
    pub template: String,
    pub difficulty: String,
    pub goal: i64,
}

const fn board_code(board: QuestBoard) -> &'static str {
    match board {
        QuestBoard::Daily => "DAILY",
        QuestBoard::Weekly => "WEEKLY",
    }
}

const fn board_slots(board: QuestBoard) -> u8 {
    match board {
        QuestBoard::Daily => DAILY_QUEST_SLOTS,
        QuestBoard::Weekly => WEEKLY_QUEST_SLOTS,
    }
}

pub(crate) const fn difficulty_code(difficulty: QuestDifficulty) -> &'static str {
    match difficulty {
        QuestDifficulty::Easy => "EASY",
        QuestDifficulty::Normal => "NORMAL",
        QuestDifficulty::Hard => "HARD",
        QuestDifficulty::Rare => "RARE",
    }
}

/// PROPOSED weights: Easy 40%, Normal 35%, Hard 20%, Rare 5%.
pub(crate) const fn difficulty_for(roll: u8) -> QuestDifficulty {
    match roll % 100 {
        0..=39 => QuestDifficulty::Easy,
        40..=74 => QuestDifficulty::Normal,
        75..=94 => QuestDifficulty::Hard,
        _ => QuestDifficulty::Rare,
    }
}

/// PROPOSED daily goals; weekly goals are five times larger.
fn goal_for(board: QuestBoard, template: &str, difficulty: QuestDifficulty) -> i64 {
    let daily: [i64; 4] = match template {
        "MINE_BLOCKS" => [15, 30, 60, 120],
        "KILL_MONSTERS" => [1, 3, 6, 12],
        _ => [5, 10, 20, 40],
    };
    let goal = daily[match difficulty {
        QuestDifficulty::Easy => 0,
        QuestDifficulty::Normal => 1,
        QuestDifficulty::Hard => 2,
        QuestDifficulty::Rare => 3,
    }];
    match board {
        QuestBoard::Daily => goal,
        QuestBoard::Weekly => goal * WEEKLY_GOAL_MULTIPLIER,
    }
}

fn quest_seed(player_id: Uuid, board: QuestBoard, period_epoch: i64, salt: u32) -> [u8; 32] {
    let mut hasher = Hasher::new();
    hasher.update(b"graphite.quest-board.v1\0");
    hasher.update(player_id.as_bytes());
    hasher.update(board_code(board).as_bytes());
    hasher.update(&period_epoch.to_be_bytes());
    hasher.update(&salt.to_be_bytes());
    *hasher.finalize().as_bytes()
}

/// The current period as `(start, start epoch seconds)`; boards reset at 00:00 Asia/Bangkok,
/// weekly on Monday. `transaction_timestamp` keeps one period per transaction.
async fn current_period(
    tx: &mut Transaction<'_, Postgres>,
    board: QuestBoard,
) -> Result<i64, QuestBoardError> {
    let unit = match board {
        QuestBoard::Daily => "day",
        QuestBoard::Weekly => "week",
    };
    Ok(sqlx::query_scalar(
        "SELECT EXTRACT(EPOCH FROM date_trunc($1, now() AT TIME ZONE 'Asia/Bangkok') \
         AT TIME ZONE 'Asia/Bangkok')::BIGINT",
    )
    .bind(unit)
    .fetch_one(&mut **tx)
    .await?)
}

/// Inserts the current board if missing; concurrent generators converge on the same rows.
async fn ensure_board(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
    board: QuestBoard,
) -> Result<i64, QuestBoardError> {
    let period = current_period(tx, board).await?;
    let seed = quest_seed(player_id, board, period, 0);
    // Distinct templates per board: a seeded rotation of the pool.
    let offset = usize::from(seed[0]) % TEMPLATES.len();
    let seconds: i64 = match board {
        QuestBoard::Daily => 86_400,
        QuestBoard::Weekly => 7 * 86_400,
    };
    for slot in 0..board_slots(board) {
        let template = TEMPLATES[(offset + usize::from(slot)) % TEMPLATES.len()];
        let difficulty = difficulty_for(seed[1 + usize::from(slot)]);
        let reward = quest_base_reward(board, difficulty);
        sqlx::query(
            "INSERT INTO player_quests (id, player_id, board, period_start, period_end, slot, \
             template, difficulty, goal, reward_money, reward_aexp, reward_account_xp, progress_from) \
             VALUES ($1, $2, $3, to_timestamp($4), to_timestamp($5), $6, $7, $8, $9, $10, $11, $12, to_timestamp($4)) \
             ON CONFLICT (player_id, board, period_start, slot) DO NOTHING",
        )
        .bind(OperationId::new().as_uuid())
        .bind(player_id)
        .bind(board_code(board))
        .bind(period as f64)
        .bind((period + seconds) as f64)
        .bind(i16::from(slot))
        .bind(template)
        .bind(difficulty_code(difficulty))
        .bind(goal_for(board, template, difficulty))
        .bind(reward.money)
        .bind(reward.aexp)
        .bind(reward.account_xp)
        .execute(&mut **tx)
        .await?;
    }
    Ok(period)
}

/// Closes the quests that ended unfinished, so their progress is not counted again on every visit.
/// The hour leaves room for an operation that finished in time but was still being committed.
async fn retire_unfinished(
    tx: &mut Transaction<'_, Postgres>,
    player_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE player_quests SET state = 'EXPIRED' WHERE id IN ( \
             SELECT id FROM player_quests \
              WHERE player_id = $1 AND state = 'ACTIVE' AND period_end < now() - INTERVAL '1 hour' \
                AND graphite_quest_progress(player_id, template, progress_from, period_end) < goal \
              ORDER BY id FOR UPDATE SKIP LOCKED)",
    )
    .bind(player_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

const QUEST_SELECT: &str = "SELECT id, board, slot, template, difficulty, goal, reward_money, \
    reward_aexp, reward_account_xp, state, period_end > now() AS current, \
    graphite_quest_progress(player_id, template, progress_from, period_end) AS progress \
    FROM player_quests WHERE player_id = $1";

fn view(row: &sqlx::postgres::PgRow) -> Result<QuestView, QuestBoardError> {
    let goal: i64 = row.try_get("goal")?;
    let state: String = row.try_get("state")?;
    Ok(QuestView {
        board: row.try_get("board")?,
        slot: u8::try_from(row.try_get::<i16, _>("slot")?)
            .map_err(|_| QuestBoardError::InvalidStoredQuest)?,
        template: row.try_get("template")?,
        difficulty: row.try_get("difficulty")?,
        goal,
        progress: row.try_get::<i64, _>("progress")?.min(goal),
        reward_money: row.try_get("reward_money")?,
        reward_aexp: row.try_get("reward_aexp")?,
        reward_account_xp: row.try_get("reward_account_xp")?,
        claimed: state == "CLAIMED",
        current: row.try_get("current")?,
    })
}

/// Generates the current boards if needed and returns them, followed by any completed but unclaimed
/// quests from ended periods.
pub async fn load_quest_boards_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
) -> Result<Vec<QuestView>, QuestBoardError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| QuestBoardError::SnowflakeOutOfRange)?;
    let player_id: Uuid = sqlx::query_scalar(
        "SELECT id FROM players WHERE discord_user_id = $1 AND status <> 'DELETED'",
    )
    .bind(actor)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(QuestBoardError::PlayerNotFound)?;
    ensure_board(&mut tx, player_id, QuestBoard::Daily).await?;
    ensure_board(&mut tx, player_id, QuestBoard::Weekly).await?;
    retire_unfinished(&mut tx, player_id).await?;
    let query = format!(
        "SELECT * FROM ({QUEST_SELECT}) q WHERE current OR (state = 'ACTIVE' AND progress >= goal) \
         ORDER BY current DESC, board, slot"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(query))
        .bind(player_id)
        .fetch_all(&mut *tx)
        .await?;
    let views = rows.iter().map(view).collect::<Result<Vec<_>, _>>()?;
    tx.commit().await?;
    Ok(views)
}

#[must_use]
pub fn quest_claim_request_hash_v1() -> [u8; 32] {
    let mut hasher = Hasher::new();
    hasher.update(b"graphite.operation.quest-claim.v1\0");
    *hasher.finalize().as_bytes()
}

/// Claims every completed, unclaimed quest of the actor.
pub async fn commit_quest_claim_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
) -> Result<QuestClaimReceiptV1, QuestBoardError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| QuestBoardError::SnowflakeOutOfRange)?;
    let (operation_id, player_id) = match lock_request_operation::<QuestClaimReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        QUEST_CLAIM_OPERATION_KIND,
        QUEST_OPERATION_POLICY_VERSION,
        &quest_claim_request_hash_v1(),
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
    // Balance and progression first (canonical order); this also serializes competing claims.
    let context = lock_account_xp_settlement_context(&mut tx, operation_id, player_id).await?;
    retire_unfinished(&mut tx, player_id).await?;
    let query = format!("{QUEST_SELECT} AND state = 'ACTIVE' ORDER BY id FOR UPDATE");
    let rows = sqlx::query(sqlx::AssertSqlSafe(query))
        .bind(player_id)
        .fetch_all(&mut *tx)
        .await?;
    let mut ids = Vec::new();
    let mut containers = Vec::<(String, i64)>::new();
    let (mut money, mut activity_xp, mut account_xp) = (0_i64, 0_i64, 0_i64);
    for row in &rows {
        let quest = view(row)?;
        if quest.progress < quest.goal {
            continue;
        }
        ids.push(row.try_get::<Uuid, _>("id")?);
        if quest.difficulty == "RARE" {
            let key = rare_container(&quest.board);
            match containers.iter_mut().find(|(owned, _)| owned == key) {
                Some((_, quantity)) => *quantity += 1,
                None => containers.push((key.to_owned(), 1)),
            }
        }
        money = money
            .checked_add(quest.reward_money)
            .ok_or(QuestBoardError::Overflow)?;
        activity_xp = activity_xp
            .checked_add(quest.reward_aexp)
            .ok_or(QuestBoardError::Overflow)?;
        account_xp = account_xp
            .checked_add(quest.reward_account_xp)
            .ok_or(QuestBoardError::Overflow)?;
    }
    if ids.is_empty() {
        return Err(QuestBoardError::NothingToClaim);
    }
    let provenance = json!({"quest_ids": ids});
    let QuestPayout {
        activity_xp,
        level_money_reward,
        wallet_after,
    } = pay_quest_reward(
        &mut tx,
        operation_id,
        player_id,
        context.wallet,
        QuestReward {
            money,
            aexp: activity_xp,
            account_xp,
        },
        &provenance,
    )
    .await?;
    for (key, quantity) in &containers {
        let child = child_operation(
            &mut tx,
            player_id,
            "QUEST_CONTAINER",
            &format!("quest:{operation_id}:{key}"),
        )
        .await?;
        apply_stack_delivery_mutation(
            &mut tx,
            &StackDeliveryMutationRequest {
                operation_id: child,
                player_id,
                mutation_key: "quest:container".to_owned(),
                definition_key: key.clone(),
                definition_version: 1,
                quantity: *quantity,
                source: "QUEST".to_owned(),
                provenance: provenance.clone(),
            },
        )
        .await?;
        close_child_operation(&mut tx, child, player_id, "quest.container").await?;
    }
    sqlx::query(
        "UPDATE player_quests SET state = 'CLAIMED', claimed_operation_id = $1 WHERE id = ANY($2)",
    )
    .bind(operation_id)
    .bind(&ids)
    .execute(&mut *tx)
    .await?;
    let receipt = QuestClaimReceiptV1 {
        operation_id,
        player_id,
        quests_claimed: u32::try_from(ids.len()).map_err(|_| QuestBoardError::Overflow)?,
        money,
        activity_xp,
        account_xp,
        level_money_reward,
        wallet_after,
        containers,
    };
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "quest.claimed",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}

pub(crate) struct QuestPayout {
    /// After the player's Activity EXP bonuses.
    pub activity_xp: i64,
    pub level_money_reward: i64,
    pub wallet_after: i64,
}

/// Pays one quest-like reward with one ledger leg. The caller holds the Account XP settlement
/// context, whose Wallet is `wallet`.
pub(crate) async fn pay_quest_reward(
    tx: &mut Transaction<'_, Postgres>,
    operation_id: Uuid,
    player_id: Uuid,
    wallet: i64,
    reward: QuestReward,
    provenance: &serde_json::Value,
) -> Result<QuestPayout, QuestBoardError> {
    let bonus = crate::events::activity_xp_gain_bonus(tx, player_id).await?;
    let activity_xp = crate::apply_modifier_bonus(reward.aexp, bonus.applied_bp)
        .map_err(|_| QuestBoardError::Overflow)?;
    let level_money_reward = if reward.account_xp > 0 {
        apply_account_xp_settlement_with_deferred_ledger(
            tx,
            &AccountXpSettlementRequest {
                operation_id,
                player_id,
                amount: reward.account_xp,
                source: "QUEST".to_owned(),
                provenance: provenance.clone(),
            },
        )
        .await?
        .level_money_reward
    } else {
        0
    };
    if activity_xp > 0 {
        apply_activity_xp_mutation(
            tx,
            &ActivityXpMutationRequest {
                operation_id,
                player_id,
                mutation_key: "quest:aexp".to_owned(),
                kind: ActivityXpMutationKind::Grant,
                amount: activity_xp,
                source: "QUEST".to_owned(),
                provenance: provenance.clone(),
            },
        )
        .await?;
    }
    let net = reward
        .money
        .checked_add(level_money_reward)
        .ok_or(QuestBoardError::Overflow)?;
    let wallet_after = wallet.checked_add(net).ok_or(QuestBoardError::Overflow)?;
    if net > 0 {
        sqlx::query(
            "UPDATE player_balances SET wallet = $1, updated_at = now() WHERE player_id = $2",
        )
        .bind(wallet_after)
        .bind(player_id)
        .execute(&mut **tx)
        .await?;
        let ledger_id = OperationId::new().as_uuid();
        sqlx::query(
            "INSERT INTO ledger_transactions (id, operation_id, kind, provenance) VALUES ($1, $2, 'QUEST_REWARD', $3)",
        )
        .bind(ledger_id)
        .bind(operation_id)
        .bind(json!({"quest_money": reward.money, "level_reward": level_money_reward, "for": provenance}))
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "INSERT INTO ledger_postings (transaction_id, sequence, player_id, account_kind, amount) \
             VALUES ($1, 0, $2, 'WALLET', $3), ($1, 1, NULL, 'SYSTEM', $4)",
        )
        .bind(ledger_id)
        .bind(player_id)
        .bind(net)
        .bind(-net)
        .execute(&mut **tx)
        .await?;
    }
    Ok(QuestPayout {
        activity_xp,
        level_money_reward,
        wallet_after,
    })
}

/// PROPOSED: what a Rare quest adds to its base reward.
fn rare_container(board: &str) -> &'static str {
    if board == "WEEKLY" {
        "fishing.container.ironbound_chest"
    } else {
        "fishing.container.weathered_crate"
    }
}

/// Days in a row, up to today or yesterday, with a claimed Daily quest. PROPOSED: display only.
pub async fn daily_quest_streak_v1(
    pool: &sqlx::PgPool,
    discord_user_id: u64,
) -> Result<i64, QuestBoardError> {
    let actor = i64::try_from(discord_user_id).map_err(|_| QuestBoardError::SnowflakeOutOfRange)?;
    Ok(sqlx::query_scalar(
        "WITH days AS ( \
             SELECT DISTINCT q.period_start AS day FROM player_quests q JOIN players p ON p.id = q.player_id \
              WHERE p.discord_user_id = $1 AND q.board = 'DAILY' AND q.state = 'CLAIMED'), \
         runs AS ( \
             SELECT day, day + (ROW_NUMBER() OVER (ORDER BY day DESC)) * INTERVAL '1 day' AS run FROM days) \
         SELECT COUNT(*) FROM runs \
          WHERE run = (SELECT run FROM runs ORDER BY day DESC LIMIT 1) \
            AND (SELECT MAX(day) FROM days) > now() - INTERVAL '2 days'",
    )
    .bind(actor)
    .fetch_one(pool)
    .await?)
}

#[must_use]
pub fn quest_reroll_request_hash_v1(board: QuestBoard, slot: u8) -> [u8; 32] {
    let mut hasher = Hasher::new();
    hasher.update(b"graphite.operation.quest-reroll.v1\0");
    hasher.update(board_code(board).as_bytes());
    hasher.update(&[slot]);
    *hasher.finalize().as_bytes()
}

/// Replaces one incomplete quest of the current board, discarding only its progress.
pub async fn commit_quest_reroll_request_v1(
    mut tx: Transaction<'_, Postgres>,
    discord_user_id: u64,
    external_request_key: &str,
    board: QuestBoard,
    slot: u8,
) -> Result<QuestRerollReceiptV1, QuestBoardError> {
    if slot >= board_slots(board) {
        return Err(QuestBoardError::InvalidSlot);
    }
    let actor = i64::try_from(discord_user_id).map_err(|_| QuestBoardError::SnowflakeOutOfRange)?;
    let (operation_id, player_id) = match lock_request_operation::<QuestRerollReceiptV1>(
        &mut tx,
        actor,
        external_request_key,
        QUEST_REROLL_OPERATION_KIND,
        QUEST_OPERATION_POLICY_VERSION,
        &quest_reroll_request_hash_v1(board, slot),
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
    // Locks the balance (and rejects non-ACTIVE accounts) before any quest row.
    lock_new_wallet_spend_context(&mut tx, operation_id, player_id).await?;
    let period = ensure_board(&mut tx, player_id, board).await?;
    let query = format!(
        "{QUEST_SELECT} AND board = $2 AND period_start = to_timestamp($3) ORDER BY slot FOR UPDATE"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(query))
        .bind(player_id)
        .bind(board_code(board))
        .bind(period as f64)
        .fetch_all(&mut *tx)
        .await?;
    let quests = rows.iter().map(view).collect::<Result<Vec<_>, _>>()?;
    let index = quests
        .iter()
        .position(|quest| quest.slot == slot)
        .ok_or(QuestBoardError::InvalidStoredQuest)?;
    if quests[index].claimed || quests[index].progress >= quests[index].goal {
        return Err(QuestBoardError::NotRerollable);
    }
    let used: i32 = sqlx::query_scalar(
        "INSERT INTO player_quest_rerolls (player_id, board, period_start, used) \
         VALUES ($1, $2, to_timestamp($3), 0) \
         ON CONFLICT (player_id, board, period_start) DO UPDATE SET used = player_quest_rerolls.used \
         RETURNING used",
    )
    .bind(player_id)
    .bind(board_code(board))
    .bind(period as f64)
    .fetch_one(&mut *tx)
    .await?;
    let used = u32::try_from(used).map_err(|_| QuestBoardError::InvalidStoredQuest)?;
    let cost = match quest_reroll_cost(board, used) {
        QuestRerollCost::Free => 0,
        QuestRerollCost::Paid(cost) => cost,
        QuestRerollCost::Disabled => return Err(QuestBoardError::RerollsExhausted),
    };
    if cost > 0 {
        apply_wallet_spend(
            &mut tx,
            &WalletSpendRequest {
                operation_id,
                player_id,
                amount: cost,
                source: "QUEST_REROLL".to_owned(),
                provenance: json!({"board": board_code(board), "slot": slot, "rerolls_used": used}),
            },
        )
        .await?;
    }
    // A template no slot on the board currently shows, so the replacement always differs.
    let free: Vec<&str> = TEMPLATES
        .into_iter()
        .filter(|template| quests.iter().all(|quest| quest.template != *template))
        .collect();
    let seed = quest_seed(player_id, board, period, used + 1);
    let template = *free
        .get(usize::from(seed[0]) % free.len().max(1))
        .ok_or(QuestBoardError::InvalidStoredQuest)?;
    let difficulty = difficulty_for(seed[1]);
    let reward = quest_base_reward(board, difficulty);
    let goal = goal_for(board, template, difficulty);
    sqlx::query(
        "UPDATE player_quests SET template = $1, difficulty = $2, goal = $3, reward_money = $4, \
         reward_aexp = $5, reward_account_xp = $6, progress_from = clock_timestamp() WHERE id = $7",
    )
    .bind(template)
    .bind(difficulty_code(difficulty))
    .bind(goal)
    .bind(reward.money)
    .bind(reward.aexp)
    .bind(reward.account_xp)
    .bind(rows[index].try_get::<Uuid, _>("id")?)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE player_quest_rerolls SET used = used + 1 \
         WHERE player_id = $1 AND board = $2 AND period_start = to_timestamp($3)",
    )
    .bind(player_id)
    .bind(board_code(board))
    .bind(period as f64)
    .execute(&mut *tx)
    .await?;
    let receipt = QuestRerollReceiptV1 {
        operation_id,
        player_id,
        slot,
        cost,
        template: template.to_owned(),
        difficulty: difficulty_code(difficulty).to_owned(),
        goal,
    };
    finalize_request_operation(
        &mut tx,
        operation_id,
        player_id,
        "quest.rerolled",
        &serde_json::to_value(&receipt)?,
    )
    .await?;
    tx.commit().await?;
    Ok(receipt)
}
