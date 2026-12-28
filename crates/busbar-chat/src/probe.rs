//! Go `handlerutil.WithProbeContext`: a dashboard Test / auto-ping request. A probe reaches the
//! upstream through cooldowns and locks, and leaves no trace: no parking, no unlock, no usage.

use std::future::Future;

tokio::task_local! {
    static PROBE: bool;
}

/// Whether the current request is a probe.
pub fn is_probe() -> bool {
    PROBE.try_with(|probe| *probe).unwrap_or(false)
}

/// Runs `future` as a probe.
pub async fn scope<F: Future>(future: F) -> F::Output {
    PROBE.scope(true, future).await
}
