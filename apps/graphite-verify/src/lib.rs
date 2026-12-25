//! The web page of the strong verification tier (Spec §73), with Cloudflare Turnstile.
//!
//! It is a process of its own, so that the part facing the Internet holds neither the Discord token
//! nor more of the database than two tables. The secret of a link sits behind the `#` and therefore
//! never reaches an access log or a referrer, and opening the page changes nothing, so a link
//! preview cannot use it up. Whatever goes wrong, nobody is verified.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use axum::Json;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::map_response;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use graphite_services::{
    VerificationError, WebToken, verification_complete_web_v1, verification_open_web_v1,
};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tokio::sync::Semaphore;
use tracing::{error, warn};

pub const SITEVERIFY: &str = "https://challenges.cloudflare.com/turnstile/v0/siteverify";
/// Must match `action` in `app.js`.
const ACTION: &str = "graphite_verify";
/// The longest token Turnstile makes.
const MAX_RESPONSE: usize = 2_048;
const MAX_BODY: usize = 4_096;
/// Checks under way at once; more are asked to try again.
const MAX_CHECKS: usize = 32;
const CHECK_TIMEOUT: Duration = Duration::from_secs(20);
const POLICY: &str = "default-src 'none'; script-src 'self' https://challenges.cloudflare.com; \
     frame-src https://challenges.cloudflare.com; style-src 'self'; connect-src 'self'; \
     base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

pub struct Turnstile {
    site_key: String,
    secret: String,
    /// The host name players see, which the provider reports back.
    host: String,
    endpoint: String,
}

impl Turnstile {
    /// `public_url` is the address in the links the bot sends, such as `https://verify.example.com`.
    ///
    /// # Errors
    /// Refuses keys that cannot work, Cloudflare's published test keys, and an address without HTTPS.
    pub fn new(site_key: &str, secret: &str, public_url: &str) -> Result<Self> {
        for (name, key) in [("site key", site_key), ("secret key", secret)] {
            ensure!(
                !key.is_empty()
                    && key
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte)),
                "the Turnstile {name} is empty or malformed"
            );
            // `1x00…`, `2x00…` and `3x00…` accept or refuse everybody.
            if key
                .get(1..)
                .is_some_and(|rest| rest.starts_with("x0000000000"))
            {
                bail!("the Turnstile {name} is a public test key, which verifies nobody");
            }
        }
        let url = reqwest::Url::parse(public_url).context("the public URL is not a URL")?;
        let host = url.host_str().context("the public URL names no host")?;
        ensure!(
            url.scheme() == "https" || (url.scheme() == "http" && host == "localhost"),
            "the public URL must use https"
        );
        Ok(Self {
            site_key: site_key.to_owned(),
            secret: secret.to_owned(),
            host: host.to_owned(),
            endpoint: SITEVERIFY.to_owned(),
        })
    }

    /// Asks another address instead of Cloudflare.
    #[must_use]
    pub fn asking(mut self, endpoint: &str) -> Self {
        endpoint.clone_into(&mut self.endpoint);
        self
    }
}

struct Page {
    pool: PgPool,
    turnstile: Turnstile,
    http: reqwest::Client,
    checks: Semaphore,
    html: String,
}

#[derive(Deserialize)]
struct Submission {
    token: String,
    response: String,
}

/// What the page tells the person. The names are part of `app.js`.
#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
enum Outcome {
    Passed,
    Used,
    Expired,
    Invalid,
    Refused,
    Unavailable,
}

impl IntoResponse for Outcome {
    fn into_response(self) -> Response {
        let status = match self {
            Self::Passed => StatusCode::OK,
            Self::Used | Self::Expired => StatusCode::GONE,
            Self::Invalid => StatusCode::BAD_REQUEST,
            Self::Refused => StatusCode::FORBIDDEN,
            Self::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        };
        (status, Json(serde_json::json!({ "outcome": self }))).into_response()
    }
}

impl From<VerificationError> for Outcome {
    fn from(error: VerificationError) -> Self {
        match error {
            VerificationError::Used => Self::Used,
            VerificationError::Expired | VerificationError::TooManyAttempts => Self::Expired,
            VerificationError::Database(error) => {
                error!(%error, "the database could not check a link");
                Self::Unavailable
            }
            _ => Self::Invalid,
        }
    }
}

#[derive(Deserialize)]
struct Verdict {
    success: bool,
    #[serde(default)]
    hostname: String,
    #[serde(default)]
    action: String,
    #[serde(default)]
    cdata: String,
    #[serde(default, rename = "error-codes")]
    error_codes: Vec<String>,
}

impl Page {
    async fn check(&self, submission: &Submission) -> Result<(), Outcome> {
        let token: WebToken = submission.token.parse()?;
        if submission.response.is_empty() || submission.response.len() > MAX_RESPONSE {
            return Err(Outcome::Invalid);
        }
        verification_open_web_v1(&self.pool, &token).await?;
        let verdict = self.ask(&submission.response).await.map_err(|error| {
            error!(%error, "Turnstile could not be asked");
            Outcome::Unavailable
        })?;
        if !verdict.success {
            // Codes about our own key or request are a fault here, not a failed person.
            let ours = verdict.error_codes.iter().any(|code| {
                code.ends_with("input-secret") || code == "bad-request" || code == "internal-error"
            });
            if ours {
                error!(codes = ?verdict.error_codes, "Turnstile refused the request");
                return Err(Outcome::Unavailable);
            }
            return Err(Outcome::Refused);
        }
        // An answer solved for another site, page or link does not count for this one.
        if verdict.hostname != self.turnstile.host
            || verdict.action != ACTION
            || verdict.cdata != token.challenge_id().to_string()
        {
            warn!(hostname = %verdict.hostname, action = %verdict.action, "an answer made elsewhere");
            return Err(Outcome::Refused);
        }
        verification_complete_web_v1(&self.pool, &token).await?;
        Ok(())
    }

    async fn ask(&self, response: &str) -> Result<Verdict> {
        let body = serde_json::json!({ "secret": self.turnstile.secret, "response": response });
        let answer = self
            .http
            .post(&self.turnstile.endpoint)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.to_string())
            .send()
            .await?
            .bytes()
            .await?;
        serde_json::from_slice(&answer).context("an unreadable answer")
    }
}

async fn verify(State(page): State<Arc<Page>>, Json(submission): Json<Submission>) -> Outcome {
    let Ok(_turn) = page.checks.try_acquire() else {
        return Outcome::Unavailable;
    };
    match tokio::time::timeout(CHECK_TIMEOUT, page.check(&submission)).await {
        Ok(Ok(())) => Outcome::Passed,
        Ok(Err(outcome)) => outcome,
        Err(_) => Outcome::Unavailable,
    }
}

async fn guard(mut response: Response) -> Response {
    for (name, value) in [
        (header::CONTENT_SECURITY_POLICY, POLICY),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::X_FRAME_OPTIONS, "DENY"),
        (header::CACHE_CONTROL, "no-store"),
    ] {
        response
            .headers_mut()
            .insert(name, HeaderValue::from_static(value));
    }
    response
}

/// The whole site: one page, its script and style, and the check behind it.
///
/// # Errors
/// Fails when no HTTP client can be made.
pub fn router(pool: PgPool, turnstile: Turnstile) -> Result<axum::Router> {
    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let page = Arc::new(Page {
        // The key was checked to hold no character that means something in HTML.
        html: include_str!("page.html").replace("{site_key}", &turnstile.site_key),
        pool,
        turnstile,
        http,
        checks: Semaphore::new(MAX_CHECKS),
    });
    let file = |kind: &'static str, text: &'static str| {
        get(move || async move { ([(header::CONTENT_TYPE, kind)], text) })
    };
    Ok(axum::Router::new()
        .route(
            "/",
            get(|State(page): State<Arc<Page>>| async move { Html(page.html.clone()) }),
        )
        .route(
            "/app.js",
            file("text/javascript; charset=utf-8", include_str!("app.js")),
        )
        .route(
            "/style.css",
            file("text/css; charset=utf-8", include_str!("style.css")),
        )
        .route("/healthz", get(|| async { "ok" }))
        .route("/verify", post(verify))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .layer(map_response(guard))
        .with_state(page))
}

#[cfg(test)]
mod tests {
    use super::Turnstile;

    #[test]
    fn settings_that_would_verify_everybody_or_nobody_are_refused() {
        let url = "https://verify.example.com";
        assert!(Turnstile::new("0x4AAAAAAA_site", "0x4AAAAAAA-secret", url).is_ok());
        assert!(Turnstile::new("0x4site", "0x4secret", "http://localhost:8787").is_ok());
        for (site, secret, url) in [
            ("1x00000000000000000000AA", "0x4secret", url),
            ("0x4site", "1x0000000000000000000000000000000AA", url),
            ("0x4site", "2x0000000000000000000000000000000AA", url),
            ("", "0x4secret", url),
            ("0x4site", "", url),
            ("\"><script>", "0x4secret", url),
            ("0x4site", "0x4secret", "http://verify.example.com"),
            ("0x4site", "0x4secret", "verify.example.com"),
        ] {
            assert!(
                Turnstile::new(site, secret, url).is_err(),
                "{site} {secret} {url}"
            );
        }
    }
}
