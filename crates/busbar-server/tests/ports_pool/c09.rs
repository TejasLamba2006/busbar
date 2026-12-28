//! Batch of ported Go tests: `internal/shutdown`.
//!
//! Rust models Go's `Cancel` / `RequestStop` with `AppState::cancel` / `request_stop`: the `draining`
//! flag and broadcast channel represent `Fired()` / `Done()`, while `stop_requested` represents
//! `StopRequested()`; restart uses `register_restart_hook` + `request_restart_after_drain` + `run_after_drain`.

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use busbar_api::system::{
    RestartHook, register_restart_hook, request_restart_after_drain, run_after_drain,
};
use busbar_server::{AppState, Config};
use tokio::sync::broadcast::error::TryRecvError;

fn app_state() -> (tempfile::TempDir, AppState) {
    let dir = tempfile::tempdir().expect("data directory");
    let config = Config {
        host: "127.0.0.1".into(),
        port: 0,
        data_dir: dir.path().into(),
        jwt_secret: Some("test-secret".into()),
        ..Default::default()
    };
    (dir, AppState::open(config).expect("app state"))
}

/// The restart hook and its pending flag are process-wide; tests that use them take turns.
static RESTART_HOOK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct CountingHook(Arc<AtomicUsize>);

#[async_trait::async_trait]
impl RestartHook for CountingHook {
    async fn restart_after_drain(&self) -> Result<(), String> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

// go: internal/shutdown/shutdown_test.go::TestCancelClosesDone
#[test]
fn go_cancel_closes_done() {
    let (_dir, state) = app_state();
    let mut done = state.shutdown.subscribe();
    assert!(!state.draining.load(Ordering::SeqCst), "should not be fired initially");
    assert!(matches!(done.try_recv(), Err(TryRecvError::Empty)));
    state.cancel();
    state.cancel(); // idempotent: a second cancellation must not panic
    assert!(state.draining.load(Ordering::SeqCst), "should be fired after cancellation");
    assert!(
        !matches!(done.try_recv(), Err(TryRecvError::Empty)),
        "the done signal should be set after the stop"
    );
}

// go: internal/shutdown/shutdown_test.go::TestCancelLeavesStopRequestOpen
#[test]
fn go_cancel_leaves_stop_request_open() {
    let (_dir, state) = app_state();
    state.cancel();
    assert!(
        !state.stop_requested.is_cancelled(),
        "Cancel must not close StopRequested"
    );
}

// go: internal/shutdown/shutdown_test.go::TestContextCanceledOnCancel
#[tokio::test]
async fn go_context_canceled_on_cancel() {
    let (_dir, state) = app_state();
    let serving = busbar_server::serve(state.clone());
    tokio::pin!(serving);
    // Work that holds the shutdown context must keep running until the stop.
    tokio::select! {
        _ = &mut serving => panic!("context must not be done before the stop"),
        _ = tokio::time::sleep(Duration::from_millis(100)) => {}
    }
    state.cancel();
    tokio::time::timeout(Duration::from_secs(10), &mut serving)
        .await
        .expect("serve must end once the stop fires")
        .expect("serve result");
    // A loop that starts after the stop sees the mark and ends at once.
    tokio::time::timeout(Duration::from_secs(10), busbar_server::serve(state))
        .await
        .expect("serve started after the stop must end")
        .expect("serve result");
}

// go: internal/shutdown/shutdown_test.go::TestRunAfterStopRunsHookOnce
#[tokio::test]
async fn go_run_after_stop_runs_hook_once() {
    let _turn = RESTART_HOOK.lock().await;
    let (_dir, state) = app_state();
    let mut stop = state.shutdown.subscribe();
    let calls = Arc::new(AtomicUsize::new(0));
    register_restart_hook(Arc::new(CountingHook(calls.clone())));
    request_restart_after_drain();
    state.request_stop();
    assert!(
        !matches!(stop.try_recv(), Err(TryRecvError::Empty)),
        "a restart must request the stop"
    );
    run_after_drain().await.expect("restart hook");
    run_after_drain().await.expect("restart hook"); // must not re-run the replacement spawn
    assert_eq!(calls.load(Ordering::SeqCst), 1, "restart hook must run exactly once");
}

// go: internal/shutdown/shutdown_test.go::TestAfterStopHookRegisteredBeforeRequest
#[tokio::test]
async fn go_after_stop_hook_registered_before_request() {
    let _turn = RESTART_HOOK.lock().await;
    let (_dir, state) = app_state();
    let calls = Arc::new(AtomicUsize::new(0));
    register_restart_hook(Arc::new(CountingHook(calls.clone())));
    request_restart_after_drain();
    state.request_stop();
    // The hook has to survive the stop request until main reaches the post-drain step.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 0, "hook must not run until after the drain");
    run_after_drain().await.expect("restart hook");
    assert_eq!(calls.load(Ordering::SeqCst), 1, "hook must run once the drain is done");
}
