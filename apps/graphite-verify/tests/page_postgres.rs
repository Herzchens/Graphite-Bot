//! The page over real HTTP, with a stand-in for Cloudflare and the narrow database role of the
//! README.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use graphite_services::{WebToken, verification_issue_web_v1};
use graphite_store::PgStore;
use graphite_verify::{Turnstile, router};
use serde_json::{Value, json};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

/// The rights the README gives the page.
const ROLE: &str = "\
    DO $$ BEGIN CREATE ROLE graphite_verify_test; \
       EXCEPTION WHEN duplicate_object OR unique_violation THEN NULL; END $$; \
    GRANT USAGE ON SCHEMA public TO graphite_verify_test; \
    GRANT SELECT, UPDATE (state, attempts) ON verification_challenges TO graphite_verify_test; \
    GRANT SELECT, INSERT, UPDATE ON account_verifications TO graphite_verify_test;";

/// What the stand-in answers next, and the questions it was asked.
#[derive(Default)]
struct Cloudflare {
    answer: Mutex<String>,
    asked: Mutex<Vec<Value>>,
}

struct Site {
    owner: PgPool,
    page: PgPool,
    cloudflare: Arc<Cloudflare>,
    base: String,
    http: reqwest::Client,
}

fn unique() -> u64 {
    u64::try_from(Uuid::now_v7().as_u128() >> 70).unwrap() * 1_000
}

async fn serve(app: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}")
}

impl Site {
    async fn start() -> Option<Self> {
        let Ok(url) = std::env::var("DATABASE_URL") else {
            assert!(
                std::env::var_os("CI").is_none(),
                "DATABASE_URL must be set in CI"
            );
            return None;
        };
        let store = PgStore::connect_with(&url, 2).await.unwrap();
        store.migrate().await.unwrap();
        // One at a time: PostgreSQL refuses two changes of the same rights at once.
        let mut tx = store.pool().begin().await.unwrap();
        sqlx::query("SELECT pg_advisory_xact_lock(7301)")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::raw_sql(ROLE).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
        let page = PgPoolOptions::new()
            .max_connections(4)
            .acquire_timeout(Duration::from_secs(5))
            .after_connect(|connection, _| {
                Box::pin(async move {
                    sqlx::query("SET ROLE graphite_verify_test")
                        .execute(connection)
                        .await
                        .map(|_| ())
                })
            })
            .connect(&url)
            .await
            .unwrap();
        let cloudflare = Arc::new(Cloudflare::default());
        let state = cloudflare.clone();
        let endpoint = serve(axum::Router::new().route(
            "/siteverify",
            axum::routing::post(move |body: axum::Json<Value>| async move {
                state.asked.lock().unwrap().push(body.0);
                state.answer.lock().unwrap().clone()
            }),
        ))
        .await;
        let turnstile = Turnstile::new("0x4site", "0x4secret", "https://verify.example.com")
            .unwrap()
            .asking(&format!("{endpoint}/siteverify"));
        let base = serve(router(page.clone(), turnstile).unwrap()).await;
        Some(Self {
            owner: store.pool().clone(),
            page,
            cloudflare,
            base,
            http: reqwest::Client::new(),
        })
    }

    fn answer(&self, answer: &Value) {
        *self.cloudflare.answer.lock().unwrap() = answer.to_string();
    }

    fn accept(&self, link: &WebToken) {
        self.answer(&good(link));
    }

    fn asked(&self) -> usize {
        self.cloudflare.asked.lock().unwrap().len()
    }

    async fn post(&self, body: String) -> (u16, String) {
        let answer = self
            .http
            .post(format!("{}/verify", self.base))
            .header("content-type", "application/json")
            .body(body)
            .send()
            .await
            .unwrap();
        let status = answer.status().as_u16();
        let body: Value =
            serde_json::from_slice(&answer.bytes().await.unwrap()).unwrap_or_default();
        let outcome = body["outcome"].as_str().unwrap_or_default().to_owned();
        (status, outcome)
    }

    async fn submit(&self, token: &str) -> (u16, String) {
        self.post(json!({ "token": token, "response": "solved" }).to_string())
            .await
    }

    async fn verified(&self, user: u64) -> bool {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM account_verifications WHERE discord_user_id = $1 \
                AND web_verified_until > now() + interval '23 hours')",
        )
        .bind(i64::try_from(user).unwrap())
        .fetch_one(&self.owner)
        .await
        .unwrap()
    }
}

fn good(link: &WebToken) -> Value {
    json!({
        "success": true, "hostname": "verify.example.com", "action": "graphite_verify",
        "cdata": link.challenge_id().to_string(), "error-codes": [],
    })
}

fn said(status: u16, outcome: &str) -> (u16, String) {
    (status, outcome.to_owned())
}

#[tokio::test]
async fn a_solved_check_verifies_the_owner_of_the_link_once() {
    let Some(site) = Site::start().await else {
        return;
    };
    let user = unique();
    let link = verification_issue_web_v1(&site.owner, user).await.unwrap();
    site.accept(&link);
    assert_eq!(site.submit(&link.to_string()).await, said(200, "passed"));
    assert!(site.verified(user).await);
    let question = site.cloudflare.asked.lock().unwrap()[0].clone();
    assert_eq!(
        question,
        json!({ "secret": "0x4secret", "response": "solved" })
    );
    // The provider would say yes again; the link is spent before it is asked.
    assert_eq!(site.submit(&link.to_string()).await, said(410, "used"));
    assert_eq!(site.asked(), 1);
}

#[tokio::test]
async fn a_link_sent_many_times_at_once_passes_once() {
    let Some(site) = Site::start().await else {
        return;
    };
    let user = unique();
    let link = verification_issue_web_v1(&site.owner, user).await.unwrap();
    site.accept(&link);
    let token = link.to_string();
    let (a, b, c, d, e, f) = tokio::join!(
        site.submit(&token),
        site.submit(&token),
        site.submit(&token),
        site.submit(&token),
        site.submit(&token),
        site.submit(&token)
    );
    let passed = [a, b, c, d, e, f]
        .iter()
        .filter(|answer| answer.1 == "passed")
        .count();
    assert_eq!(passed, 1);
    assert!(site.verified(user).await);
}

#[tokio::test]
async fn nobody_is_verified_by_a_foreign_failed_or_broken_answer() {
    let Some(site) = Site::start().await else {
        return;
    };
    let user = unique();
    let link = verification_issue_web_v1(&site.owner, user).await.unwrap();
    let token = link.to_string();
    let with = |key: &str, value: Value| {
        let mut answer = good(&link);
        answer[key] = value;
        answer
    };
    for (answer, expected) in [
        (
            with("hostname", json!("evil.example")),
            said(403, "refused"),
        ),
        (with("action", json!("login")), said(403, "refused")),
        (with("cdata", json!(Uuid::now_v7())), said(403, "refused")),
        (json!({ "success": true }), said(403, "refused")),
        (
            json!({ "success": false, "error-codes": ["timeout-or-duplicate"] }),
            said(403, "refused"),
        ),
        (
            json!({ "success": false, "error-codes": ["invalid-input-secret"] }),
            said(503, "unavailable"),
        ),
        (json!("not a verdict"), said(503, "unavailable")),
    ] {
        site.answer(&answer);
        assert_eq!(site.submit(&token).await, expected, "{answer}");
    }
    assert!(!site.verified(user).await);
    // An honest second try still works.
    site.accept(&link);
    assert_eq!(site.submit(&token).await, said(200, "passed"));
}

#[tokio::test]
async fn bad_requests_never_reach_the_provider() {
    let Some(site) = Site::start().await else {
        return;
    };
    let user = unique();
    let link = verification_issue_web_v1(&site.owner, user).await.unwrap();
    site.accept(&link);
    for token in [
        String::new(),
        "x".to_owned(),
        format!("{}.{}", link.challenge_id(), "0".repeat(64)),
        format!("{}.{}", Uuid::now_v7(), "0".repeat(64)),
        "' OR 1=1 --".to_owned(),
    ] {
        assert_eq!(site.submit(&token).await, said(400, "invalid"), "{token}");
    }
    let token = link.to_string();
    for response in [String::new(), "x".repeat(2_049)] {
        let body = json!({ "token": token, "response": response }).to_string();
        assert_eq!(site.post(body).await, said(400, "invalid"));
    }
    for body in ["", "{", "[]", "{\"token\":1}"] {
        let (status, outcome) = site.post(body.to_owned()).await;
        assert!((400..500).contains(&status) && outcome.is_empty(), "{body}");
    }
    assert_eq!(site.post("x".repeat(5_000)).await.0, 413);
    sqlx::query("UPDATE verification_challenges SET created_at = created_at - interval '6 minutes' WHERE id = $1")
        .bind(link.challenge_id())
        .execute(&site.owner)
        .await
        .unwrap();
    assert_eq!(site.submit(&token).await, said(410, "expired"));
    assert_eq!(site.asked(), 0);
    assert!(!site.verified(user).await);
}

#[tokio::test]
async fn the_page_is_locked_down_and_opening_it_changes_nothing() {
    let Some(site) = Site::start().await else {
        return;
    };
    for (path, kind, inside) in [
        ("/", "text/html", "data-site-key=\"0x4site\""),
        ("/app.js", "text/javascript", "graphite_verify"),
        ("/style.css", "text/css", "main"),
    ] {
        let answer = site
            .http
            .get(format!("{}{path}", site.base))
            .send()
            .await
            .unwrap();
        assert_eq!(answer.status(), 200, "{path}");
        let header = |name: &str| answer.headers()[name].to_str().unwrap().to_owned();
        assert!(header("content-type").starts_with(kind), "{path}");
        assert!(header("content-security-policy").contains("frame-ancestors 'none'"));
        assert_eq!(header("referrer-policy"), "no-referrer");
        assert_eq!(header("cache-control"), "no-store");
        let text = answer.text().await.unwrap();
        assert!(text.contains(inside), "{path}");
        assert!(!text.contains("0x4secret"), "{path}");
    }
}

#[tokio::test]
async fn the_page_role_cannot_touch_anything_else() {
    let Some(site) = Site::start().await else {
        return;
    };
    for statement in [
        "SELECT 1 FROM players",
        "SELECT 1 FROM enforcement_cases",
        "DELETE FROM player_balances",
        "DELETE FROM verification_challenges",
        "UPDATE verification_challenges SET created_at = now()",
        "INSERT INTO verification_challenges (id, discord_user_id, tier, scope, nonce) \
         VALUES (gen_random_uuid(), 1, 'WEB', 'AUTOMATION', '')",
    ] {
        let error = sqlx::raw_sql(statement)
            .execute(&site.page)
            .await
            .unwrap_err();
        let code = error.as_database_error().and_then(|error| error.code());
        assert_eq!(code.as_deref(), Some("42501"), "{statement}: {error}");
    }
}
