//! Runtime stall recorder behind `/health`.
use std::sync::{Arc, OnceLock};

use busbar_resilience::healthz::StallRecorder;

static RECORDER: OnceLock<Arc<StallRecorder>> = OnceLock::new();

/// Starts the recorder once per process; it measures the runtime, not one server instance.
pub fn start(state: &crate::AppState) {
    let recorder = Arc::new(StallRecorder::default());
    if RECORDER.set(recorder.clone()).is_err() {
        return;
    }
    let mut shutdown = state.shutdown.subscribe();
    tokio::spawn(async move {
        let (stop, receiver) = tokio::sync::watch::channel(false);
        let on_shutdown = stop.clone();
        tokio::spawn(async move {
            let _ = shutdown.recv().await;
            let _ = on_shutdown.send(true);
        });
        busbar_resilience::healthz::run_stall_recorder(
            receiver,
            &recorder,
            std::time::Duration::from_millis(5_000),
        )
        .await;
    });
}

pub(crate) fn observe_slow_lag() {
    if RECORDER
        .get()
        .is_some_and(|recorder| recorder.observe_slow_lag(std::time::SystemTime::now()))
    {
        tracing::warn!(target: "healthz", "GET /health event-loop lag detected");
    }
}

pub(crate) fn payload() -> serde_json::Value {
    RECORDER.get().map_or_else(
        || serde_json::json!({"count": 0, "maxMs": 0}),
        |recorder| serde_json::to_value(recorder.snapshot()).expect("stall stats serialize"),
    )
}
