//! Weekly Clan settlement (Spec §60, §62): progression, decay and member/owner rewards.
//!
//! Each clan-week settles once, in order, in one transaction. Contribution is the manual Activity
//! EXP of current members since the later of the week start and joining, so members who left or were
//! kicked before settlement contribute nothing. Rewards use the clan level held before this
//! settlement.
//!
//! PROPOSED crates: they open at once. A Common Clan Crate holds basic utility goods worth 20,000
//! Money on average and a Rare one advanced goods worth 60,000. Each of the top 30% of active
//! contributors who reached M1 gets one extra Common crate; with at least ten active members, the
//! three highest get an extra Rare crate instead.

use std::collections::BTreeMap;

use graphite_core::{DomainRng, OperationId, RootSeed};
use graphite_items::{StackDeliveryMutationRequest, apply_stack_delivery_mutation};
use graphite_progression::{
    ActivityXpMutationKind, ActivityXpMutationRequest, apply_activity_xp_mutation,
};
use serde_json::json;
use sqlx::{PgPool, Postgres, Row, Transaction};
use uuid::Uuid;

use crate::manual_mining::chest_prices;
use crate::request_operation::{child_operation, close_child_operation, operation_seed};
use crate::{
    ChestEntry, ChestFamily, ChestGood, ChestGrade, ChestPrices, ClanError, MiningDepth,
    clan_apply_multipliers, clan_inactivity_decay, clan_level_for_progress,
    clan_level_multiplier_hundredths, clan_owner_reward_base, clan_top_contributor_count,
    clan_week_is_active, clan_weekly_member_reward, clan_weekly_progress_gain, resolve_chest_entry,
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
    // Only clans with a finished week: the sweep runs every few minutes, a week ends once.
    let clans: Vec<Uuid> = sqlx::query_scalar(
        "SELECT c.id FROM clans c WHERE c.disbanded_at IS NULL AND COALESCE( \
             (SELECT MAX(s.week_start) + interval '14 days' FROM clan_weekly_settlements s \
               WHERE s.clan_id = c.id), \
             date_trunc('week', c.created_at AT TIME ZONE 'Asia/Bangkok') AT TIME ZONE 'Asia/Bangkok' \
                 + interval '7 days') <= now() ORDER BY c.id",
    )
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
                (SELECT contribution FROM graphite_clan_contributions($1, to_timestamp($2)) k \
                  WHERE k.player_id = m.player_id) \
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

    let prices = chest_prices(&mut tx).await?;
    // Highest contribution first; a tie goes to the older account id.
    let mut ranking: Vec<(Uuid, i64)> = members
        .iter()
        .filter(|member| member.2 == "ACTIVE" && member.3 > 0)
        .map(|member| (member.0, member.3))
        .collect();
    ranking.sort_unstable_by_key(|&(id, contribution)| (std::cmp::Reverse(contribution), id));
    let top = clan_top_contributor_count(u32::from(active)) as usize;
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
        let (mut common, mut rare) = (reward.common_crates, reward.rare_crates);
        let rank = ranking.iter().position(|member| member.0 == *player_id);
        if reward.highest_milestone > 0 && rank.is_some_and(|rank| rank < top) {
            if active >= 10 && rank < Some(3) {
                rare += 1;
            } else {
                common += 1;
            }
        }
        if money > 0 || activity_xp > 0 || common + rare > 0 {
            let reward = Reward {
                money,
                activity_xp,
                common,
                rare,
            };
            pay(&mut tx, clan_id, week, *player_id, reward, &prices).await?;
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

struct Reward {
    money: i64,
    activity_xp: i64,
    common: u8,
    rare: u8,
}

async fn pay(
    tx: &mut Transaction<'_, Postgres>,
    clan_id: Uuid,
    week: i64,
    player_id: Uuid,
    reward: Reward,
    prices: &ChestPrices,
) -> Result<(), ClanError> {
    let Reward {
        mut money,
        activity_xp,
        common,
        rare,
    } = reward;
    let key = format!("clan:{clan_id}:week:{week}:{player_id}");
    let operation_id = child_operation(tx, player_id, "CLAN_WEEKLY_REWARD", &key).await?;
    let mut rng = DomainRng::derive(
        RootSeed::from_bytes(operation_seed(tx, operation_id).await?),
        OperationId::from_uuid(operation_id),
        "clan.crates.v1",
    );
    let mut goods = BTreeMap::new();
    for number in 0..common + rare {
        let (family, budget) = if number < common {
            (ChestFamily::BlankBookBasicUtility, 20_000)
        } else {
            (ChestFamily::AdvancedUtility, 60_000)
        };
        // Neither family depends on the depth.
        let opened = resolve_chest_entry(
            &mut rng,
            MiningDepth::Shallow,
            ChestGrade::Rare,
            ChestEntry { family, budget },
            0,
            prices,
        )?;
        if let Some(opened) = opened {
            money += opened.money;
            if let Some((ChestGood::Stack { key }, units)) = opened.good {
                *goods.entry(key).or_insert(0_i64) += units;
            }
        }
    }
    for (definition_key, quantity) in &goods {
        apply_stack_delivery_mutation(
            tx,
            &StackDeliveryMutationRequest {
                operation_id,
                player_id,
                mutation_key: format!("clan:crate:{definition_key}"),
                definition_key: definition_key.clone(),
                definition_version: 1,
                quantity: *quantity,
                source: "CLAN_CRATE".to_owned(),
                provenance: json!({"clan_id": clan_id, "week": week}),
            },
        )
        .await?;
    }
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
    crate::notifications::notify(
        tx,
        player_id,
        "CLAN",
        "CLAN_WEEK_REWARD",
        &key,
        json!({"activity_xp": activity_xp, "crates": common + rare, "goods": goods}),
        money,
    )
    .await?;
    close_child_operation(tx, operation_id, player_id, "clan.rewarded").await?;
    Ok(())
}
