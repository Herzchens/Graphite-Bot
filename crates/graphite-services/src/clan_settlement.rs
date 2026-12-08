//! Weekly Clan settlement (Spec §60, §62): progression, decay and member/owner rewards.
//!
//! Each clan-week settles once, in order, in one transaction. Contribution is the manual Activity
//! EXP of current members since the later of the week start and joining, so members who left or were
//! kicked before settlement contribute nothing. Rewards use the clan level held before this
//! settlement. Crates and top-contributor extras are not paid: their item pools are not versioned.

use graphite_core::OperationId;
use graphite_progression::{
    ActivityXpMutationKind, ActivityXpMutationRequest, apply_activity_xp_mutation,
};
use serde_json::json;
use sqlx::{PgPool, Postgres, Row, Transaction};
use uuid::Uuid;

use crate::request_operation::{child_operation, close_child_operation};
use crate::{
    ClanError, clan_apply_multipliers, clan_inactivity_decay, clan_level_for_progress,
    clan_level_multiplier_hundredths, clan_owner_reward_base, clan_week_is_active,
    clan_weekly_member_reward, clan_weekly_progress_gain,
};

/// Week start (epoch seconds) of the oldest unsettled, already finished week of a clan.
const NEXT_DUE_WEEK: &str = "WITH next AS ( \
    SELECT COALESCE( \
        (SELECT MAX(week_start) + interval '7 days' FROM clan_weekly_settlements s WHERE s.clan_id = c.id), \
        date_trunc('week', c.created_at AT TIME ZONE 'Asia/Bangkok') AT TIME ZONE 'Asia/Bangkok' \
    ) AS week_start FROM clans c WHERE c.id = $1 AND c.disbanded_at IS NULL) \
    SELECT EXTRACT(EPOCH FROM week_start)::BIGINT FROM next WHERE week_start + interval '7 days' <= now()";

/// Settles every finished week of every clan; returns the number of clan-weeks settled. A failing
/// clan does not block the others: the first failure is returned after the sweep and that clan is
/// retried on the next call.
pub async fn settle_due_clan_weeks(pool: &PgPool) -> Result<u32, ClanError> {
    let clans: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM clans WHERE disbanded_at IS NULL ORDER BY id")
            .fetch_all(pool)
            .await?;
    let mut settled = 0;
    let mut failure = None;
    for clan_id in clans {
        loop {
            match settle_next_week(pool.begin().await?, clan_id).await {
                Ok(true) => settled += 1,
                Ok(false) => break,
                Err(error) => {
                    failure.get_or_insert(error);
                    break;
                }
            }
        }
    }
    failure.map_or(Ok(settled), Err)
}

async fn settle_next_week(
    mut tx: Transaction<'_, Postgres>,
    clan_id: Uuid,
) -> Result<bool, ClanError> {
    let clan = sqlx::query(
        "SELECT progress_xp, inactive_weeks FROM clans WHERE id = $1 AND disbanded_at IS NULL FOR UPDATE",
    )
    .bind(clan_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(clan) = clan else {
        return Ok(false);
    };
    let week: Option<i64> = sqlx::query_scalar(NEXT_DUE_WEEK)
        .bind(clan_id)
        .fetch_optional(&mut *tx)
        .await?;
    let Some(week) = week else {
        return Ok(false);
    };
    // Same balance lock order as /pay, trade and market, taken before any progression row.
    sqlx::query(
        "SELECT p.id FROM clan_members m JOIN players p ON p.id = m.player_id \
           JOIN player_balances b ON b.player_id = p.id \
          WHERE m.clan_id = $1 ORDER BY p.id FOR NO KEY UPDATE OF p, b",
    )
    .bind(clan_id)
    .fetch_all(&mut *tx)
    .await?;
    let progress: i64 = clan.try_get("progress_xp")?;
    let level = clan_level_for_progress(progress);
    let members: Vec<(Uuid, String, String, i64)> = sqlx::query_as(
        "SELECT m.player_id, m.role, p.status, \
                COALESCE((SELECT SUM((e.payload->'receipt'->>'amount')::BIGINT) FROM progression_events e \
                   JOIN operations o ON o.id = e.operation_id \
                  WHERE e.player_id = m.player_id AND e.event_kind = 'ACTIVITY_XP_GRANTED' \
                    AND o.kind IN ('MANUAL_MINING', 'MANUAL_FISHING_CAST') AND o.state = 'COMMITTED' \
                    AND o.committed_at >= GREATEST(m.joined_at, to_timestamp($2)) \
                    AND o.committed_at < to_timestamp($2) + interval '7 days'), 0)::BIGINT \
           FROM clan_members m JOIN players p ON p.id = m.player_id \
          WHERE m.clan_id = $1 ORDER BY m.player_id",
    )
    .bind(clan_id)
    .bind(week as f64)
    .fetch_all(&mut *tx)
    .await?;
    let quest_xp: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(reward_xp), 0)::BIGINT FROM graphite_clan_quests($1, to_timestamp($2)) \
          WHERE progress >= goal",
    )
    .bind(clan_id)
    .bind(week as f64)
    .fetch_one(&mut *tx)
    .await?;
    let weekly_xp: i64 = members.iter().map(|member| member.3).sum::<i64>() + quest_xp;
    let active =
        u8::try_from(members.iter().filter(|member| member.3 > 0).count()).unwrap_or(u8::MAX);

    for (player_id, role, status, contribution) in &members {
        if status != "ACTIVE" || *contribution <= 0 {
            continue;
        }
        let reward = clan_weekly_member_reward(weekly_xp, *contribution);
        let mut money = clan_apply_multipliers(reward.base_money, level, active)?;
        if role == "OWNER" {
            let multiplier = i64::from(clan_level_multiplier_hundredths(level)?);
            money += clan_owner_reward_base(weekly_xp, *contribution) * multiplier / 100;
        }
        let activity_xp = clan_apply_multipliers(reward.base_aexp, level, active)?;
        if money > 0 || activity_xp > 0 {
            pay(&mut tx, clan_id, week, *player_id, money, activity_xp).await?;
        }
    }

    let inactive_weeks = if clan_week_is_active(weekly_xp) {
        0
    } else {
        clan.try_get::<i32, _>("inactive_weeks")? + 1
    };
    let gain = clan_weekly_progress_gain(weekly_xp);
    let decay = clan_inactivity_decay(u32::try_from(inactive_weeks).unwrap_or(0), progress)
        .min(progress + gain);
    let progress_after = progress.saturating_add(gain) - decay;
    let level_after = i32::from(clan_level_for_progress(progress_after));
    sqlx::query(
        "UPDATE clans SET progress_xp = $2, inactive_weeks = $3, \
           highest_level = GREATEST(highest_level, $4) WHERE id = $1",
    )
    .bind(clan_id)
    .bind(progress_after)
    .bind(inactive_weeks)
    .bind(level_after)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO clan_weekly_settlements (clan_id, week_start, weekly_xp, progress_gain, decay, level_after) \
         VALUES ($1, to_timestamp($2), $3, $4, $5, $6)",
    )
    .bind(clan_id)
    .bind(week as f64)
    .bind(weekly_xp)
    .bind(gain)
    .bind(decay)
    .bind(level_after)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(true)
}

async fn pay(
    tx: &mut Transaction<'_, Postgres>,
    clan_id: Uuid,
    week: i64,
    player_id: Uuid,
    money: i64,
    activity_xp: i64,
) -> Result<(), ClanError> {
    let key = format!("clan:{clan_id}:week:{week}:{player_id}");
    let operation_id = child_operation(tx, player_id, "CLAN_WEEKLY_REWARD", &key).await?;
    if money > 0 {
        sqlx::query(
            "UPDATE player_balances SET wallet = wallet + $2, updated_at = now() WHERE player_id = $1",
        )
        .bind(player_id)
        .bind(money)
        .execute(&mut **tx)
        .await?;
        let ledger_id = OperationId::new().as_uuid();
        sqlx::query(
            "INSERT INTO ledger_transactions (id, operation_id, kind, provenance) VALUES ($1, $2, 'CLAN_WEEKLY_REWARD', $3)",
        )
        .bind(ledger_id)
        .bind(operation_id)
        .bind(json!({"clan_id": clan_id, "week": week}))
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "INSERT INTO ledger_postings (transaction_id, sequence, player_id, account_kind, amount) \
             VALUES ($1, 0, $2, 'WALLET', $3), ($1, 1, NULL, 'SYSTEM', $4)",
        )
        .bind(ledger_id)
        .bind(player_id)
        .bind(money)
        .bind(-money)
        .execute(&mut **tx)
        .await?;
    }
    if activity_xp > 0 {
        apply_activity_xp_mutation(
            tx,
            &ActivityXpMutationRequest {
                operation_id,
                player_id,
                mutation_key: "clan:weekly".to_owned(),
                kind: ActivityXpMutationKind::Grant,
                amount: activity_xp,
                source: "CLAN_WEEKLY_REWARD".to_owned(),
                provenance: json!({"clan_id": clan_id, "week": week}),
            },
        )
        .await?;
    }
    close_child_operation(tx, operation_id, player_id, "clan.rewarded").await?;
    Ok(())
}
