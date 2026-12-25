use graphite_services::{
    AnswerOutcome, DetectorError, DetectorStage, EnforcementGate, VerificationError,
    VerificationNeed, WebToken, detector_findings_v1, detector_set_stage_v1, detectors_run_v1,
    enforcement_blocking_case_v1, verification_answer_v1, verification_complete_web_v1,
    verification_issue_web_v1, verification_needed_v1, verification_open_web_v1,
    verification_start_v1,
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
    assert_eq!(need(pool, second).await, VerificationNeed::Text);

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
    assert_eq!(need(pool, second).await, VerificationNeed::Text);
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
    assert_eq!(need(pool, second).await, VerificationNeed::Nothing);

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

async fn need(pool: &sqlx::PgPool, user: u64) -> VerificationNeed {
    verification_needed_v1(pool, user, true).await.unwrap()
}

/// Moves the user's challenges into the past.
async fn age(pool: &sqlx::PgPool, user: u64, seconds: i32) {
    sqlx::query(
        "UPDATE verification_challenges SET created_at = created_at - make_interval(secs => $2) \
          WHERE discord_user_id = $1",
    )
    .bind(i64::try_from(user).unwrap())
    .bind(f64::from(seconds))
    .execute(pool)
    .await
    .unwrap();
}

async fn open_case(pool: &sqlx::PgPool, user: u64) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO enforcement_cases (discord_user_id, scope, reason, opened_by) \
         VALUES ($1, 'AUTOMATION', 'test', 0) RETURNING case_no",
    )
    .bind(i64::try_from(user).unwrap())
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn web_links_are_bound_single_use_and_short_lived() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let user = unique() + 1;
    let link = verification_issue_web_v1(pool, user).await.unwrap();
    assert_eq!(link.to_string().parse::<WebToken>().unwrap(), link);
    let secret = link.to_string().split_once('.').unwrap().1.to_owned();
    assert!(!format!("{link:?}").contains(&secret), "never in a log");
    let stored: String =
        sqlx::query_scalar("SELECT nonce FROM verification_challenges WHERE id = $1")
            .bind(link.challenge_id())
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(
        !stored.contains(&secret),
        "the database keeps only the hash"
    );
    // Neither a guess nor what the database holds opens the link.
    for nonce in ["0".repeat(64), stored] {
        let forged: WebToken = format!("{}.{nonce}", link.challenge_id()).parse().unwrap();
        assert!(matches!(
            verification_complete_web_v1(pool, &forged).await,
            Err(VerificationError::Binding)
        ));
    }
    for broken in ["", ".", "x.y", &link.challenge_id().to_string()] {
        assert!(broken.parse::<WebToken>().is_err(), "{broken}");
    }
    assert!(matches!(
        verification_issue_web_v1(pool, user).await,
        Err(VerificationError::TooSoon)
    ));

    // A new link withdraws the old one.
    age(pool, user, 20).await;
    let second = verification_issue_web_v1(pool, user).await.unwrap();
    assert!(matches!(
        verification_complete_web_v1(pool, &link).await,
        Err(VerificationError::Expired)
    ));
    for _ in 0..10 {
        verification_open_web_v1(pool, &second).await.unwrap();
    }
    assert!(matches!(
        verification_open_web_v1(pool, &second).await,
        Err(VerificationError::TooManyAttempts)
    ));
    verification_complete_web_v1(pool, &second).await.unwrap();
    assert!(matches!(
        verification_complete_web_v1(pool, &second).await,
        Err(VerificationError::Used)
    ));

    age(pool, user, 20).await;
    let old = verification_issue_web_v1(pool, user).await.unwrap();
    age(pool, user, 600).await;
    assert!(matches!(
        verification_open_web_v1(pool, &old).await,
        Err(VerificationError::Expired)
    ));
    assert!(matches!(
        verification_complete_web_v1(pool, &old).await,
        Err(VerificationError::Expired)
    ));
}

#[tokio::test]
async fn repeated_cases_need_the_web_page_and_text_never_replaces_it() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let user = unique() + 1;
    let id = i64::try_from(user).unwrap();
    assert_eq!(need(pool, user).await, VerificationNeed::Nothing);
    let first = open_case(pool, user).await;
    assert_eq!(need(pool, user).await, VerificationNeed::Text);

    // A first case that ended is a history, unless it ended in the player's favour.
    sqlx::query(
        "UPDATE enforcement_cases SET released_at = now(), released_by = 0 WHERE case_no = $1",
    )
    .bind(first)
    .execute(pool)
    .await
    .unwrap();
    open_case(pool, user).await;
    assert_eq!(need(pool, user).await, VerificationNeed::Web);
    assert_eq!(
        verification_needed_v1(pool, user, false).await.unwrap(),
        VerificationNeed::Text,
        "without a page, nobody is sent to one"
    );
    for (verdict, expected) in [
        ("NOT_GUILTY", VerificationNeed::Text),
        ("UNDER_REVIEW", VerificationNeed::Web),
    ] {
        sqlx::query("UPDATE enforcement_cases SET verdict = $2 WHERE case_no = $1")
            .bind(first)
            .bind(verdict)
            .execute(pool)
            .await
            .unwrap();
        assert_eq!(need(pool, user).await, expected, "{verdict}");
    }

    // The text question does not satisfy it.
    verification_start_v1(pool, user).await.unwrap();
    let answer: String = sqlx::query_scalar(
        "SELECT expected FROM verification_challenges WHERE discord_user_id = $1 AND tier = 'DISCORD'",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(
        verification_answer_v1(pool, user, &answer).await.unwrap(),
        AnswerOutcome::Passed
    );
    assert_eq!(need(pool, user).await, VerificationNeed::Web);
    let link = verification_issue_web_v1(pool, user).await.unwrap();
    verification_complete_web_v1(pool, &link).await.unwrap();
    assert_eq!(need(pool, user).await, VerificationNeed::Nothing);

    // Another text pass keeps the web pass, and a web pass ends after its day.
    age(pool, user, 20).await;
    verification_start_v1(pool, user).await.unwrap();
    let answer: String = sqlx::query_scalar(
        "SELECT expected FROM verification_challenges WHERE discord_user_id = $1 \
            AND tier = 'DISCORD' AND state = 'PENDING'",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap();
    verification_answer_v1(pool, user, &answer).await.unwrap();
    assert_eq!(need(pool, user).await, VerificationNeed::Nothing);
    sqlx::query(
        "UPDATE account_verifications SET web_verified_until = now() WHERE discord_user_id = $1",
    )
    .bind(id)
    .execute(pool)
    .await
    .unwrap();
    assert_eq!(need(pool, user).await, VerificationNeed::Web);
}

#[tokio::test]
async fn only_enforcing_findings_make_a_case_a_repeated_one() {
    let Some(store) = test_store().await else {
        return;
    };
    let pool = store.pool();
    let user = unique() + 1;
    open_case(pool, user).await;
    for (stage, expected) in [
        ("SHADOW", VerificationNeed::Text),
        ("SHADOW", VerificationNeed::Text),
        ("LIMITED_ENFORCEMENT", VerificationNeed::Text),
        ("LIMITED_ENFORCEMENT", VerificationNeed::Web),
    ] {
        sqlx::query(
            "INSERT INTO detector_findings (code, rule_version, stage, discord_user_id, signal, \
                 explanation, observed) VALUES ($1, 1, $2, $3, 'TEST', 'test', '{}')",
        )
        .bind(CODE)
        .bind(stage)
        .bind(i64::try_from(user).unwrap())
        .execute(pool)
        .await
        .unwrap();
        assert_eq!(need(pool, user).await, expected, "{stage}");
    }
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
