//! Telling people about a new Account Level (Spec §49): in the channel where it happened, or in the
//! inbox when the player or the server prefers that. The reward itself is already committed.

use sqlx::PgPool;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LevelUpV1 {
    pub level: i64,
    pub money: i64,
}

/// The level-up a request brought, if it may be announced where the request was made. Otherwise it
/// goes to the inbox and the answer is `None`.
pub async fn level_up_to_announce_v1(
    pool: &PgPool,
    discord_user_id: u64,
    external_request_key: &str,
    guild_id: Option<u64>,
) -> Result<Option<LevelUpV1>, sqlx::Error> {
    // Discord IDs fit; one that does not matches nobody.
    let signed = |id: u64| i64::try_from(id).unwrap_or(-1);
    let found: Option<(Uuid, Uuid, i64, i64, bool)> = sqlx::query_as(
        "SELECT o.id, e.player_id, (e.payload->'receipt'->>'level_after')::BIGINT, \
                (e.payload->'receipt'->>'level_money_reward')::BIGINT, \
                COALESCE((SELECT s.private_levels FROM player_settings s \
                           WHERE s.player_id = e.player_id), FALSE) \
                OR NOT COALESCE((SELECT g.level_messages FROM guild_settings g \
                                  WHERE g.guild_id = $3), TRUE) \
           FROM operations o JOIN progression_events e ON e.operation_id = o.id \
          WHERE o.external_request_key = $1 AND o.actor_discord_user_id = $2 \
            AND e.event_kind = 'ACCOUNT_XP_GRANTED' \
            AND (e.payload->'receipt'->>'level_after')::BIGINT > (e.payload->'receipt'->>'level_before')::BIGINT",
    )
    .bind(external_request_key)
    .bind(signed(discord_user_id))
    .bind(guild_id.map(signed))
    .fetch_optional(pool)
    .await?;
    let Some((operation, player, level, money, quiet)) = found else {
        return Ok(None);
    };
    if !quiet {
        return Ok(Some(LevelUpV1 { level, money }));
    }
    sqlx::query(
        "SELECT graphite_notify($1, 'ACHIEVEMENT', 'LEVEL_UP', 'level:' || $2::TEXT, \
                                jsonb_build_object('level', $3::BIGINT), $4)",
    )
    .bind(player)
    .bind(operation)
    .bind(level)
    .bind(money)
    .execute(pool)
    .await?;
    Ok(None)
}
