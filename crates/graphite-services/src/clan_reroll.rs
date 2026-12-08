//! Clan quest rerolls (Spec §61).
//!
//! PROPOSED readings: only the Owner proposes; the first reroll of a week is the free one and still
//! needs the vote, so escalation is offered only once a reroll costs Weekly Clan XP; a proposer who
//! is in the electorate counts as accepting. Every path runs under the clan row lock.

use graphite_core::OperationId;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::{
    ClanError, ClanRerollPayer, clan_owner_escalation_surcharge, clan_reroll_allocation,
    clan_reroll_votes_required,
};

const FIRST_PAID_COST: i64 = 20_000;
const WEEK: &str =
    "(date_trunc('week', now() AT TIME ZONE 'Asia/Bangkok') AT TIME ZONE 'Asia/Bangkok')";

/// Cost of the next reroll after `applied` successful ones this week.
fn cost_after(applied: i64) -> Result<i64, ClanError> {
    let Ok(applied) = u32::try_from(applied) else {
        return Err(ClanError::RerollUnaffordable);
    };
    if applied == 0 {
        return Ok(0);
    }
    2_i64
        .checked_pow(applied - 1)
        .and_then(|factor| FIRST_PAID_COST.checked_mul(factor))
        .ok_or(ClanError::RerollUnaffordable)
}

async fn require_incomplete(
    tx: &mut Transaction<'_, Postgres>,
    clan_id: Uuid,
    slot: i32,
) -> Result<String, ClanError> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT template FROM graphite_clan_quests($1, {WEEK}) WHERE slot = $2 AND progress < goal"
    )))
    .bind(clan_id)
    .bind(slot)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(ClanError::QuestNotRerollable)
}

/// Opens a proposal for quest `number` (1-5), or applies it at once when `escalate` is set.
pub(crate) async fn propose(
    tx: &mut Transaction<'_, Postgres>,
    clan_id: Uuid,
    owner: Uuid,
    number: u8,
    escalate: bool,
) -> Result<bool, ClanError> {
    let slot = i32::from(number) - 1;
    require_incomplete(tx, clan_id, slot).await?;
    // An escalation replaces an open vote; a new proposal may not.
    if escalate {
        sqlx::query(
            "UPDATE clan_quest_rerolls SET closed_at = clock_timestamp() \
              WHERE clan_id = $1 AND applied_at IS NULL AND closed_at IS NULL",
        )
        .bind(clan_id)
        .execute(&mut **tx)
        .await?;
    }
    let id = OperationId::new().as_uuid();
    let inserted = sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO clan_quest_rerolls (id, clan_id, week_start, slot, escalated) \
         VALUES ($1, $2, {WEEK}, $3, $4) ON CONFLICT DO NOTHING"
    )))
    .bind(id)
    .bind(clan_id)
    .bind(slot)
    .bind(escalate)
    .execute(&mut **tx)
    .await?;
    if inserted.rows_affected() != 1 {
        return Err(ClanError::VoteAlreadyOpen);
    }
    if escalate {
        apply(tx, clan_id, id, slot, true).await?;
        return Ok(false);
    }
    let voters = sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO clan_quest_votes (reroll_id, player_id, accept) \
         SELECT $1, player_id, CASE WHEN player_id = $3 THEN TRUE END \
           FROM graphite_clan_contributions($2, {WEEK}) WHERE contribution > 0"
    )))
    .bind(id)
    .bind(clan_id)
    .bind(owner)
    .execute(&mut **tx)
    .await?;
    if voters.rows_affected() == 0 {
        return Err(ClanError::NoVoters);
    }
    Ok(!apply_if_passed(tx, clan_id, id, slot).await?)
}

/// Records one vote; returns true while the proposal stays open.
pub(crate) async fn vote(
    tx: &mut Transaction<'_, Postgres>,
    clan_id: Uuid,
    player_id: Uuid,
    accept: bool,
) -> Result<bool, ClanError> {
    let open: Option<(Uuid, i32)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT id, slot FROM clan_quest_rerolls WHERE clan_id = $1 AND week_start = {WEEK} \
            AND applied_at IS NULL AND closed_at IS NULL"
    )))
    .bind(clan_id)
    .fetch_optional(&mut **tx)
    .await?;
    let (id, slot) = open.ok_or(ClanError::NoOpenVote)?;
    let cast = sqlx::query(
        "UPDATE clan_quest_votes SET accept = $3 \
          WHERE reroll_id = $1 AND player_id = $2 AND accept IS NULL",
    )
    .bind(id)
    .bind(player_id)
    .bind(accept)
    .execute(&mut **tx)
    .await?;
    if cast.rows_affected() != 1 {
        return Err(ClanError::NotAVoter);
    }
    if apply_if_passed(tx, clan_id, id, slot).await? {
        return Ok(false);
    }
    // Close the proposal once the remaining votes cannot reach the threshold.
    let (total, possible): (i64, i64) = sqlx::query_as(
        "SELECT COUNT(*), COUNT(*) FILTER (WHERE accept IS NOT FALSE) \
           FROM clan_quest_votes WHERE reroll_id = $1",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await?;
    if possible < required(total) {
        sqlx::query("UPDATE clan_quest_rerolls SET closed_at = clock_timestamp() WHERE id = $1")
            .bind(id)
            .execute(&mut **tx)
            .await?;
        return Ok(false);
    }
    Ok(true)
}

fn required(voters: i64) -> i64 {
    i64::from(clan_reroll_votes_required(
        u32::try_from(voters).unwrap_or(u32::MAX / 2),
    ))
}

async fn apply_if_passed(
    tx: &mut Transaction<'_, Postgres>,
    clan_id: Uuid,
    id: Uuid,
    slot: i32,
) -> Result<bool, ClanError> {
    let (total, accepted): (i64, i64) = sqlx::query_as(
        "SELECT COUNT(*), COUNT(*) FILTER (WHERE accept) FROM clan_quest_votes WHERE reroll_id = $1",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await?;
    if accepted < required(total) {
        return Ok(false);
    }
    apply(tx, clan_id, id, slot, false).await?;
    Ok(true)
}

/// Charges the cost and swaps the quest; any failure rolls the whole request back.
async fn apply(
    tx: &mut Transaction<'_, Postgres>,
    clan_id: Uuid,
    id: Uuid,
    slot: i32,
    escalate: bool,
) -> Result<(), ClanError> {
    let current = require_incomplete(tx, clan_id, slot).await?;
    let (applied, escalations): (i64, i64) = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT COUNT(*), COUNT(*) FILTER (WHERE escalated) FROM clan_quest_rerolls \
          WHERE clan_id = $1 AND week_start = {WEEK} AND applied_at IS NOT NULL"
    )))
    .bind(clan_id)
    .fetch_one(&mut **tx)
    .await?;
    let cost = cost_after(applied)?;
    if escalate && cost == 0 {
        return Err(ClanError::EscalationNotNeeded);
    }
    let payers: Vec<(Uuid, bool, i64)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT c.player_id, m.role = 'OWNER', c.contribution \
           FROM graphite_clan_contributions($1, {WEEK}) c \
           JOIN clan_members m ON m.player_id = c.player_id \
          WHERE c.contribution > 0 ORDER BY c.player_id"
    )))
    .bind(clan_id)
    .fetch_all(&mut **tx)
    .await?;
    if cost > 0 {
        // An Owner without contribution is not a payer, so any remainder rejects the reroll.
        let split: Vec<ClanRerollPayer> = payers
            .iter()
            .map(|&(_, is_owner, contribution)| ClanRerollPayer {
                is_owner,
                contribution,
            })
            .collect();
        let mut charges =
            clan_reroll_allocation(cost, &split)?.ok_or(ClanError::RerollUnaffordable)?;
        if escalate {
            let surcharge = clan_owner_escalation_surcharge(
                cost,
                u32::try_from(escalations).map_err(|_| ClanError::RerollUnaffordable)?,
            )?;
            let owner = split
                .iter()
                .position(|payer| payer.is_owner)
                .ok_or(ClanError::RerollUnaffordable)?;
            charges[owner] = charges[owner]
                .checked_add(surcharge)
                .filter(|due| *due <= split[owner].contribution)
                .ok_or(ClanError::RerollUnaffordable)?;
        }
        for ((player_id, _, _), amount) in payers.iter().zip(charges) {
            if amount > 0 {
                sqlx::query(
                    "INSERT INTO clan_xp_spends (reroll_id, player_id, amount) VALUES ($1, $2, $3)",
                )
                .bind(id)
                .bind(player_id)
                .bind(amount)
                .execute(&mut **tx)
                .await?;
            }
        }
    }
    // The replacement is always a different activity, picked from the proposal id.
    let templates = [
        "MINE_EXPEDITIONS",
        "MINE_BLOCKS",
        "FISH_CASTS",
        "KILL_MONSTERS",
    ];
    let others: Vec<&str> = templates
        .into_iter()
        .filter(|template| *template != current)
        .collect();
    let pick = usize::from(id.as_bytes()[15]) % others.len();
    sqlx::query(
        "UPDATE clan_quest_rerolls SET template = $2, applied_at = clock_timestamp() WHERE id = $1",
    )
    .bind(id)
    .bind(others[pick])
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::cost_after;

    #[test]
    fn reroll_cost_doubles_after_the_free_one() {
        let costs: Vec<i64> = (0..5).map(|n| cost_after(n).unwrap()).collect();
        assert_eq!(costs, [0, 20_000, 40_000, 80_000, 160_000]);
        assert!(cost_after(200).is_err());
    }
}
