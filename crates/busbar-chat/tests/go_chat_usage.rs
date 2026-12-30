#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use busbar_chat::ChatState;
use busbar_chat::usage_log::*;
use busbar_core::Usage;
use busbar_db::repo::Repo;
use busbar_db::schema::ensure_core_schema;
use busbar_db::{Db, SqlExt};
use serde_json::{Value, json};
use tempfile::NamedTempFile;

// The daily memo is process-wide: tests that touch it take turns.
static MEMO_LOCK: Mutex<()> = Mutex::new(());

struct Fixture {
    _file: NamedTempFile,
    state: ChatState,
}

impl Fixture {
    fn new() -> Self {
        let file = NamedTempFile::new().expect("temp db");
        let db = Db::open(file.path()).expect("open db");
        ensure_core_schema(&db).expect("schema");
        let repo = Arc::new(Repo::new(db.clone()));
        Self {
            _file: file,
            state: ChatState::new(db, repo),
        }
    }

    fn settings(&self, value: Value) {
        let Value::Object(mut map) = value else {
            panic!("settings object")
        };
        // Request details are off until an operator enables them.
        map.insert("enableObservability".into(), true.into());
        busbar_db::settings::update_settings_raw(&self.state.db, &map).expect("update settings");
    }

    fn flush(&self) {
        assert!(
            self.state.usage_writer.flush(Duration::from_secs(5)),
            "usage writer did not drain"
        );
    }

    fn count(&self, sql: &'static str) -> i64 {
        self.flush();
        self.state
            .db
            .with(|c| c.query_row(sql, [], |r| r.get(0)).db())
            .expect(sql)
    }

    fn daily_row(&self) -> Value {
        self.flush();
        let raw = self
            .state
            .repo
            .get_usage_daily(&today())
            .expect("read")
            .expect("a daily row");
        serde_json::from_str(&raw).expect("daily row is JSON")
    }
}

fn today() -> String {
    chrono::Utc::now().format("%Y-%m-%d").to_string()
}

fn info() -> UsageLogInfo {
    UsageLogInfo {
        provider: "openai".into(),
        model: "gpt-test".into(),
        connection_id: "conn-1".into(),
        endpoint: "/v1/chat/completions".into(),
        ..UsageLogInfo::default()
    }
}

fn log_success(f: &Fixture, latency_ms: i64) {
    f.state.log_usage(
        &LogContext::default(),
        &info(),
        &Usage {
            prompt_tokens: 7,
            completion_tokens: 3,
            ..Usage::default()
        },
        latency_ms,
        br#"{"model":"gpt-test","messages":[]}"#,
        "",
        0,
    );
}

const SUCCESS_DETAILS: &str = "SELECT COUNT(*) FROM requestDetails WHERE status = 'success'";

// go: internal/handlers/chat/tail_sampling_policy_test.go::TestKeepTailSampledTraceDecision
#[test]
fn keep_tail_sampled_trace_decision() {
    let cases = [
        ("slow kept at zero rate", 6000, 5000, 0.0, 0.99, true),
        (
            "boundary latency equals slow kept",
            5000,
            5000,
            0.0,
            0.99,
            true,
        ),
        ("fast dropped at zero rate", 42, 5000, 0.0, 0.99, false),
        ("fast kept at rate one", 42, 5000, 1.0, 0.0, true),
        ("fast kept when roll under rate", 42, 5000, 0.5, 0.49, true),
        ("fast dropped when roll at rate", 42, 5000, 0.5, 0.5, false),
    ];
    for (name, latency, slow, rate, roll, want) in cases {
        assert_eq!(
            keep_tail_sampled_trace(latency, slow, rate, roll),
            want,
            "{name}"
        );
    }
}

// go: internal/handlers/chat/tail_sampling_policy_test.go::TestParseTraceTailSamplingSettings
#[test]
fn parse_trace_tail_sampling_settings() {
    let f = Fixture::new();
    f.settings(json!({"traceTailSamplingEnabled": true, "traceTailSampleRate": 0.25, "traceTailSlowMs": 12000}));
    let settings = f.state.settings().expect("settings");
    assert!(settings.trace_tail_sampling_enabled);
    assert_eq!(settings.trace_tail_sample_rate, Some(0.25));
    assert_eq!(settings.trace_tail_slow_ms, 12000);
}

// go: internal/handlers/chat/tail_sampling_policy_test.go::TestParseTraceTailSamplingUnsetReadsDefault
#[test]
fn parse_trace_tail_sampling_unset_reads_default() {
    let f = Fixture::new();
    let settings = f.state.settings().expect("settings");
    assert!(
        !settings.trace_tail_sampling_enabled,
        "tail sampling must default off"
    );
    assert_eq!(settings.trace_tail_sample_rate, None);
    assert_eq!(settings.trace_tail_slow_ms, 0);
}

// go: internal/handlers/chat/tail_sampling_test.go::TestTailSamplingDropsFastSuccessAtZeroRate
#[test]
fn tail_sampling_drops_fast_success_at_zero_rate() {
    let f = Fixture::new();
    f.settings(json!({"traceTailSamplingEnabled": true, "traceTailSampleRate": 0.0}));
    log_success(&f, 42);
    assert_eq!(
        f.count(SUCCESS_DETAILS),
        0,
        "sampled-out fast success wrote detail rows"
    );
}

// go: internal/handlers/chat/tail_sampling_test.go::TestTailSamplingKeepsSlowSuccessAtZeroRate
#[test]
fn tail_sampling_keeps_slow_success_at_zero_rate() {
    let f = Fixture::new();
    f.settings(json!({"traceTailSamplingEnabled": true, "traceTailSampleRate": 0.0}));
    log_success(&f, 6000);
    assert_eq!(f.count(SUCCESS_DETAILS), 1);
}

// go: internal/handlers/chat/tail_sampling_test.go::TestTailSamplingKeepsErrorTraceAtZeroRate
#[test]
fn tail_sampling_keeps_error_trace_at_zero_rate() {
    let f = Fixture::new();
    f.settings(json!({"traceTailSamplingEnabled": true, "traceTailSampleRate": 0.0}));
    f.state.log_failure(
        &LogContext::default(),
        &info(),
        &Usage {
            prompt_tokens: 7,
            ..Usage::default()
        },
        &busbar_core::Error::Upstream {
            status: 502,
            body: r#"{"error":{"message":"boom"}}"#.into(),
        },
        42,
        br#"{"model":"gpt-test","messages":[]}"#,
        "",
    );
    assert_eq!(
        f.count("SELECT COUNT(*) FROM requestDetails WHERE status = 'error'"),
        1
    );
}

// go: internal/handlers/chat/tail_sampling_test.go::TestTailSamplingRateOneKeepsFastSuccess
#[test]
fn tail_sampling_rate_one_keeps_fast_success() {
    let f = Fixture::new();
    f.settings(json!({"traceTailSamplingEnabled": true, "traceTailSampleRate": 1.0}));
    log_success(&f, 42);
    assert_eq!(f.count(SUCCESS_DETAILS), 1);
}

// go: internal/handlers/chat/tail_sampling_test.go::TestTailSamplingDisabledKeepsFastSuccess
#[test]
fn tail_sampling_disabled_keeps_fast_success() {
    let f = Fixture::new();
    f.settings(json!({"traceTailSampleRate": 0.0, "traceTailSlowMs": 5000}));
    log_success(&f, 42);
    assert_eq!(
        f.count(SUCCESS_DETAILS),
        1,
        "knobs present, flag absent: keep every row"
    );
}

fn seed_row(repo: &Repo, key: &str, requests: i64) {
    repo.upsert_usage_daily(key, &json!({"requests": requests}).to_string())
        .expect("seed row");
}

fn lock() -> std::sync::MutexGuard<'static, ()> {
    MEMO_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn increment<'a>(
    provider: &'a str,
    model: &'a str,
    endpoint: &'a str,
    conn: &'a str,
    key: &'a str,
    p: i64,
    c: i64,
    k: i64,
    cost: f64,
) -> DailyIncrement<'a> {
    DailyIncrement {
        provider,
        model,
        endpoint,
        connection_id: conn,
        api_key: key,
        prompt_tokens: p,
        completion_tokens: c,
        cached_tokens: k,
        cost,
    }
}

// go: internal/handlers/chat/daily_usage_memo_test.go::TestDailyUsageMemoAnswersFromItsCache
#[test]
fn daily_usage_memo_answers_from_its_cache() {
    let _turn = lock();
    let f = Fixture::new();
    set_daily_usage_memo_ttl(Duration::from_secs(1));
    drop_daily_usage_memo();
    seed_row(&f.state.repo, "2099-01-01", 3);
    assert_eq!(
        read_daily_usage_for_update(&f.state.repo, "2099-01-01").requests,
        3
    );
    let reads = daily_usage_db_reads();
    assert_eq!(
        read_daily_usage_for_update(&f.state.repo, "2099-01-01").requests,
        3
    );
    assert_eq!(
        daily_usage_db_reads(),
        reads,
        "the row was re-read on the second update"
    );
    // A row written behind the memo's back is not visible until the TTL.
    seed_row(&f.state.repo, "2099-01-01", 41);
    assert_eq!(
        read_daily_usage_for_update(&f.state.repo, "2099-01-01").requests,
        3
    );
    drop_daily_usage_memo();
}

// go: internal/handlers/chat/daily_usage_memo_test.go::TestDailyUsageMemoReReadsAfterTheTTL
#[test]
fn daily_usage_memo_re_reads_after_the_ttl() {
    let _turn = lock();
    let f = Fixture::new();
    set_daily_usage_memo_ttl(Duration::from_millis(5));
    drop_daily_usage_memo();
    seed_row(&f.state.repo, "2099-01-01", 7);
    assert_eq!(
        read_daily_usage_for_update(&f.state.repo, "2099-01-01").requests,
        7
    );
    seed_row(&f.state.repo, "2099-01-01", 9);
    std::thread::sleep(Duration::from_millis(10));
    assert_eq!(
        read_daily_usage_for_update(&f.state.repo, "2099-01-01").requests,
        9
    );
    set_daily_usage_memo_ttl(Duration::from_secs(1));
    drop_daily_usage_memo();
}

// go: internal/handlers/chat/daily_usage_memo_test.go::TestDailyUsageUpdateStillAccumulatesIntoTheRow
#[test]
fn daily_usage_update_still_accumulates_into_the_row() {
    let _turn = lock();
    let f = Fixture::new();
    set_daily_usage_memo_ttl(Duration::from_secs(3600));
    drop_daily_usage_memo();
    for _ in 0..3 {
        upsert_daily_usage(
            &f.state.repo,
            &increment(
                "probe-provider",
                "gpt-probe",
                "/v1/chat/completions",
                "conn-1",
                "sk-****abcd",
                100,
                20,
                5,
                0.01,
            ),
        );
        upsert_daily_usage_error(&f.state.repo, "probe-provider", "gpt-probe", "500", false);
    }
    let row = f.daily_row();
    assert_eq!(row["requests"], 6);
    assert_eq!(row["totalRequests"], 6);
    assert_eq!(row["promptTokens"], 300);
    assert_eq!(row["completionTokens"], 60);
    assert_eq!(row["errors"], 3);
    let entry = &row["byProvider"]["probe-provider"];
    assert_eq!(entry["requests"], 6);
    assert_eq!(entry["errors"], 3);
    set_daily_usage_memo_ttl(Duration::from_secs(1));
    drop_daily_usage_memo();
}

// go: internal/handlers/chat/daily_usage_memo_test.go::TestDailyUsageMemoDropForcesARead
#[test]
fn daily_usage_memo_drop_forces_a_read() {
    let _turn = lock();
    let f = Fixture::new();
    set_daily_usage_memo_ttl(Duration::from_secs(1));
    drop_daily_usage_memo();
    seed_row(&f.state.repo, "2099-01-01", 1);
    read_daily_usage_for_update(&f.state.repo, "2099-01-01");
    let reads = daily_usage_db_reads();
    read_daily_usage_for_update(&f.state.repo, "2099-01-01");
    assert_eq!(
        daily_usage_db_reads(),
        reads,
        "the memo was not seated by the first read"
    );
    drop_daily_usage_memo();
    read_daily_usage_for_update(&f.state.repo, "2099-01-01");
    assert_eq!(
        daily_usage_db_reads(),
        reads + 1,
        "the memo answered after it was dropped"
    );
    drop_daily_usage_memo();
}

// go: internal/handlers/chat/daily_usage_memo_repo_test.go::TestDailyUsageMemoIsScopedToOneRepository
#[test]
fn daily_usage_memo_is_scoped_to_one_repository() {
    let _turn = lock();
    set_daily_usage_memo_ttl(Duration::from_secs(3600));
    drop_daily_usage_memo();
    let (first, second) = (Fixture::new(), Fixture::new());
    let day = today();
    upsert_daily_usage(
        &first.state.repo,
        &increment(
            "probe-provider",
            "gpt-probe",
            "/v1/chat/completions",
            "conn-1",
            "sk-****abcd",
            100,
            20,
            5,
            0.01,
        ),
    );
    let row = read_daily_usage_for_update(&second.state.repo, &day);
    assert_eq!(
        row.requests, 0,
        "the second repository's row was answered from the first's memo"
    );
    assert_eq!(
        read_daily_usage_for_update(&first.state.repo, &day).requests,
        1,
        "the first lost its memo"
    );
    upsert_daily_usage(
        &second.state.repo,
        &increment(
            "probe-provider",
            "gpt-probe",
            "/v1/chat/completions",
            "conn-1",
            "sk-****abcd",
            5,
            1,
            0,
            0.001,
        ),
    );
    let second_row = read_daily_usage_for_update(&second.state.repo, &day);
    assert_eq!(second_row.requests, 1);
    assert_eq!(
        second_row.prompt_tokens, 5,
        "the first repository's 100 leaked"
    );
    set_daily_usage_memo_ttl(Duration::from_secs(1));
    drop_daily_usage_memo();
}

fn driven_row() -> Value {
    let f = Fixture::new();
    set_daily_usage_memo_ttl(Duration::from_secs(60));
    drop_daily_usage_memo();
    for _ in 0..3 {
        upsert_daily_usage(
            &f.state.repo,
            &increment(
                "probe-provider",
                "gpt-probe",
                "/v1/chat/completions",
                "conn-1",
                "sk-****abcd",
                100,
                20,
                5,
                0.01,
            ),
        );
    }
    upsert_daily_usage_error(&f.state.repo, "probe-provider", "gpt-probe", "500", false);
    let row = f.daily_row();
    set_daily_usage_memo_ttl(Duration::from_secs(1));
    drop_daily_usage_memo();
    row
}

// go: internal/handlers/chat/daily_usage_shape_test.go::TestDailyUsageRowKeepsTheStoredShape
#[test]
fn daily_usage_row_keeps_the_stored_shape() {
    let _turn = lock();
    let row = driven_row();
    let masked = mask_api_key("sk-****abcd");
    let counters = |requests: i64| json!({"requests": requests, "promptTokens": 300, "completionTokens": 60, "cachedTokens": 15, "cost": 0.03});
    let mut by_provider = counters(4);
    by_provider["errors"] = json!(1);
    let mut by_model = counters(4);
    by_model["errors"] = json!(1);
    by_model["rawModel"] = json!("gpt-probe");
    by_model["provider"] = json!("probe-provider");
    let mut by_api_key = counters(3);
    by_api_key["rawModel"] = json!("gpt-probe");
    by_api_key["provider"] = json!("probe-provider");
    by_api_key["apiKey"] = json!(masked);
    let mut by_endpoint = counters(3);
    by_endpoint["endpoint"] = json!("/v1/chat/completions");
    by_endpoint["rawModel"] = json!("gpt-probe");
    by_endpoint["provider"] = json!("probe-provider");
    let mut by_account = counters(3);
    by_account["rawModel"] = json!("gpt-probe");
    by_account["provider"] = json!("probe-provider");
    let want = json!({
        "requests": 4, "promptTokens": 300, "completionTokens": 60, "cachedTokens": 15, "cost": 0.03,
        "totalPromptTokens": 300, "totalCompletionTokens": 60, "totalRequests": 4, "errors": 1,
        "byProvider": {"probe-provider": by_provider},
        "byModel": {"gpt-probe|probe-provider": by_model},
        "byApiKey": {format!("{masked}|gpt-probe|probe-provider"): by_api_key},
        "byEndpoint": {"/v1/chat/completions|gpt-probe|probe-provider": by_endpoint},
        "byAccount": {"conn-1": by_account},
        "providers": {"probe-provider": {
            "promptTokens": 300, "completionTokens": 60, "requests": 3,
            "models": {"gpt-probe": {"promptTokens": 300, "completionTokens": 60, "requests": 3}}
        }},
    });
    assert_eq!(row, want);
}

// go: internal/handlers/chat/daily_usage_shape_test.go::TestDailyUsageRowColdStartStartsEmpty
#[test]
fn daily_usage_row_cold_start_starts_empty() {
    let _turn = lock();
    let f = Fixture::new();
    drop_daily_usage_memo();
    upsert_daily_usage(
        &f.state.repo,
        &increment("p", "m", "/ep", "c", "sk-****wxyz", 7, 3, 1, 0.005),
    );
    let row = f.daily_row();
    assert_eq!(row["requests"], 1);
    assert_eq!(
        (
            row["promptTokens"].clone(),
            row["completionTokens"].clone(),
            row["cachedTokens"].clone()
        ),
        (json!(7), json!(3), json!(1))
    );
    assert!(
        row.get("errors").is_none(),
        "a success-only day carries errors: {row}"
    );
    drop_daily_usage_memo();
}

// go: internal/handlers/chat/daily_usage_shape_test.go::TestDailyUsageRowSurvivesAReparse
#[test]
fn daily_usage_row_survives_a_reparse() {
    let _turn = lock();
    let f = Fixture::new();
    drop_daily_usage_memo();
    upsert_daily_usage(
        &f.state.repo,
        &increment("p", "m", "/ep", "c", "sk-****wxyz", 7, 3, 1, 0.005),
    );
    drop_daily_usage_memo();
    upsert_daily_usage(
        &f.state.repo,
        &increment("p", "m", "/ep", "c", "sk-****wxyz", 7, 3, 1, 0.005),
    );
    let row = f.daily_row();
    assert_eq!(
        (row["requests"].clone(), row["promptTokens"].clone()),
        (json!(2), json!(14))
    );
    let block = &row["providers"]["p"];
    assert_eq!(
        (block["requests"].clone(), block["promptTokens"].clone()),
        (json!(2), json!(14))
    );
    drop_daily_usage_memo();
}
