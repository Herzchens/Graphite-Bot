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

/// A player created `age_days` days ago.
async fn seed_player(store: &PgStore, user: u64, age_days: i32) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO players (id, discord_user_id, created_at) \
         VALUES ($1, $2, now() - ($3::int * interval '1 day'))",
    )
    .bind(id)
    .bind(i64::try_from(user).unwrap())
    .bind(age_days)
    .execute(store.pool())
    .await
    .unwrap();
    id
}

async fn seed_pay(store: &PgStore, sender: Uuid, recipient: Uuid) {
    let operation_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO operations (id, external_request_key, actor_discord_user_id, player_id, kind, \
                state, policy_version, request_hash, rng_root) \
         VALUES ($1, $2, (SELECT discord_user_id FROM players WHERE id = $3), $3, 'PAY', \
                 'COMMITTED', 1, $4, $5)",
    )
    .bind(operation_id)
    .bind(format!("test:funnel:{operation_id}"))
    .bind(sender)
    .bind([1_u8; 32].as_slice())
    .bind([2_u8; 32].as_slice())
    .execute(store.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO player_pay_transfers (operation_id, sender_id, recipient_id, amount) \
         VALUES ($1, $2, $3, 100)",
    )
    .bind(operation_id)
    .bind(sender)
    .bind(recipient)
    .execute(store.pool())
    .await
    .unwrap();
}

#[tokio::test]
async fn the_economy_funnel_detector_needs_five_fresh_senders_and_only_requests_verification() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let base = unique();
    let (funnel, veterans, few) = (base + 10, base + 11, base + 12);
    let (funnel_id, veterans_id, few_id) = (
        seed_player(&store, funnel, 0).await,
        seed_player(&store, veterans, 0).await,
        seed_player(&store, few, 0).await,
    );
    for index in 0..5 {
        let fresh = seed_player(&store, base + 20 + index, 1).await;
        seed_pay(&store, fresh, funnel_id).await;
        // The same number of senders, but long-established accounts: not a fresh funnel.
        let old = seed_player(&store, base + 40 + index, 60).await;
        seed_pay(&store, old, veterans_id).await;
        if index < 4 {
            let fresh = seed_player(&store, base + 60 + index, 1).await;
            seed_pay(&store, fresh, few_id).await;
        }
    }
    let code = "ECONOMY_FUNNEL";
    detector_set_stage_v1(pool, code, DetectorStage::Draft)
        .await
        .unwrap();
    detectors_run_v1(pool).await.unwrap();
    assert!(
        detector_findings_v1(pool, funnel).await.unwrap().is_empty(),
        "DRAFT does not run"
    );

    // SHADOW and MEASURE only record.
    detector_set_stage_v1(pool, code, DetectorStage::Shadow)
        .await
        .unwrap();
    detectors_run_v1(pool).await.unwrap();
    let findings = detector_findings_v1(pool, funnel).await.unwrap();
    // Other tests also run the global pass, so a concurrent run may record a duplicate.
    assert!(!findings.is_empty());
    assert!(findings.iter().all(|f| f.0 == "FRESH_ACCOUNT_FUNNEL"));
    assert!(cases(&store, funnel).await.is_empty());
    assert!(
        detector_findings_v1(pool, veterans)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(detector_findings_v1(pool, few).await.unwrap().is_empty());

    // LIMITED_ENFORCEMENT requests verification for the recipient and nothing more.
    detector_set_stage_v1(pool, code, DetectorStage::Measure)
        .await
        .unwrap();
    detector_set_stage_v1(pool, code, DetectorStage::LimitedEnforcement)
        .await
        .unwrap();
    sqlx::query("DELETE FROM detector_findings WHERE discord_user_id = $1")
        .bind(i64::try_from(funnel).unwrap())
        .execute(pool)
        .await
        .unwrap();
    detectors_run_v1(pool).await.unwrap();
    assert_eq!(
        cases(&store, funnel).await,
        vec![("VERIFY_REQUIRED".to_string(), 0)]
    );
    assert!(cases(&store, veterans).await.is_empty());
    detector_set_stage_v1(pool, code, DetectorStage::Draft)
        .await
        .unwrap();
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

    // However many people play, every one of them is looked at.
    let crowd = i64::try_from(base + 100).unwrap();
    sqlx::query(
        "INSERT INTO operations (id, external_request_key, actor_discord_user_id, kind, state, \
                policy_version, request_hash, rng_root, created_at) \
         SELECT gen_random_uuid(), 'test:crowd:' || ($1 + who) || ':' || nth, $1 + who, \
                'MANUAL_MINING', 'COMMITTED', 1, decode(repeat('01', 32), 'hex'), \
                decode(repeat('02', 32), 'hex'), clock_timestamp() - make_interval(secs => \
                    60 + 10 * nth + CASE WHEN who < 20 THEN 0 ELSE nth * nth * 7919 % 1000 / 200.0 END) \
           FROM generate_series(0, 399) who, generate_series(1, 35) nth",
    )
    .bind(crowd)
    .execute(pool)
    .await
    .unwrap();
    detectors_run_v1(pool).await.unwrap();
    let mut seen: Vec<i64> = sqlx::query_scalar(
        "SELECT discord_user_id - $1 FROM detector_findings \
          WHERE discord_user_id BETWEEN $1 AND $1 + 399 ORDER BY 1",
    )
    .bind(crowd)
    .fetch_all(pool)
    .await
    .unwrap();
    seen.dedup();
    assert_eq!(seen, (0..20).collect::<Vec<i64>>());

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
async fn a_fresh_account_paid_by_a_sanctioned_one_is_asked_to_verify() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let code = "SANCTION_EVASION";
    let base = unique();
    let (guilty, accused) = (base + 70, base + 71);
    let guilty_id = seed_player(&store, guilty, 60).await;
    let accused_id = seed_player(&store, accused, 60).await;
    for (user, level, verdict) in [
        (guilty, "CONFIRMED_SANCTION", "GUILTY"),
        (accused, "HARD_FREEZE_REVIEW", "UNDER_REVIEW"),
    ] {
        sqlx::query(
            "INSERT INTO enforcement_cases (discord_user_id, scope, level, verdict, reason, \
                    opened_by, verdict_at) \
             VALUES ($1, 'ECONOMY', $2, $3, 'test', 1, clock_timestamp())",
        )
        .bind(i64::try_from(user).unwrap())
        .bind(level)
        .bind(verdict)
        .execute(pool)
        .await
        .unwrap();
    }
    // Only the first one is new, got enough, and got it from somebody found guilty.
    let (evader, old, little, unproven) = (base + 72, base + 73, base + 74, base + 75);
    for (user, age, sender, amount) in [
        (evader, 1, guilty_id, 20_000_i64),
        (old, 60, guilty_id, 20_000),
        (little, 1, guilty_id, 100),
        (unproven, 1, accused_id, 20_000),
    ] {
        let id = seed_player(&store, user, age).await;
        seed_pay(&store, sender, id).await;
        sqlx::query("UPDATE player_pay_transfers SET amount = $2 WHERE recipient_id = $1")
            .bind(id)
            .bind(amount)
            .execute(pool)
            .await
            .unwrap();
    }
    // In one step: the other tests run every rule too, and one that saw the account in SHADOW would
    // leave nothing new for this pass.
    sqlx::query("UPDATE detector_rules SET stage = 'LIMITED_ENFORCEMENT' WHERE code = $1")
        .bind(code)
        .execute(pool)
        .await
        .unwrap();
    detectors_run_v1(pool).await.unwrap();
    detector_set_stage_v1(pool, code, DetectorStage::Draft)
        .await
        .unwrap();
    let findings = detector_findings_v1(pool, evader).await.unwrap();
    assert_eq!(findings[0].0, "PAID_BY_SANCTIONED_ACCOUNT");
    assert_eq!(
        cases(&store, evader).await,
        vec![("VERIFY_REQUIRED".to_string(), 0)]
    );
    for user in [old, little, unproven] {
        assert!(detector_findings_v1(pool, user).await.unwrap().is_empty());
        assert!(cases(&store, user).await.is_empty());
    }
}

#[tokio::test]
async fn circular_transfers_and_balance_drift_only_request_review() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let base = unique();
    let (a, b) = (base + 10, base + 11);
    let a_id = seed_player(&store, a, 60).await;
    let b_id = seed_player(&store, b, 60).await;
    for _ in 0..2 {
        seed_pay(&store, a_id, b_id).await;
        seed_pay(&store, b_id, a_id).await;
    }
    sqlx::query("UPDATE player_pay_transfers SET amount = 20000 WHERE sender_id IN ($1, $2)")
        .bind(a_id)
        .bind(b_id)
        .execute(pool)
        .await
        .unwrap();
    // Money without a single posting.
    sqlx::query(
        "INSERT INTO player_balances (player_id, wallet) VALUES ($1, 5) \
                 ON CONFLICT (player_id) DO UPDATE SET wallet = 5, updated_at = now()",
    )
    .bind(a_id)
    .execute(pool)
    .await
    .unwrap();
    for code in ["CIRCULAR_TRANSFER", "LEDGER_ANOMALY"] {
        detector_set_stage_v1(pool, code, DetectorStage::Shadow)
            .await
            .unwrap();
    }
    detectors_run_v1(pool).await.unwrap();
    let signals: Vec<String> = detector_findings_v1(pool, a)
        .await
        .unwrap()
        .into_iter()
        .map(|finding| finding.0)
        .collect();
    assert!(signals.contains(&"CIRCULAR_TRANSFER".to_owned()));
    assert!(signals.contains(&"BALANCE_DRIFT".to_owned()));
    assert!(cases(&store, a).await.is_empty(), "SHADOW only records");
    for code in ["CIRCULAR_TRANSFER", "LEDGER_ANOMALY"] {
        detector_set_stage_v1(pool, code, DetectorStage::Draft)
            .await
            .unwrap();
    }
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
    let store = PgStore::connect_with(&database_url, 1).await.unwrap();
    store.migrate().await.unwrap();
    Some(store)
}
