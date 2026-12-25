use std::env;
use std::net::SocketAddr;
use std::time::Duration;

use anyhow::{Context, Result};
use graphite_verify::{Turnstile, router};
use sqlx::postgres::PgPoolOptions;
use tracing::info;
use tracing_subscriber::EnvFilter;

fn required(name: &str) -> Result<String> {
    env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .with_context(|| format!("{name} is required"))
}

#[tokio::main]
async fn main() -> Result<()> {
    let _ = dotenvy::dotenv();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
    let turnstile = Turnstile::new(
        &required("GRAPHITE_TURNSTILE_SITE_KEY")?,
        &required("GRAPHITE_TURNSTILE_SECRET_KEY")?,
        &required("GRAPHITE_VERIFY_URL")?,
    )?;
    let listen: SocketAddr = env::var("GRAPHITE_VERIFY_LISTEN")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .map_or(Ok(SocketAddr::from(([127, 0, 0, 1], 8787))), |value| {
            value.trim().parse()
        })
        .context("GRAPHITE_VERIFY_LISTEN must be an address and port, such as 127.0.0.1:8787")?;
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .acquire_timeout(Duration::from_secs(5))
        .connect(&required("GRAPHITE_VERIFY_DATABASE_URL")?)
        .await
        .context("the database cannot be reached")?;
    // The bot owns the schema; this only makes a missing table or right show now, not to a player.
    sqlx::query(
        "SELECT web_verified_until FROM account_verifications, verification_challenges LIMIT 0",
    )
    .execute(&pool)
    .await
    .context("the bot must run once with this version, and this role needs its two tables")?;

    let app = router(pool, turnstile)?;
    let listener = tokio::net::TcpListener::bind(listen).await?;
    info!(%listen, "the verification page is up");
    axum::serve(listener, app)
        .with_graceful_shutdown(stop_requested())
        .await?;
    Ok(())
}

async fn stop_requested() {
    #[cfg(unix)]
    if let Ok(mut terminate) =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
        return;
    }
    if tokio::signal::ctrl_c().await.is_err() {
        std::future::pending::<()>().await;
    }
}
