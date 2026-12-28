use super::console_log::{install_console_log, level_filter};
use crate::admin::test_support::{call, test_state};
use tracing_subscriber::prelude::*;

/// The level is process-wide: tests that read or move it take turns.
static LEVEL: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

// go: internal/log/console_test.go::TestCaptureConsole_StripsANSI
#[test]
fn console_capture_strips_ansi_sequences() {
    let _turn = LEVEL.lock();
    let log = install_console_log();
    log.clear();
    let subscriber = tracing_subscriber::registry().with(log.layer());
    tracing::subscriber::with_default(subscriber, || {
        tracing::info!("\x1b[32mINF\x1b[0m [request] GET / status=200");
    });
    let entries = log.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].level, "info");
    assert_eq!(entries[0].line, "INF [request] GET / status=200");
}

#[tokio::test(flavor = "current_thread")]
#[allow(clippy::await_holding_lock)]
async fn dashboard_level_changes_what_is_logged() {
    let _turn = LEVEL.lock();
    let (_file, state) = test_state();
    let log = install_console_log();
    log.clear();
    let subscriber = tracing_subscriber::registry()
        .with(level_filter())
        .with(log.layer());
    let _guard = tracing::subscriber::set_default(subscriber);
    let lines = || {
        log.entries()
            .into_iter()
            .map(|entry| entry.line)
            .collect::<Vec<_>>()
    };

    let (status, body) = call(&state, "PUT", "/api/translator/console-logs/level", Some(r#"{"level":" WARN "}"#)).await;
    assert_eq!((status.as_u16(), body["level"].as_str()), (200, Some("warn")), "{body}");
    tracing::info!("quiet-info");
    tracing::warn!("loud-warn");
    // The log is process-wide, so tests running next to this one may write to it too.
    let own: Vec<_> = lines()
        .into_iter()
        .filter(|line| line == "quiet-info" || line == "loud-warn")
        .collect();
    assert_eq!(own, ["loud-warn"], "warn drops info");

    let (status, _) = call(&state, "PUT", "/api/translator/console-logs/level", Some(r#"{"level":"nonsense"}"#)).await;
    assert_eq!(status.as_u16(), 400);
    let (_, body) = call(&state, "GET", "/api/translator/console-logs/level", None).await;
    assert_eq!(body["level"], "warn", "a refused level changes nothing");

    log.clear();
    let (status, _) = call(&state, "PUT", "/api/translator/console-logs/level", Some(r#"{"level":"debug"}"#)).await;
    assert_eq!(status.as_u16(), 200);
    tracing::debug!("own-detail");
    tracing::debug!(target: "hyper::proto", "stack-detail");
    tracing::warn!(target: "hyper::proto", "stack-warn");
    let seen = lines();
    assert!(seen.iter().any(|line| line == "own-detail"), "{seen:?}");
    assert!(seen.iter().any(|line| line == "stack-warn"), "{seen:?}");
    assert!(!seen.iter().any(|line| line == "stack-detail"), "{seen:?}");
    assert!(seen.iter().any(|line| line.contains("log level changed")), "{seen:?}");

    call(&state, "PUT", "/api/translator/console-logs/level", Some(r#"{"level":"info"}"#)).await;
    log.clear();
    tracing::debug!("hidden-again");
    assert!(!lines().iter().any(|line| line == "hidden-again"));
}
