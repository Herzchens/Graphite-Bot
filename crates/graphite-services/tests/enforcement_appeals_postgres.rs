use graphite_services::{
    CaseDuration, CaseError, EnforcementGate, RiskDimension, Verdict,
    enforcement_appeal_resolve_v1, enforcement_appeal_v1, enforcement_blocking_case_v1,
    enforcement_compensation_applied_v1, enforcement_compensations_open_v1,
    enforcement_duration_v1, enforcement_escalate_v1, enforcement_open_v1, enforcement_verdict_v1,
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

async fn climb(store: &PgStore, case_no: i64, steps: usize) {
    for _ in 0..steps {
        enforcement_escalate_v1(store.pool(), case_no, 1, false, false)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn durations_expire_and_appeals_overturn_with_compensation() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let base = unique();
    let (operator, user, stranger) = (base + 1, base + 2, base + 3);

    // A temporary throttle only bites once it has a duration, and only for its scope.
    let case = enforcement_open_v1(pool, operator, user, RiskDimension::Automation, "cadence")
        .await
        .unwrap();
    climb(&store, case.case_no, 1).await;
    assert!(!blocked(&store, user, EnforcementGate::Automation).await);
    assert!(matches!(
        enforcement_duration_v1(pool, case.case_no, CaseDuration::Days7).await,
        Err(CaseError::BadDuration)
    ));
    assert!(matches!(
        enforcement_duration_v1(pool, case.case_no, CaseDuration::Permanent).await,
        Err(CaseError::BadDuration)
    ));
    enforcement_duration_v1(pool, case.case_no, CaseDuration::Minutes15)
        .await
        .unwrap();
    assert!(blocked(&store, user, EnforcementGate::Automation).await);
    assert!(!blocked(&store, user, EnforcementGate::Commands).await);
    sqlx::query(
        "UPDATE enforcement_cases SET expires_at = clock_timestamp() - interval '1 second' \
          WHERE case_no = $1",
    )
    .bind(case.case_no)
    .execute(pool)
    .await
    .unwrap();
    assert!(!blocked(&store, user, EnforcementGate::Automation).await);

    // A guilty sanction takes a 1/7/30 day duration and needs the verdict first.
    climb(&store, case.case_no, 3).await;
    assert!(matches!(
        enforcement_duration_v1(pool, case.case_no, CaseDuration::Days7).await,
        Err(CaseError::BadDuration)
    ));
    enforcement_verdict_v1(pool, operator, case.case_no, Verdict::Guilty)
        .await
        .unwrap();
    climb(&store, case.case_no, 1).await;
    // Fail closed: a confirmed sanction without a duration keeps blocking until one is set.
    assert!(blocked(&store, user, EnforcementGate::Automation).await);
    enforcement_duration_v1(pool, case.case_no, CaseDuration::Days7)
        .await
        .unwrap();
    assert!(blocked(&store, user, EnforcementGate::Automation).await);

    // Only the owner appeals, only a guilty case, once, with a bounded statement.
    assert!(matches!(
        enforcement_appeal_v1(pool, stranger, case.case_no, "not mine").await,
        Err(CaseError::NotYourCase)
    ));
    assert!(matches!(
        enforcement_appeal_v1(pool, user, case.case_no, "   ").await,
        Err(CaseError::BadStatement)
    ));
    let appeal = enforcement_appeal_v1(pool, user, case.case_no, "I use the official automation")
        .await
        .unwrap();
    assert!(matches!(
        enforcement_appeal_v1(pool, user, case.case_no, "again").await,
        Err(CaseError::AlreadyAppealed)
    ));

    // The open list is a 20-row batch; clear rows other tests left so this case is inside it.
    while let Some((case_no, _, _)) = enforcement_compensations_open_v1(pool)
        .await
        .unwrap()
        .into_iter()
        .next()
    {
        enforcement_compensation_applied_v1(pool, case_no)
            .await
            .unwrap();
    }
    // A human overturns it: released, verdict cleared, compensation recorded once.
    enforcement_appeal_resolve_v1(pool, operator, appeal.id, true)
        .await
        .unwrap();
    assert!(!blocked(&store, user, EnforcementGate::Automation).await);
    assert!(matches!(
        enforcement_appeal_resolve_v1(pool, operator, appeal.id, false).await,
        Err(CaseError::AppealResolved)
    ));
    let owed = enforcement_compensations_open_v1(pool).await.unwrap();
    assert!(
        owed.iter()
            .any(|(case_no, who, _)| *case_no == case.case_no && *who == user)
    );
    enforcement_compensation_applied_v1(pool, case.case_no)
        .await
        .unwrap();
    assert!(
        !enforcement_compensations_open_v1(pool)
            .await
            .unwrap()
            .iter()
            .any(|(case_no, _, _)| *case_no == case.case_no)
    );
}

#[tokio::test]
async fn appeals_close_after_thirty_days_and_not_guilty_never_opens_one() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let base = unique();
    let (operator, user) = (base + 1, base + 2);
    let case = enforcement_open_v1(pool, operator, user, RiskDimension::Chat, "spam")
        .await
        .unwrap();
    // Under review: nothing to appeal yet.
    assert!(matches!(
        enforcement_appeal_v1(pool, user, case.case_no, "early").await,
        Err(CaseError::AppealClosed)
    ));
    enforcement_verdict_v1(pool, operator, case.case_no, Verdict::Guilty)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE enforcement_cases SET verdict_at = clock_timestamp() - interval '31 days' \
          WHERE case_no = $1",
    )
    .bind(case.case_no)
    .execute(pool)
    .await
    .unwrap();
    assert!(matches!(
        enforcement_appeal_v1(pool, user, case.case_no, "late").await,
        Err(CaseError::AppealClosed)
    ));
}

async fn test_store() -> Option<PgStore> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        eprintln!("DATABASE_URL is not set; skipping PostgreSQL integration test");
        return None;
    };
    let store = PgStore::connect(&database_url).await.unwrap();
    store.migrate().await.unwrap();
    Some(store)
}
