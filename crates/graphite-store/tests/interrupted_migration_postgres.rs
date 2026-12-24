//! The migration files carry their own `BEGIN`/`COMMIT`. A process that dies after the file's
//! `COMMIT` but before the bookkeeping row must not leave a database that no start can repair.

use graphite_store::PgStore;
use sqlx::PgPool;

const DATABASE: &str = "graphite_test_interrupted_migration";

#[tokio::test]
async fn a_migration_and_its_record_are_one_transaction() {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        return;
    };
    let admin = PgPool::connect(&url).await.unwrap();
    for sql in [
        format!("DROP DATABASE IF EXISTS {DATABASE} WITH (FORCE)"),
        format!("CREATE DATABASE {DATABASE}"),
    ] {
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
            .execute(&admin)
            .await
            .unwrap();
    }
    let (server, _) = url.rsplit_once('/').unwrap();
    let url = format!("{server}/{DATABASE}");
    let store = PgStore::connect(&url).await.unwrap();
    // The table sqlx keeps its records in; recording version 50 fails, as if the process died.
    sqlx::raw_sql(
        "CREATE TABLE _sqlx_migrations (version BIGINT PRIMARY KEY, description TEXT NOT NULL, \
             installed_on TIMESTAMPTZ NOT NULL DEFAULT now(), success BOOLEAN NOT NULL, \
             checksum BYTEA NOT NULL, execution_time BIGINT NOT NULL); \
         CREATE FUNCTION die() RETURNS trigger LANGUAGE plpgsql AS \
             $$ BEGIN RAISE EXCEPTION 'the process died'; END $$; \
         CREATE TRIGGER die BEFORE INSERT ON _sqlx_migrations \
             FOR EACH ROW WHEN (NEW.version = 50) EXECUTE FUNCTION die();",
    )
    .execute(store.pool())
    .await
    .unwrap();
    store.migrate().await.unwrap_err();
    sqlx::raw_sql("DROP TRIGGER die ON _sqlx_migrations")
        .execute(store.pool())
        .await
        .unwrap();
    store.pool().close().await;

    // A new process, with connections of its own.
    let store = PgStore::connect(&url).await.unwrap();
    store
        .migrate()
        .await
        .expect("the next start finishes the migrations");
    // Already migrated databases, with the checksums of the unchanged files, stay valid.
    store.migrate().await.unwrap();

    store.pool().close().await;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "DROP DATABASE {DATABASE} WITH (FORCE)"
    )))
    .execute(&admin)
    .await
    .unwrap();
}
