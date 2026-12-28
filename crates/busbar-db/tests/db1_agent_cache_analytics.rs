use busbar_db::{
    Db,
    repo::{AgentSessionTokens, AgentSessionUpsert, Repo, agent_session_row_id},
    schema,
    usage::{UsageBundleWrite, UsageHistoryWrite, UsageWindow},
};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("db1.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

fn seed(repo: &Repo, timestamp: &str, provider: &str, model: &str, prompt: i64, tokens: &str) {
    repo.db()
        .with(|conn| {
            conn.execute(
                "INSERT INTO usageHistory(timestamp,provider,model,promptTokens,tokens) VALUES(?,?,?,?,?)",
                rusqlite::params![timestamp, provider, model, prompt, tokens],
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
            .map(|_| ())
        })
        .expect("seed usage row");
}

// go: internal/db/agent_sessions_differential_test.go::TestAgentSessionsRunOnBothEngines
#[test]
fn agent_sessions_run_on_both_engines() {
    let (_dir, repo) = setup();
    let first = AgentSessionUpsert {
        client_key: "pgprobe-agent-key".into(),
        client_session_id: "pgprobe-agent-sess".into(),
        provider: "pgprobe-openai".into(),
        model: "pgprobe-model".into(),
        connection_id: "pgprobe-conn".into(),
        cost: 0.01,
        success: true,
        tokens: AgentSessionTokens {
            input: 100,
            output: 50,
            cache_read: 10,
            reasoning: 8,
            ..Default::default()
        },
    };
    let bundle = || UsageBundleWrite {
        history: UsageHistoryWrite {
            provider: "pgprobe-openai".into(),
            model: "pgprobe-model".into(),
            connection_id: "pgprobe-conn".into(),
            api_key: "pgprobe-agent-key".into(),
            client_key: "pgprobe-agent-key".into(),
            endpoint: "/v1/chat/completions".into(),
            prompt_tokens: 100,
            completion_tokens: 50,
            cost: 0.01,
            status: "success".into(),
            tokens: r#"{"prompt_tokens":100}"#.into(),
            meta: r#"{"provider":"pgprobe-openai"}"#.into(),
            ..Default::default()
        },
        ..Default::default()
    };
    repo.write_usage_bundle_with_session(&bundle(), Some(&first))
        .expect("first bundle");
    let mut second = first;
    second.provider = "pgprobe-anthropic".into();
    second.model = "pgprobe-claude".into();
    second.tokens = AgentSessionTokens {
        input: 200,
        output: 70,
        reasoning: 12,
        ..Default::default()
    };
    second.cost = 0.02;
    repo.write_usage_bundle_with_session(&bundle(), Some(&second))
        .expect("second bundle");

    let (rows, total) = repo
        .list_agent_sessions(&busbar_db::repo::AgentSessionFilter {
            client_key: "pgprobe-agent-key".into(),
            ..Default::default()
        })
        .expect("list sessions");
    assert_eq!(total, 1);
    assert_eq!(
        rows[0].id,
        agent_session_row_id("pgprobe-agent-key", "pgprobe-agent-sess")
    );
    assert_eq!(
        (
            rows[0].request_count,
            rows[0].tokens_input,
            rows[0].tokens_output
        ),
        (2, 300, 120)
    );
    assert!((rows[0].cost - 0.03).abs() < 0.001);
    assert_eq!(rows[0].last_model.as_deref(), Some("pgprobe-claude"));

    let anon_bundle = UsageBundleWrite {
        history: UsageHistoryWrite {
            client_key: "pgprobe-agent-key".into(),
            ..Default::default()
        },
        ..Default::default()
    };
    let anonymous = AgentSessionUpsert {
        client_key: "pgprobe-agent-key".into(),
        success: true,
        ..Default::default()
    };
    repo.write_usage_bundle_with_session(&anon_bundle, Some(&anonymous))
        .expect("anonymous bundle");
    let anonymous_count: i64 = repo.db().with(|conn| {
        conn.query_row(
            "SELECT COUNT(*) FROM agent_sessions WHERE client_key='pgprobe-agent-key' AND client_session_id IS NULL",
            [],
            |row| row.get(0),
        ).map_err(|error| busbar_db::Error::Db(error.to_string()))
    }).expect("count anonymous sessions");
    assert_eq!(anonymous_count, 1);
}

// go: internal/db/analytics_window_test.go::TestGetPromptCacheMetrics_HonoursWindow
#[test]
fn prompt_cache_metrics_honour_window() {
    let (_dir, repo) = setup();
    let now = chrono::Utc::now();
    for (age_hours, cached) in [(2, 400), (6, 400), (48, 400), (24 * 20, 400)] {
        let timestamp = (now - chrono::Duration::hours(age_hours)).to_rfc3339();
        seed(
            &repo,
            &timestamp,
            "anthropic",
            "claude",
            1000,
            &format!(r#"{{"cached_tokens":{cached}}}"#),
        );
    }
    let day = UsageWindow::new(
        "24h",
        Some((now - chrono::Duration::hours(24)).to_rfc3339()),
    );
    let metrics = repo.get_prompt_cache_metrics(&day).expect("24h metrics");
    assert_eq!(metrics.total_requests, 2);
    assert_eq!(metrics.total_cached_tokens, 800);
    assert_eq!(metrics.by_provider["anthropic"].requests, 2);
    let week = UsageWindow::new("7d", Some((now - chrono::Duration::days(7)).to_rfc3339()));
    assert_eq!(
        repo.get_prompt_cache_metrics(&week)
            .expect("7d metrics")
            .total_requests,
        3
    );
    assert_eq!(
        repo.get_prompt_cache_metrics(&UsageWindow::new("all", None))
            .expect("all metrics")
            .total_requests,
        4
    );
}

// go: internal/db/analytics_window_test.go::TestGetPromptCacheTrend_UsesTheGivenWindow
#[test]
fn prompt_cache_trend_uses_given_window() {
    let (_dir, repo) = setup();
    let now = chrono::Utc::now();
    for age in [90, 48 * 60] {
        let timestamp = (now - chrono::Duration::minutes(age)).to_rfc3339();
        seed(
            &repo,
            &timestamp,
            "anthropic",
            "claude",
            500,
            r#"{"cached_tokens":300}"#,
        );
    }
    let day = UsageWindow::new(
        "24h",
        Some((now - chrono::Duration::hours(24)).to_rfc3339()),
    );
    let points = repo.get_prompt_cache_trend(&day).expect("24h trend");
    assert_eq!(points.iter().map(|point| point.requests).sum::<i64>(), 1);
    assert!(
        repo.get_prompt_cache_trend(&UsageWindow::new("all", None))
            .expect("all trend")
            .is_empty()
    );
    let week = UsageWindow::new("7d", Some((now - chrono::Duration::days(7)).to_rfc3339()));
    assert_eq!(
        repo.get_prompt_cache_trend(&week)
            .expect("7d trend")
            .iter()
            .map(|point| point.requests)
            .sum::<i64>(),
        2
    );
}

// go: internal/db/analytics_window_test.go::TestGetPromptCacheMetrics_ReportsTruncation
#[test]
fn prompt_cache_metrics_report_truncation() {
    let (_dir, repo) = setup();
    let now = chrono::Utc::now();
    for index in 0..70 {
        let timestamp = (now - chrono::Duration::minutes(index)).to_rfc3339();
        seed(
            &repo,
            &timestamp,
            "anthropic",
            &format!("model-{index}"),
            100,
            r#"{"cached_tokens":50}"#,
        );
    }
    let metrics = repo
        .get_prompt_cache_metrics(&UsageWindow::new("all", None))
        .expect("metrics");
    assert_eq!(metrics.by_model.len(), 50);
    assert_eq!(metrics.truncated_models, 20);
    assert_eq!(metrics.total_requests, 70);
    assert!(metrics.by_model.contains_key("model-0"));
}

// go: internal/db/cache_analytics_test.go::TestGetPromptCacheMetrics_WithData
#[test]
fn prompt_cache_metrics_with_data() {
    let (_dir, repo) = setup();
    seed(
        &repo,
        "2026-01-01T00:00:00Z",
        "anthropic",
        "claude-3-5-sonnet",
        1000,
        r#"{"cached_tokens":800,"cache_creation_input_tokens":100}"#,
    );
    seed(
        &repo,
        "2026-01-01T00:00:00Z",
        "openai",
        "gpt-4o",
        500,
        r#"{"cached_tokens":200}"#,
    );
    seed(
        &repo,
        "2026-01-01T00:00:00Z",
        "openai",
        "gpt-4o",
        300,
        r#"{"cached_tokens":0}"#,
    );
    seed(
        &repo,
        "2026-01-01T00:00:00Z",
        "gemini",
        "gemini-pro",
        200,
        "raw_non_json_string",
    );

    let metrics = repo
        .get_prompt_cache_metrics(&UsageWindow::default())
        .expect("metrics");
    assert_eq!(metrics.total_requests, 4);
    assert_eq!(metrics.requests_with_cache_control, 2);
    assert_eq!(metrics.total_input_tokens, 2000);
    assert_eq!(metrics.total_cached_tokens, 1000);
    assert_eq!(metrics.total_cache_creation_tokens, 400);
    assert_eq!(metrics.tokens_saved, 1000);
    let anthropic = &metrics.by_provider["anthropic"];
    assert_eq!(
        (
            anthropic.cached_tokens,
            anthropic.cache_creation_tokens,
            anthropic.cached_requests
        ),
        (800, 100, 1)
    );
    let openai = &metrics.by_provider["openai"];
    assert_eq!(
        (
            openai.total_requests,
            openai.cached_requests,
            openai.cached_tokens
        ),
        (2, 1, 200)
    );
    assert_eq!(metrics.by_model["claude-3-5-sonnet"].cached_tokens, 800);
}

// go: internal/db/cache_analytics_test.go::TestGetPromptCacheTrend_CountsBothCacheTokenSources
#[test]
fn prompt_cache_trend_counts_both_cache_token_sources() {
    let (_dir, repo) = setup();
    for tokens in [
        r#"{"cached_tokens":300}"#,
        r#"{"cache_creation_input_tokens":120}"#,
        "{}",
        "raw_non_json_string",
    ] {
        seed(
            &repo,
            "2026-01-01T00:00:00Z",
            "anthropic",
            "claude-3-5",
            500,
            tokens,
        );
    }
    let window = UsageWindow::new("24h", Some("2025-01-01T00:00:00Z".into()));
    let points = repo.get_prompt_cache_trend(&window).expect("trend");
    assert_eq!(points.iter().map(|point| point.requests).sum::<i64>(), 4);
    assert_eq!(
        points
            .iter()
            .map(|point| point.cached_requests)
            .sum::<i64>(),
        2
    );
}

// go: internal/db/budget_reservation_settings_test.go::TestBudgetReservationDisabledRoundTrips
#[test]
fn budget_reservation_disabled_round_trips() {
    let (_dir, repo) = setup();
    assert!(
        !busbar_db::settings::get_settings(repo.db())
            .expect("default settings")
            .budget_reservation_disabled
    );
    let updates = serde_json::json!({"budgetReservationDisabled": true});
    busbar_db::settings::update_settings_raw(repo.db(), updates.as_object().expect("settings object"))
        .expect("enable reservation disable");
    assert!(
        busbar_db::settings::get_settings(repo.db())
            .expect("enabled setting")
            .budget_reservation_disabled
    );
    let updates = serde_json::json!({"budgetReservationDisabled": false});
    busbar_db::settings::update_settings_raw(repo.db(), updates.as_object().expect("settings object"))
        .expect("restore reservation");
    assert!(
        !busbar_db::settings::get_settings(repo.db())
            .expect("disabled setting")
            .budget_reservation_disabled
    );
}
