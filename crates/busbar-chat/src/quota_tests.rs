use super::*;

fn time() -> DateTime<Utc> {
    DateTime::from_timestamp(1_767_225_600, 0).unwrap_or(DateTime::UNIX_EPOCH)
}

#[test]
fn expiry_scores_cover_longest_window_fallback_and_ordering() {
    let now = time();
    let soon = now + Duration::hours(48);
    let later = now + Duration::hours(144);
    let near = score_expiry_first(
        &[QuotaWindow {
            name: "weekly".into(),
            remaining_percentage: Some(50.0),
            reset_at: Some(soon),
            ..QuotaWindow::default()
        }],
        now,
    )
    .unwrap_or_default();
    let far = score_expiry_first(
        &[QuotaWindow {
            name: "weekly".into(),
            remaining_percentage: Some(50.0),
            reset_at: Some(later),
            ..QuotaWindow::default()
        }],
        now,
    )
    .unwrap_or_default();
    assert!((near - (0.5 / 48.0)).abs() < 1e-9 && near > far);
    let nested = [
        QuotaWindow {
            name: "session".into(),
            remaining_percentage: Some(100.0),
            reset_at: Some(now + Duration::hours(3)),
            ..QuotaWindow::default()
        },
        QuotaWindow {
            name: "weekly".into(),
            remaining_percentage: Some(60.0),
            reset_at: Some(now + Duration::hours(120)),
            ..QuotaWindow::default()
        },
    ];
    assert!((score_expiry_first(&nested, now).unwrap_or_default() - 0.005).abs() < 1e-9);
    let imminent = [QuotaWindow {
        name: "weekly".into(),
        remaining_percentage: Some(50.0),
        reset_at: Some(now + Duration::seconds(90)),
        ..QuotaWindow::default()
    }];
    assert!((score_expiry_first(&imminent, now).unwrap_or_default() - 2.0).abs() < 1e-9);
    assert_eq!(
        score_expiry_first(
            &[QuotaWindow {
                name: "unlimited".into(),
                unlimited: true,
                ..QuotaWindow::default()
            }],
            now
        ),
        None
    );
    assert_eq!(
        score_expiry_first(
            &[QuotaWindow {
                name: "week".into(),
                remaining_percentage: Some(0.0),
                ..QuotaWindow::default()
            }],
            now
        ),
        Some(0.0)
    );
    assert_eq!(
        score_expiry_first(
            &[QuotaWindow {
                name: "week".into(),
                used: Some(25.0),
                total: Some(100.0),
                ..QuotaWindow::default()
            }],
            now
        ),
        Some(0.75)
    );
    let models = ["a".into(), "b".into(), "c".into(), "d".into()];
    let scores = HashMap::from([
        ("a".into(), Some(2.0)),
        ("b".into(), None),
        ("c".into(), Some(0.0)),
        ("d".into(), Some(5.0)),
    ]);
    assert_eq!(
        order_by_expiry_scores(&models, &scores),
        ["d", "a", "b", "c"]
    );
}

#[test]
fn expiry_scoring_handles_session_priority_and_reset_fallbacks() {
    let now = time();
    let session = now + Duration::hours(3);
    let week = now + Duration::hours(120);
    assert_eq!(
        score_expiry_first(
            &[
                QuotaWindow {
                    name: "session".into(),
                    remaining_percentage: Some(100.0),
                    reset_at: Some(session),
                    ..QuotaWindow::default()
                },
                QuotaWindow {
                    name: "weekly".into(),
                    remaining_percentage: Some(60.0),
                    reset_at: Some(week),
                    ..QuotaWindow::default()
                },
            ],
            now
        ),
        Some(0.005)
    );
    assert_eq!(
        score_expiry_first(
            &[QuotaWindow {
                name: "monthly".into(),
                remaining_percentage: Some(25.0),
                ..QuotaWindow::default()
            }],
            now
        ),
        Some(0.25)
    );
}

#[test]
fn quota_connection_parser_includes_cooldown_as_exhausted_window() {
    let connection = busbar_db::repo::ProviderConnection {
        id: "conn".into(),
        provider: "openai".into(),
        auth_type: "api-key".into(),
        name: None,
        email: None,
        priority: None,
        is_active: 1,
        data: serde_json::json!({"rateLimitedUntil":"2026-01-01T01:00:00Z","quotas":{"weekly":{"remainingPercentage":50.0}}}).to_string(),
        last_used_at: None,
        consecutive_use_count: None,
        expires_at: None,
        expiry_type: None,
        alert_days: None,
        last_checked: None,
        note: None,
        created_at: String::new(),
        updated_at: String::new(),
        extra: Default::default(),
    };
    let now = DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let windows = super::cached_connection_quota_windows(&connection, now);
    assert_eq!(score_expiry_first(&windows, now), Some(0.0));
}

#[test]
fn expiry_cache_clear_is_idempotent() {
    clear_expiry_first_cache();
    clear_provider_quota_cache();
    clear_expiry_first_cache();
    clear_provider_quota_cache();
}

#[test]
fn same_reset_rejects_zero_reset_timestamps() {
    let at = DateTime::from_timestamp(1_767_225_600, 0).unwrap_or(DateTime::UNIX_EPOCH);
    assert!(!same_reset(DateTime::UNIX_EPOCH, at));
    assert!(!same_reset(at, DateTime::UNIX_EPOCH));
}

#[test]
fn expiry_score_ignores_unlimited_and_invalid_windows_and_clamps_counts() {
    let now = time();
    let reset = now + Duration::hours(4);
    assert_eq!(
        score_expiry_first(
            &[
                QuotaWindow {
                    name: "unlimited".into(),
                    unlimited: true,
                    remaining_percentage: Some(0.0),
                    ..QuotaWindow::default()
                },
                QuotaWindow {
                    name: "invalid".into(),
                    remaining_percentage: Some(f64::NAN),
                    ..QuotaWindow::default()
                },
            ],
            now
        ),
        None
    );
    assert_eq!(
        score_expiry_first(
            &[QuotaWindow {
                name: "weekly".into(),
                used: Some(120.0),
                total: Some(100.0),
                reset_at: Some(reset),
                ..QuotaWindow::default()
            }],
            now
        ),
        Some(0.0)
    );
}

#[test]
fn burn_estimator_accumulates_smooths_rebases_and_scopes() {
    let metrics = Metrics::default();
    let start = time();
    let reset = start + Duration::days(7);
    assert!(metrics.observe("conn/week", 80.0, reset, start).is_none());
    assert!(
        metrics
            .observe("conn/week", 79.9, reset, start + Duration::minutes(2))
            .is_none()
    );
    let rate = metrics
        .observe("conn/week", 79.7, reset, start + Duration::minutes(3))
        .unwrap();
    assert!((rate.fraction_per_hour - 0.06).abs() < 0.0001);
    assert!(
        metrics
            .observe("conn/week", 79.8, reset, start + Duration::minutes(4))
            .is_some()
    );
    assert!(metrics.rates_for("conn").contains_key("week"));
    assert!(
        metrics
            .observe(
                "conn/week",
                90.0,
                reset + Duration::days(7),
                start + Duration::minutes(5)
            )
            .is_none()
    );
    assert!(metrics.rates_for("conn").is_empty());
    assert!(!same_reset(reset, reset + Duration::minutes(2)));
    assert!(metrics.observe("", 10.0, reset, start).is_none());
    assert!(
        metrics
            .observe("conn/week", f64::NAN, reset, start)
            .is_none()
    );
}

fn burn_reset() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-17T23:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn burn_base() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-17T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

// go: internal/quota/burn_test.go::TestUpdateProducesRateFromMeasurableDrop
#[test]
fn update_produces_rate_from_measurable_drop() {
    let (base, reset) = (burn_base(), burn_reset());
    let m = Metrics::default();
    assert!(m.observe("k", 50.0, reset, base).is_none());
    let rate = m
        .observe("k", 40.0, reset, base + Duration::hours(2))
        .unwrap();
    assert!((rate.fraction_per_hour - 0.05).abs() < 1e-9);
    assert_eq!(rate.reset_at, reset);
    assert_eq!(rate.observed_at, base + Duration::hours(2));
}

// go: internal/quota/burn_test.go::TestUpdateAccumulatesSubNoiseDrops
#[test]
fn update_accumulates_sub_noise_drops() {
    let (base, reset) = (burn_base(), burn_reset());
    let m = Metrics::default();
    assert!(m.observe("k", 50.0, reset, base).is_none());
    assert!(
        m.observe("k", 49.9, reset, base + Duration::minutes(5))
            .is_none()
    );
    let obs = m.state.lock().observations["k"];
    assert_eq!(obs.observed_at, base);
    assert_eq!(obs.remaining_percentage, 50.0);
    let rate = m
        .observe("k", 49.0, reset, base + Duration::hours(1))
        .unwrap();
    assert!((rate.fraction_per_hour - 0.01).abs() < 1e-9);
}

// go: internal/quota/burn_test.go::TestUpdateDropsYoungSamples
#[test]
fn update_drops_young_samples() {
    let (base, reset) = (burn_base(), burn_reset());
    let m = Metrics::default();
    m.observe("k", 50.0, reset, base);
    assert!(
        m.observe("k", 40.0, reset, base + Duration::seconds(30))
            .is_none()
    );
    let obs = m.state.lock().observations["k"];
    assert!(obs.observed_at == base && obs.remaining_percentage == 50.0);
}

// go: internal/quota/burn_test.go::TestUpdateCapsFractionPerHour
#[test]
fn update_caps_fraction_per_hour() {
    let (base, reset) = (burn_base(), burn_reset());
    let m = Metrics {
        min_sample_age: Duration::seconds(1),
        ..Metrics::default()
    };
    m.observe("k", 90.0, reset, base);
    let rate = m
        .observe("k", 40.0, reset, base + Duration::seconds(15))
        .unwrap();
    assert_eq!(rate.fraction_per_hour, MAX_BURN_FRACTION_PER_HOUR);
}

// go: internal/quota/burn_test.go::TestUpdateSmoothsWithPriorRate
#[test]
fn update_smooths_with_prior_rate() {
    let (base, reset) = (burn_base(), burn_reset());
    let m = Metrics::default();
    m.observe("k", 50.0, reset, base);
    let first = m
        .observe("k", 40.0, reset, base + Duration::hours(2))
        .unwrap();
    assert!((first.fraction_per_hour - 0.05).abs() < 1e-9);
    assert!(
        m.observe("k", 30.0, reset, base + Duration::hours(4))
            .is_some()
    );
    let third = m
        .observe("k", 10.0, reset, base + Duration::hours(6))
        .unwrap();
    let want = first.fraction_per_hour * 0.5 + 0.1 * 0.5;
    assert!((third.fraction_per_hour - want).abs() < 1e-9);
}

// go: internal/quota/burn_test.go::TestUpdateRebaselinesOnResetChange
#[test]
fn update_rebaselines_on_reset_change() {
    let (base, reset) = (burn_base(), burn_reset());
    let new_reset = reset + Duration::hours(24);
    let m = Metrics::default();
    m.observe("k", 50.0, reset, base);
    assert!(
        m.observe("k", 40.0, reset, base + Duration::hours(2))
            .is_some()
    );
    assert!(
        m.observe("k", 30.0, new_reset, base + Duration::hours(3))
            .is_none()
    );
    let state = m.state.lock();
    let obs = state.observations["k"];
    assert!(obs.remaining_percentage == 30.0 && obs.observed_at == base + Duration::hours(3));
    assert!(!state.rates.contains_key("k"));
}

// go: internal/quota/burn_test.go::TestUpdateToleratesResetSkew
#[test]
fn update_tolerates_reset_skew() {
    let (base, reset) = (burn_base(), burn_reset());
    let m = Metrics::default();
    m.observe("k", 50.0, reset, base);
    let rate = m
        .observe(
            "k",
            40.0,
            reset + Duration::seconds(45),
            base + Duration::hours(2),
        )
        .unwrap();
    assert!((rate.fraction_per_hour - 0.05).abs() < 1e-9);
}

// go: internal/quota/burn_test.go::TestUpdateRebaselinesOnQuotaIncrease
#[test]
fn update_rebaselines_on_quota_increase() {
    let (base, reset) = (burn_base(), burn_reset());
    let m = Metrics::default();
    m.observe("k", 50.0, reset, base);
    assert!(
        m.observe("k", 40.0, reset, base + Duration::hours(2))
            .is_some()
    );
    assert!(
        m.observe("k", 60.0, reset, base + Duration::hours(3))
            .is_none()
    );
    let state = m.state.lock();
    assert_eq!(state.observations["k"].remaining_percentage, 60.0);
    assert!(!state.rates.contains_key("k"));
}

// go: internal/quota/burn_test.go::TestUpdateCarriesRateThroughSubNoiseSamples
#[test]
fn update_carries_rate_through_sub_noise_samples() {
    let (base, reset) = (burn_base(), burn_reset());
    let m = Metrics::default();
    m.observe("k", 50.0, reset, base);
    let prior = m
        .observe("k", 40.0, reset, base + Duration::hours(2))
        .unwrap();
    let got = m
        .observe(
            "k",
            39.9,
            reset,
            base + Duration::hours(2) + Duration::minutes(1),
        )
        .unwrap();
    assert_eq!(got, prior);
    assert_eq!(m.state.lock().observations["k"].remaining_percentage, 40.0);
}

// go: internal/quota/burn_test.go::TestUpdateIgnoresUnusableReadings
#[test]
fn update_ignores_unusable_readings() {
    let (base, reset) = (burn_base(), burn_reset());
    let m = Metrics::default();
    assert!(m.observe("k", f64::NAN, reset, base).is_none());
    assert!(m.observe("k", f64::INFINITY, reset, base).is_none());
    assert!(m.observe("k", 50.0, DateTime::UNIX_EPOCH, base).is_none());
    assert!(m.observe("", 50.0, reset, base).is_none());
    let state = m.state.lock();
    assert!(state.observations.is_empty() && state.rates.is_empty());
}

// go: internal/quota/burn_test.go::TestRatesForScopesByConnection
#[test]
fn rates_for_scopes_by_connection() {
    reset();
    let (base, reset_at) = (burn_base(), burn_reset());
    observe("conn-a/session", 50.0, reset_at, base);
    observe("conn-a/session", 40.0, reset_at, base + Duration::hours(2));
    observe("conn-b/session", 50.0, reset_at, base);
    let rates = rates_for("conn-a");
    assert_eq!(rates.len(), 1);
    assert!(rates["session"].fraction_per_hour > 0.0);
    assert!(rates_for("conn-b").is_empty());
    assert!(rates_for("conn-c").is_empty());
    reset();
}

// go: internal/quota/burn_test.go::TestSameResetBoundaries
#[test]
fn same_reset_boundaries() {
    let at = DateTime::parse_from_rfc3339("2026-12-17T20:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    assert!(same_reset(at, at + Duration::seconds(60)));
    assert!(!same_reset(at, at + Duration::seconds(61)));
    assert!(!same_reset(at, DateTime::UNIX_EPOCH));
    assert!(!same_reset(DateTime::UNIX_EPOCH, at));
}

fn expiry_now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn window(name: &str, remaining: Option<f64>, reset: Option<DateTime<Utc>>) -> QuotaWindow {
    QuotaWindow {
        name: name.into(),
        remaining_percentage: remaining,
        reset_at: reset,
        ..QuotaWindow::default()
    }
}

// go: internal/handlers/chat/expiry_first_test.go::TestScoreExpiryFirstQuotas_NearerResetWins
#[test]
fn score_expiry_first_quotas_nearer_reset_wins() {
    let now = expiry_now();
    let near = score_expiry_first(
        &[window(
            "weekly",
            Some(50.0),
            Some(now + Duration::hours(48)),
        )],
        now,
    )
    .expect("near score");
    let far = score_expiry_first(
        &[window(
            "weekly",
            Some(50.0),
            Some(now + Duration::hours(144)),
        )],
        now,
    )
    .expect("far score");
    assert!(near > far, "near={near} far={far}");
    assert!((near - 0.5 / 48.0).abs() < 1e-9);
}

// go: internal/handlers/chat/expiry_first_test.go::TestScoreExpiryFirstQuotas_SessionResetIgnoredWhenLongerResetExists
#[test]
fn score_expiry_first_quotas_session_reset_ignored_when_longer_reset_exists() {
    let now = expiry_now();
    let score = score_expiry_first(
        &[
            window("session", Some(100.0), Some(now + Duration::hours(3))),
            window("weekly", Some(60.0), Some(now + Duration::hours(120))),
        ],
        now,
    )
    .expect("score");
    assert!((score - 0.6 / 120.0).abs() < 1e-9);
}

// go: internal/handlers/chat/expiry_first_test.go::TestScoreExpiryFirstQuotas_SessionResetUsedWhenOnlyWindow
#[test]
fn score_expiry_first_quotas_session_reset_used_when_only_window() {
    let now = expiry_now();
    let score = score_expiry_first(
        &[window(
            "session (5h)",
            Some(80.0),
            Some(now + Duration::hours(5)),
        )],
        now,
    )
    .expect("score");
    assert!((score - 0.8 / 5.0).abs() < 1e-9);
}

// go: internal/handlers/chat/expiry_first_test.go::TestScoreExpiryFirstQuotas_MinHoursFloor
#[test]
fn score_expiry_first_quotas_min_hours_floor() {
    let now = expiry_now();
    let score = score_expiry_first(
        &[window(
            "weekly",
            Some(50.0),
            Some(now + Duration::seconds(90)),
        )],
        now,
    )
    .expect("score");
    assert!((score - 0.5 / EXPIRY_FIRST_MIN_HOURS).abs() < 1e-9);
}

// go: internal/handlers/chat/expiry_first_test.go::TestScoreExpiryFirstQuotas_ExhaustedWindowScoresZero
#[test]
fn score_expiry_first_quotas_exhausted_window_scores_zero() {
    let now = expiry_now();
    let reset = Some(now + Duration::hours(72));
    let score = score_expiry_first(
        &[
            window("weekly", Some(70.0), reset),
            window("session", Some(0.0), reset),
        ],
        now,
    );
    assert_eq!(score, Some(0.0));
}

// go: internal/handlers/chat/expiry_first_test.go::TestScoreExpiryFirstQuotas_NoWindowsReturnsNil
#[test]
fn score_expiry_first_quotas_no_windows_returns_nil() {
    let now = expiry_now();
    assert_eq!(score_expiry_first(&[], now), None);
    let unlimited = QuotaWindow {
        name: "unlimited".into(),
        unlimited: true,
        ..QuotaWindow::default()
    };
    assert_eq!(score_expiry_first(&[unlimited], now), None);
}

// go: internal/handlers/chat/expiry_first_test.go::TestScoreExpiryFirstQuotas_NoResetFallsBackToLeftover
#[test]
fn score_expiry_first_quotas_no_reset_falls_back_to_leftover() {
    let now = expiry_now();
    let score = score_expiry_first(&[window("monthly", Some(25.0), None)], now).expect("score");
    assert!((score - 0.25).abs() < 1e-9);
}

// go: internal/handlers/chat/expiry_first_test.go::TestScoreExpiryFirstQuotas_DerivesFractionFromCounts
#[test]
fn score_expiry_first_quotas_derives_fraction_from_counts() {
    let now = expiry_now();
    let counted = QuotaWindow {
        name: "weekly".into(),
        used: Some(25.0),
        total: Some(100.0),
        reset_at: Some(now + Duration::hours(24)),
        ..QuotaWindow::default()
    };
    let score = score_expiry_first(&[counted], now).expect("score");
    assert!((score - 0.75 / 24.0).abs() < 1e-9);
}

// go: internal/handlers/chat/expiry_first_test.go::TestOrderByExpiryFirstScores_Ordering
#[test]
fn order_by_expiry_first_scores_ordering() {
    let models: Vec<String> = ["modelA", "modelB", "modelC", "modelD"]
        .map(str::to_owned)
        .to_vec();
    let scores = HashMap::from([
        ("modelA".to_owned(), Some(2.0)),
        ("modelB".to_owned(), None),
        ("modelC".to_owned(), Some(0.0)),
        ("modelD".to_owned(), Some(5.0)),
    ]);
    assert_eq!(
        order_by_expiry_scores(&models, &scores),
        ["modelD", "modelA", "modelB", "modelC"]
    );
}

fn temp_repo() -> (tempfile::NamedTempFile, busbar_db::repo::Repo) {
    let file = tempfile::NamedTempFile::new().expect("temp db");
    let db = busbar_db::Db::open(file.path()).expect("open db");
    busbar_db::schema::ensure_core_schema(&db).expect("schema");
    (file, busbar_db::repo::Repo::new(db))
}

// go: internal/handlers/chat/expiry_first_test.go::TestApplyExpiryFirstRouting_SoonestResetFirst
#[test]
fn apply_expiry_first_routing_soonest_reset_first() {
    clear_expiry_first_cache();
    let (_file, repo) = temp_repo();
    // Relative to now: a fixed date stops ordering anything once it passes.
    let now = Utc::now();
    let far = (now + Duration::hours(192)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let near = (now + Duration::hours(48)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    for (id, provider, name, reset) in [
        ("conn-oa", "openai", "OA far reset", &far),
        ("conn-ds", "deepseek", "DS near reset", &near),
    ] {
        let data =
            serde_json::json!({"quotas":{"weekly":{"remainingPercentage":50,"resetAt":reset}}});
        repo.create_provider_connection(
            id,
            provider,
            "apikey",
            name,
            Some(1),
            data.as_object().unwrap(),
        )
        .expect("seed connection");
    }
    let models = vec![
        "openai/gpt-4o".to_owned(),
        "deepseek/deepseek-chat".to_owned(),
    ];
    let scores = provider_expiry_scores(&repo, &models, now);
    let ordered = order_by_expiry_scores(&models, &scores);
    assert_eq!(ordered.len(), 2);
    assert_eq!(ordered[0], "deepseek/deepseek-chat");
}

fn at(offset: Duration) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-05T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
        + offset
}

fn combo_window(remaining: i64, renews: Option<Duration>, has_quota: bool) -> ComboWindow {
    ComboWindow {
        remaining,
        renews_at: renews.map_or(DateTime::UNIX_EPOCH, at),
        has_quota,
        ..ComboWindow::default()
    }
}

fn names(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

// go: internal/handlers/chat/combo_window_test.go::TestOrderMembersByPace
#[test]
fn order_members_by_pace() {
    let now = at(Duration::zero());
    let windows = HashMap::from([
        (
            "a/fast".to_owned(),
            combo_window(900, Some(Duration::hours(5)), true),
        ),
        (
            "b/slow".to_owned(),
            combo_window(1000, Some(Duration::days(7)), true),
        ),
        (
            "c/empty".to_owned(),
            combo_window(0, Some(Duration::hours(1)), true),
        ),
        ("d/none".to_owned(), combo_window(10, None, false)),
    ]);
    let got = order_by_window(
        &names(&["a/fast", "b/slow", "c/empty", "d/none"]),
        &windows,
        now,
        false,
    );
    assert_eq!(got[0], "a/fast", "900 left, renews in 5h");
    assert_eq!(got[1], "b/slow");
    assert!(got[2] == "c/empty" || got[3] == "d/none", "{got:?}");
}

// go: internal/handlers/chat/combo_window_test.go::TestOrderMembersBySmart
#[test]
fn order_members_by_smart() {
    let now = at(Duration::zero());
    let windows = HashMap::from([
        (
            "a/soon".to_owned(),
            combo_window(100, Some(Duration::hours(2)), true),
        ),
        (
            "b/later".to_owned(),
            combo_window(10000, Some(Duration::hours(48)), true),
        ),
        (
            "c/spent".to_owned(),
            combo_window(0, Some(Duration::hours(1)), true),
        ),
        ("d/free".to_owned(), combo_window(5, None, false)),
        ("e/nodate".to_owned(), combo_window(50, None, true)),
    ]);
    let members = names(&["b/later", "a/soon", "c/spent", "d/free", "e/nodate"]);
    let got = order_by_window(&members, &windows, now, true);
    assert_eq!(got[0], "a/soon", "renews soonest, quota left");
    assert_eq!(got[1], "b/later");
}

// go: internal/handlers/chat/combo_window_test.go::TestWindowOrderingLeavesAWindowlessComboAlone
#[test]
fn window_ordering_leaves_a_windowless_combo_alone() {
    let members = names(&["a/1", "b/2", "c/3"]);
    let now = at(Duration::zero());
    assert_eq!(
        order_by_window(&members, &HashMap::new(), now, false),
        members
    );
    assert_eq!(
        order_by_window(&members, &HashMap::new(), now, true),
        members
    );
    // A quota with no known renewal has no window to rank.
    let windows = HashMap::from([("a/1".to_owned(), combo_window(500, None, true))]);
    assert_eq!(order_by_window(&members, &windows, now, false), members);
}

// go: internal/handlers/chat/combo_window_test.go::TestRemainingPerHourPinsTheComparable
#[test]
fn remaining_per_hour_pins_the_comparable() {
    let now = at(Duration::zero());
    let soon = combo_window(200, Some(Duration::minutes(30)), true);
    assert!(
        soon.remaining_per_hour(now) >= 200.0,
        "{}",
        soon.remaining_per_hour(now)
    );
    let rich = combo_window(9000, Some(Duration::hours(5)), true);
    let poor = combo_window(900, Some(Duration::hours(5)), true);
    assert!(rich.remaining_per_hour(now) > poor.remaining_per_hour(now));
}

// go: internal/handlers/chat/combo_window_test.go::TestComboWindowForReadsOnlyWhatIsThere
#[test]
fn combo_window_for_reads_only_what_is_there() {
    use busbar_db::repo::ProviderLimits;
    let now = at(Duration::zero());
    let limits = |token_quota, expires: &str| ProviderLimits {
        token_quota,
        contract_expires_at: expires.into(),
        ..ProviderLimits::default()
    };
    assert!(!combo_window_for(&limits(0, ""), now).usable());
    let configured = combo_window_for(&limits(1000, "2026-12-05T18:00:00Z"), now);
    assert!(configured.usable() && configured.remaining == 1000);
    assert!(!combo_window_for(&limits(1000, "not a time"), now).usable());
}

// go: internal/handlers/chat/combo_window_spend_test.go::TestComboWindowsSubtractNodeSpend
#[test]
fn combo_windows_subtract_node_spend() {
    use busbar_db::{repo::ProviderLimits, usage::UsageHistoryWrite};
    let (_file, repo) = temp_repo();
    let data = serde_json::json!({"prefix":"node-spent","apiType":"openai-compatible","baseUrl":"https://example.test/v1"});
    repo.create_provider_node(
        "node-spent",
        Some("openai-compatible"),
        Some("node-spent"),
        data.as_object().unwrap(),
    )
    .expect("create node");
    repo.set_provider_limits(
        "node-spent",
        &ProviderLimits {
            token_quota: 1000,
            contract_expires_at: (Utc::now() + Duration::hours(6))
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            ..ProviderLimits::default()
        },
    )
    .expect("set limits");
    for _ in 0..10 {
        repo.insert_usage_history(&UsageHistoryWrite {
            provider: "node-spent".into(),
            model: "spent-model".into(),
            connection_id: "conn-1".into(),
            api_key: "sk-test".into(),
            endpoint: "/v1/chat/completions".into(),
            prompt_tokens: 100,
            status: "success".into(),
            ..UsageHistoryWrite::default()
        })
        .expect("insert usage");
    }
    let windows = provider_window_order(&repo, &names(&["node-spent/spent-model"]), Utc::now());
    let window = windows
        .get("node-spent/spent-model")
        .expect("window for the seeded node");
    assert_eq!(
        window.remaining, 0,
        "1000 tokens of spend exhausts the quota"
    );
}
