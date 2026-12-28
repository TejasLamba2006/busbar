use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

use busbar_chat::token_saver::resolve_compression_mode;
use busbar_chat::usage_log::{LogContext, UsageLogInfo};
use busbar_core::Usage;
use busbar_db::SqlExt;
use busbar_tokensaver::TokenSaverConfig;

fn config() -> TokenSaverConfig {
    TokenSaverConfig::new(false, false, false)
}

#[derive(Clone, Default)]
struct Captured(Arc<parking_lot::Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
    type Writer = Captured;
    fn make_writer(&'a self) -> Captured {
        self.clone()
    }
}

fn capture() -> (Captured, tracing::subscriber::DefaultGuard) {
    let logs = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(logs.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::INFO)
        .finish();
    (logs, tracing::subscriber::set_default(subscriber))
}

fn logged_detail(f: &crate::common::Fixture, connection: &str) -> serde_json::Value {
    let raw = f.db.with(|conn| conn.query_row(
        "SELECT CAST(data AS TEXT) FROM requestDetails WHERE connectionId = ? ORDER BY rowid DESC LIMIT 1",
        [connection],
        |row| row.get::<_, String>(0),
    ).db()).expect("request detail row");
    serde_json::from_str(&raw).expect("detail JSON")
}

// go: internal/handlers/chat/rtk_metrics_test.go::TestUsageLogging_WithCompressionMetrics
#[test]
fn usage_log_records_compression_metrics_in_log_and_detail() {
    let (logs, _guard) = capture();
    let f = crate::common::fixture();
    let info = UsageLogInfo {
        provider: "test-provider".into(), model: "test-model".into(),
        connection_id: "pool-c10-rtk-usage".into(), original_input_tokens: 1000,
        saved_tokens: 400, saved_percent: 40, ..UsageLogInfo::default()
    };
    f.state.log_usage(&LogContext::default(), &info, &Usage { prompt_tokens: 600, completion_tokens: 50, ..Usage::default() }, 150, br#"{"messages":[{"role":"user","content":"test"}]}"#, "", 0);
    assert!(f.state.usage_writer.flush(Duration::from_secs(5)));
    let output = String::from_utf8_lossy(&logs.0.lock()).into_owned();
    assert!(output.contains("logged"), "usage record missing from log: {output}");
    assert!(output.contains("1000->600 (40% saved)"), "compression summary missing: {output}");
    let row = logged_detail(&f, "pool-c10-rtk-usage");
    assert_eq!(row["tokens"]["original_input_tokens"], 1000);
    assert_eq!(row["tokens"]["saved_tokens"], 400);
    assert_eq!(row["tokens"]["saved_percent"], 40);
}

// go: internal/handlers/chat/rtk_metrics_test.go::TestUsageLogging_WithoutCompressionMetrics
#[test]
fn usage_log_omits_compression_metrics_when_no_savings_exist() {
    let (logs, _guard) = capture();
    let f = crate::common::fixture();
    let info = UsageLogInfo { provider:"test-provider".into(), model:"test-model".into(), connection_id:"pool-c10-no-rtk-usage".into(), ..UsageLogInfo::default() };
    f.state.log_usage(&LogContext::default(), &info, &Usage { prompt_tokens: 100, completion_tokens: 20, ..Usage::default() }, 120, br#"{"messages":[{"role":"user","content":"test"}]}"#, "", 0);
    assert!(f.state.usage_writer.flush(Duration::from_secs(5)));
    let output = String::from_utf8_lossy(&logs.0.lock()).into_owned();
    assert!(!output.contains("compressed="), "unexpected compression summary: {output}");
    let row = logged_detail(&f, "pool-c10-no-rtk-usage");
    assert!(row["tokens"].get("original_input_tokens").is_none());
    assert!(row["tokens"].get("saved_tokens").is_none());
}

// go: internal/handlers/chat/rtk_metrics_test.go::TestRTKCompressionMetricsCalculationAndLog
#[tokio::test]
async fn rtk_compresses_repetitive_tool_output_and_records_savings() {
    use busbar_chat::token_saver::{SaverRequest, apply_token_savers};
    let config = TokenSaverConfig::new(false, false, false);
    config.set_rtk(true);
    config.update_from_settings(&busbar_chat::token_saver::saver_settings(&busbar_db::settings::SettingsData {
        rtk_enabled: true, rtk_deduplicate: true, rtk_max_lines: 250,
        rtk_max_chars: 10 * 1024 * 1024, ..busbar_db::settings::SettingsData::default()
    }));
    let mut body = serde_json::json!({"messages":[{"role":"tool","content":"repetitive log line\n".repeat(300)}]});
    let original = body.clone();
    let outcome = apply_token_savers(&config, &mut body, SaverRequest::default()).await;
    assert_ne!(body, original, "RTK must change repetitive tool output");
    assert!(outcome.orig_tokens > 0, "original token estimate missing");
    assert!(outcome.saved_tokens > 0, "saved token estimate missing");
    assert!(outcome.saved_pct > 0, "saved percentage missing");
    let report = outcome.rtk.expect("RTK report missing");
    assert!(report.changed, "report did not record request mutation");
    assert!(report.outputs_compressed > 0, "report counted no compressed outputs");
    assert!(report.tokens_saved > 0, "report counted no saved tokens");
}

// go: internal/handlers/chat/rtk_metrics_test.go::TestResolveCompressionMode
#[test]
fn compression_mode_reports_every_single_and_stacked_stage() {
    fn rtk(config: &TokenSaverConfig) { config.set_rtk(true); }
    fn caveman(config: &TokenSaverConfig) { config.set_caveman(true, None); }
    fn adhd(config: &TokenSaverConfig) { config.set_adhd(true, None); }
    fn ponytail(config: &TokenSaverConfig) { config.set_ponytail(true, None); }
    fn two_personas(config: &TokenSaverConfig) { config.set_caveman(true, None); config.set_adhd(true, None); }
    fn headroom(config: &TokenSaverConfig) { config.set_headroom(true, "", "builtin", 0); }
    fn headroom_rtk(config: &TokenSaverConfig) { headroom(config); config.set_rtk(true); }
    fn headroom_caveman(config: &TokenSaverConfig) { headroom(config); config.set_caveman(true, None); }
    fn dedup(config: &TokenSaverConfig) { config.set_dedup(true); }
    fn dedup_rtk(config: &TokenSaverConfig) { rtk(config); dedup(config); }
    fn compact(config: &TokenSaverConfig) { config.set_compact(true); }
    fn compact_rtk(config: &TokenSaverConfig) { rtk(config); compact(config); }
    fn cleanup(config: &TokenSaverConfig) { config.set_safe_cleanup(true); }
    fn cleanup_dedup(config: &TokenSaverConfig) { cleanup(config); dedup(config); }
    type Case<'a> = (&'a str, fn(&TokenSaverConfig), &'a str);
    let cases: [Case; 18] = [
        ("RTK only", rtk, "rtk"),
        ("RTK + Caveman", |config| { rtk(config); caveman(config); }, "stacked"),
        ("RTK + ADHD", |config| { rtk(config); adhd(config); }, "stacked"),
        ("RTK + Ponytail", |config| { rtk(config); ponytail(config); }, "stacked"),
        ("Caveman only", caveman, "caveman"),
        ("ADHD only", adhd, "adhd"),
        ("Ponytail only", ponytail, "ponytail"),
        ("Multiple personas", two_personas, "stacked"),
        ("Nothing enabled", |_| {}, "none"),
        ("Headroom only", headroom, "headroom"),
        ("Headroom + RTK", headroom_rtk, "stacked"),
        ("Headroom + Caveman", headroom_caveman, "stacked"),
        ("Dedup only", dedup, "dedup"),
        ("Dedup + RTK", dedup_rtk, "stacked"),
        ("Compact only", compact, "compact"),
        ("Compact + RTK", compact_rtk, "stacked"),
        ("Safe cleanup only", cleanup, "cleanup"),
        ("Safe cleanup + dedup", cleanup_dedup, "stacked"),
    ];
    for (name, setup, expected) in cases {
        let config = config();
        setup(&config);
        assert_eq!(resolve_compression_mode(&config), expected, "{name}");
    }
}
