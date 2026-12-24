//! What runs with every command or every few seconds must not read a table that only ever grows
//! from end to end.

use graphite_store::PgStore;

#[tokio::test]
async fn frequent_reads_have_an_index() {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        assert!(std::env::var_os("CI").is_none(), "DATABASE_URL must be set");
        return;
    };
    let store = PgStore::connect(&url).await.unwrap();
    store.migrate().await.unwrap();
    let mut tx = store.pool().begin().await.unwrap();
    // Small tables are read whole even with an index; this shows whether there is one.
    sqlx::query("SET LOCAL enable_seqscan = off")
        .execute(&mut *tx)
        .await
        .unwrap();
    for (table, query) in [
        (
            "enforcement_cases",
            "SELECT 1 FROM enforcement_cases WHERE discord_user_id = 5 AND released_at IS NULL",
        ),
        (
            "service_jobs",
            "SELECT player_id FROM service_jobs WHERE state = 'RUNNING'",
        ),
        (
            "minigame_matches",
            "SELECT id FROM minigame_matches WHERE state = 'SETTLED' AND again_offered_at IS NULL \
                AND game <> 'WEREWOLF' AND thread_closed_at IS NULL ORDER BY ended_at LIMIT 5",
        ),
        (
            "minigame_matches",
            "SELECT channel_id FROM minigame_matches WHERE parent_channel_id IS NOT NULL \
                AND thread_closed_at IS NULL AND state NOT IN ('LOBBY', 'ACTIVE') \
                AND ended_at < now() ORDER BY ended_at LIMIT 5",
        ),
        (
            "bank_lots",
            "SELECT count(l.id) FROM players p LEFT JOIN bank_lots l ON l.player_id = p.id \
                AND l.principal_remaining > 0 WHERE p.discord_user_id = 5",
        ),
    ] {
        let plan: Vec<String> =
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("EXPLAIN (COSTS OFF) {query}")))
                .fetch_all(&mut *tx)
                .await
                .unwrap();
        let plan = plan.join("\n");
        assert!(
            !plan.contains(&format!("Seq Scan on {table}")),
            "{query}\n{plan}"
        );
    }
}
