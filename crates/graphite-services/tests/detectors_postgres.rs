use graphite_services::{
    AnswerOutcome, DetectorError, DetectorStage, EnforcementGate, VerificationError,
    detector_findings_v1, detector_set_stage_v1, detectors_run_v1, enforcement_blocking_case_v1,
    verification_answer_v1, verification_complete_web_v1, verification_issue_web_v1,
    verification_needed_v1, verification_start_v1,
};
use graphite_store::PgStore;
use uuid::Uuid;

const CODE: &str = "AUTOMATION_INTERVAL";

fn unique() -> u64 {
    u64::try_from(Uuid::now_v7().as_u128() >> 70).unwrap() * 1_000
}

/// 35 committed manual Mining operations `step_ms` apart, ending a minute ago.
async fn seed_ops(store: &PgStore, user: u64, step_ms: i64, jitter: i64) {
    for index in 0..35_i64 {
        let offset_ms = (34 - index) * step_ms + (index * 7_919 % 1_000) * jitter + 60_000;
        sqlx::query(
            "INSERT INTO operations (id, external_request_key, actor_discord_user_id, kind, state, \
                    policy_version, request_hash, rng_root, created_at) \
             VALUES ($1, $2, $3, 'MANUAL_MINING', 'COMMITTED', 1, $4, $5, \
                     clock_timestamp() - make_interval(secs => $6::float8 / 1000))",
        )
        .bind(Uuid::now_v7())
        .bind(format!("test:detector:{user}:{index}"))
        .bind(i64::try_from(user).unwrap())
        .bind([1_u8; 32].as_slice())
        .bind([2_u8; 32].as_slice())
        .bind(offset_ms)
        .execute(store.pool())
        .await
        .unwrap();
    }
}

async fn cases(store: &PgStore, user: u64) -> Vec<(String, i64)> {
    sqlx::query_as(
        "SELECT level, opened_by FROM enforcement_cases WHERE discord_user_id = $1 ORDER BY case_no",
    )
    .bind(i64::try_from(user).unwrap())
    .fetch_all(store.pool())
    .await
    .unwrap()
}

#[tokio::test]
async fn detector_stages_gate_effects_and_verification_is_never_evidence() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let base = unique();
    let (machine, human, second, third) = (base + 1, base + 2, base + 3, base + 4);

    detector_set_stage_v1(pool, CODE, DetectorStage::Draft)
        .await
        .unwrap();
    seed_ops(&store, machine, 10_000, 0).await;
    seed_ops(&store, human, 10_000, 2).await;
    // DRAFT never runs; the lifecycle only advances one stage at a time.
    detectors_run_v1(pool).await.unwrap();
    assert!(
        detector_findings_v1(pool, machine)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(matches!(
        detector_set_stage_v1(pool, CODE, DetectorStage::Active).await,
        Err(DetectorError::BadStageMove)
    ));
    assert!(matches!(
        detector_set_stage_v1(pool, "NOPE", DetectorStage::Shadow).await,
        Err(DetectorError::NoSuchDetector)
    ));

    // SHADOW records an explainable finding for the machine only and enforces nothing.
    detector_set_stage_v1(pool, CODE, DetectorStage::Shadow)
        .await
        .unwrap();
    detectors_run_v1(pool).await.unwrap();
    let findings = detector_findings_v1(pool, machine).await.unwrap();
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].0, "DETERMINISTIC_TIMING");
    assert_eq!(findings[0].2, "SHADOW");
    assert!(detector_findings_v1(pool, human).await.unwrap().is_empty());
    assert!(cases(&store, machine).await.is_empty());

    // LIMITED_ENFORCEMENT asks for verification, which is not a punishment or a block.
    detector_set_stage_v1(pool, CODE, DetectorStage::Measure)
        .await
        .unwrap();
    detector_set_stage_v1(pool, CODE, DetectorStage::LimitedEnforcement)
        .await
        .unwrap();
    seed_ops(&store, second, 10_000, 0).await;
    detectors_run_v1(pool).await.unwrap();
    assert_eq!(
        cases(&store, second).await,
        vec![("VERIFY_REQUIRED".to_owned(), 0)]
    );
    assert!(
        enforcement_blocking_case_v1(pool, second, EnforcementGate::Automation)
            .await
            .unwrap()
            .is_none()
    );
    assert!(verification_needed_v1(pool, second).await.unwrap());

    // Failing the Discord challenge is recorded but is never a finding, case or rung.
    verification_start_v1(pool, second).await.unwrap();
    assert!(matches!(
        verification_start_v1(pool, second).await,
        Err(VerificationError::TooSoon)
    ));
    for expected in [
        AnswerOutcome::Wrong { attempts_left: 2 },
        AnswerOutcome::Wrong { attempts_left: 1 },
        AnswerOutcome::Failed,
    ] {
        assert_eq!(
            verification_answer_v1(pool, second, "-1").await.unwrap(),
            expected
        );
    }
    assert!(matches!(
        verification_answer_v1(pool, second, "5").await,
        Err(VerificationError::NoChallenge)
    ));
    assert!(verification_needed_v1(pool, second).await.unwrap());
    assert_eq!(cases(&store, second).await.len(), 1);
    assert_eq!(detector_findings_v1(pool, second).await.unwrap().len(), 1);
    sqlx::query("UPDATE verification_challenges SET created_at = created_at - interval '1 minute' WHERE discord_user_id = $1")
        .bind(i64::try_from(second).unwrap())
        .execute(pool)
        .await
        .unwrap();
    verification_start_v1(pool, second).await.unwrap();
    let expected: String = sqlx::query_scalar(
        "SELECT expected FROM verification_challenges WHERE discord_user_id = $1 AND state = 'PENDING'",
    )
    .bind(i64::try_from(second).unwrap())
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(
        verification_answer_v1(pool, second, &expected)
            .await
            .unwrap(),
        AnswerOutcome::Passed
    );
    assert!(!verification_needed_v1(pool, second).await.unwrap());

    // ACTIVE answers repeated findings with 15 min / 1 h / 24 h throttles, never beyond.
    detector_set_stage_v1(pool, CODE, DetectorStage::Active)
        .await
        .unwrap();
    seed_ops(&store, third, 10_000, 0).await;
    detectors_run_v1(pool).await.unwrap();
    assert_eq!(cases(&store, third).await.len(), 1);
    for round in 0..2 {
        sqlx::query("UPDATE detector_findings SET created_at = created_at - interval '7 hours' WHERE discord_user_id = $1")
            .bind(i64::try_from(third).unwrap())
            .execute(pool)
            .await
            .unwrap();
        detectors_run_v1(pool).await.unwrap();
        let levels = cases(&store, third).await;
        assert_eq!(
            levels,
            vec![("TEMP_THROTTLE".to_owned(), 0)],
            "round {round}"
        );
        assert!(
            enforcement_blocking_case_v1(pool, third, EnforcementGate::Automation)
                .await
                .unwrap()
                .is_some()
        );
    }
    assert!(
        enforcement_blocking_case_v1(pool, third, EnforcementGate::Commands)
            .await
            .unwrap()
            .is_none()
    );

    detector_set_stage_v1(pool, CODE, DetectorStage::Draft)
        .await
        .unwrap();
}

#[tokio::test]
async fn web_tier_tokens_are_bound_single_use_and_short_lived() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let (user, other) = (unique() + 1, unique() + 2);
    let issued = verification_issue_web_v1(pool, user, "AUTOMATION")
        .await
        .unwrap();
    let mut forged = issued.clone();
    forged.nonce = "guess".to_owned();
    assert!(matches!(
        verification_complete_web_v1(pool, user, "AUTOMATION", &forged).await,
        Err(VerificationError::Binding)
    ));
    assert!(matches!(
        verification_complete_web_v1(pool, other, "AUTOMATION", &issued).await,
        Err(VerificationError::Binding)
    ));
    assert!(matches!(
        verification_complete_web_v1(pool, user, "CHAT", &issued).await,
        Err(VerificationError::Binding)
    ));
    verification_complete_web_v1(pool, user, "AUTOMATION", &issued)
        .await
        .unwrap();
    assert!(matches!(
        verification_complete_web_v1(pool, user, "AUTOMATION", &issued).await,
        Err(VerificationError::Used)
    ));
    let old = verification_issue_web_v1(pool, user, "AUTOMATION")
        .await
        .unwrap();
    sqlx::query("UPDATE verification_challenges SET created_at = created_at - interval '10 minutes' WHERE id = $1")
        .bind(old.challenge_id)
        .execute(pool)
        .await
        .unwrap();
    let aged = graphite_services::WebChallenge {
        issued_at_unix_secs: old.issued_at_unix_secs - 600,
        ..old
    };
    assert!(
        verification_complete_web_v1(pool, user, "AUTOMATION", &aged)
            .await
            .is_err()
    );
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
