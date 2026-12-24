use graphite_services::{
    CaseError, EnforcementGate, RiskDimension, Verdict, enforcement_blocking_case_v1,
    enforcement_cases_v1, enforcement_escalate_v1, enforcement_open_v1, enforcement_release_v1,
    enforcement_verdict_v1, pause_hard_frozen_jobs_v1,
};
use graphite_store::PgStore;
use uuid::Uuid;

fn unique() -> u64 {
    u64::try_from(Uuid::now_v7().as_u128() >> 70).unwrap() * 1_000
}

async fn blocked(store: &PgStore, user: u64, gate: EnforcementGate) -> bool {
    enforcement_blocking_case_v1(store.pool(), user, gate)
        .await
        .unwrap()
        .is_some()
}

#[tokio::test]
async fn freezes_block_by_scope_and_sanctions_need_a_verdict() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let base = unique();
    let (operator, user, other) = (base + 1, base + 2, base + 3);

    assert!(!blocked(&store, user, EnforcementGate::Commands).await);
    assert!(matches!(
        enforcement_open_v1(pool, operator, user, RiskDimension::Chat, "  ").await,
        Err(CaseError::BadReason)
    ));
    assert!(matches!(
        enforcement_open_v1(pool, operator, user, RiskDimension::GlobalSummary, "x").await,
        Err(CaseError::BadScope)
    ));
    // A chat case starts under review and only freezes after climbing to SOFT_FREEZE.
    let case = enforcement_open_v1(pool, operator, user, RiskDimension::Chat, "repeated spam")
        .await
        .unwrap();
    assert_eq!(case.verdict, Verdict::UnderReview);
    assert!(!blocked(&store, user, EnforcementGate::Chat).await);
    for _ in 0..3 {
        enforcement_escalate_v1(pool, case.case_no, 1, false, false)
            .await
            .unwrap();
    }
    // Scoped: a CHAT freeze blocks chat rewards, not commands or automation, and not others.
    assert!(blocked(&store, user, EnforcementGate::Chat).await);
    assert!(!blocked(&store, user, EnforcementGate::Commands).await);
    assert!(!blocked(&store, user, EnforcementGate::Automation).await);
    assert!(!blocked(&store, other, EnforcementGate::Chat).await);
    // HARD_FREEZE_REVIEW is fine, but a sanction needs the GUILTY review first.
    enforcement_escalate_v1(pool, case.case_no, 1, false, false)
        .await
        .unwrap();
    assert!(matches!(
        enforcement_escalate_v1(pool, case.case_no, 1, false, false).await,
        Err(CaseError::Policy(_))
    ));
    assert!(matches!(
        enforcement_escalate_v1(pool, case.case_no, 1, false, true).await,
        Err(CaseError::Policy(_))
    ));
    enforcement_verdict_v1(pool, operator, case.case_no, Verdict::Guilty)
        .await
        .unwrap();
    let sanctioned = enforcement_escalate_v1(pool, case.case_no, 1, false, false)
        .await
        .unwrap();
    assert_eq!(sanctioned.verdict, Verdict::Guilty);

    // An ACCOUNT freeze blocks everything; NOT_GUILTY releases it and a released case is final.
    let account = enforcement_open_v1(pool, operator, other, RiskDimension::Account, "sybil")
        .await
        .unwrap();
    for _ in 0..3 {
        enforcement_escalate_v1(pool, account.case_no, 1, false, false)
            .await
            .unwrap();
    }
    assert!(blocked(&store, other, EnforcementGate::Commands).await);
    assert!(blocked(&store, other, EnforcementGate::Automation).await);
    let cleared = enforcement_verdict_v1(pool, operator, account.case_no, Verdict::NotGuilty)
        .await
        .unwrap();
    assert!(cleared.released);
    assert!(!blocked(&store, other, EnforcementGate::Commands).await);
    assert!(matches!(
        enforcement_release_v1(pool, operator, account.case_no).await,
        Err(CaseError::AlreadyReleased)
    ));
    assert!(matches!(
        enforcement_release_v1(pool, operator, i64::MAX).await,
        Err(CaseError::NoSuchCase)
    ));
    assert_eq!(enforcement_cases_v1(pool, user).await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_hard_freeze_pauses_unfinished_work_and_release_resumes_it() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let base = unique();
    let (operator, user) = (base + 1, base + 2);
    let player = Uuid::now_v7();
    sqlx::query("INSERT INTO players (id, discord_user_id, status) VALUES ($1, $2, 'ACTIVE')")
        .bind(player)
        .bind(i64::try_from(user).unwrap())
        .execute(pool)
        .await
        .unwrap();
    // One trip still runs; the other had already finished before the freeze.
    sqlx::query(
        "INSERT INTO automation_trips (player_id, machine, depth_index, ends_at, drops, activity_xp) \
         VALUES ($1, 'MINER', 0, now() + interval '1 hour', '{}', 0), \
                ($1, 'FISHER', 0, now() - interval '1 hour', '{}', 0)",
    )
    .bind(player)
    .execute(pool)
    .await
    .unwrap();
    let minutes_left = async |machine: &str| -> i64 {
        sqlx::query_scalar(
            "SELECT ROUND(EXTRACT(EPOCH FROM ends_at - now()) / 60)::BIGINT \
               FROM automation_trips WHERE player_id = $1 AND machine = $2",
        )
        .bind(player)
        .bind(machine)
        .fetch_one(pool)
        .await
        .unwrap()
    };
    let ten_minutes_pass = async || {
        sqlx::query(
            "UPDATE hard_freeze_pauses SET paused_until = paused_until - interval '10 minutes' \
              WHERE player_id = $1",
        )
        .bind(player)
        .execute(pool)
        .await
        .unwrap()
        .rows_affected()
    };
    let case = enforcement_open_v1(pool, operator, user, RiskDimension::Account, "review")
        .await
        .unwrap();
    for _ in 0..3 {
        enforcement_escalate_v1(pool, case.case_no, 1, false, false)
            .await
            .unwrap();
    }
    // A Soft Freeze keeps accruing.
    pause_hard_frozen_jobs_v1(pool).await.unwrap();
    assert_eq!(ten_minutes_pass().await, 0);
    enforcement_escalate_v1(pool, case.case_no, 1, false, false)
        .await
        .unwrap();
    pause_hard_frozen_jobs_v1(pool).await.unwrap();
    assert_eq!(minutes_left("MINER").await, 60);
    assert_eq!(ten_minutes_pass().await, 1);
    pause_hard_frozen_jobs_v1(pool).await.unwrap();
    assert_eq!(minutes_left("MINER").await, 70);
    assert_eq!(minutes_left("FISHER").await, -60);
    enforcement_release_v1(pool, operator, case.case_no)
        .await
        .unwrap();
    pause_hard_frozen_jobs_v1(pool).await.unwrap();
    assert_eq!(ten_minutes_pass().await, 0);
    assert_eq!(minutes_left("MINER").await, 70);
}

async fn test_store() -> Option<PgStore> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        eprintln!("DATABASE_URL is not set; skipping PostgreSQL integration test");
        return None;
    };
    let store = graphite_store::PgStore::connect(&database_url)
        .await
        .unwrap();
    store.migrate().await.unwrap();
    Some(store)
}
