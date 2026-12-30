//! Loops Go starts in `app/server.go` `OnStart`. Each one reads its settings on every pass, so a
//! dashboard change needs no restart, and each stops on the shared shutdown signal.

use std::{sync::Arc, time::Duration};

use tokio_util::sync::CancellationToken;

use crate::AppState;

const RETENTION_INITIAL_DELAY: Duration = Duration::from_secs(60);
const RETENTION_INTERVAL: Duration = Duration::from_secs(6 * 3600);
const RUN_LOG_INTERVAL: Duration = Duration::from_secs(60);
/// Go `retentionMaxRows`: the row ceiling when the operator set none.
const DEFAULT_MAX_REQUEST_RECORDS: usize = 5000;
const KEY_HOURS_INTERVAL: Duration = Duration::from_secs(60);
/// Pause between two batches of an old database, so the usage writer gets its turn.
const KEY_HOURS_PAUSE: Duration = Duration::from_millis(50);
const UPTIME_DEFAULT_INTERVAL: Duration = Duration::from_secs(60);
const UPTIME_PUSH_TIMEOUT: Duration = Duration::from_secs(10);

/// Starts every background loop the binary owns outside the `busbar-api` / `busbar-oauth` starters.
pub(crate) fn start(state: &AppState) {
    let stop = CancellationToken::new();
    let mut shutdown = state.shutdown.subscribe();
    let on_shutdown = stop.clone();
    tokio::spawn(async move {
        let _ = shutdown.recv().await;
        on_shutdown.cancel();
    });
    push_boot_pricing(state);
    // The first start on an older database reads every stored request once; later ones find nothing.
    let repo = state.repo.clone();
    tokio::task::spawn_blocking(move || {
        if let Err(error) = repo.fill_request_perf() {
            tracing::warn!(%error, "request speed numbers not filled");
        }
    });
    // Go `webhook.SetSource`: the notifier re-reads settings under its own 30s cache.
    let settings_db = state.db.clone();
    busbar_auth::webhook::set_source(Arc::new(move || {
        busbar_db::settings::get_settings(&settings_db).ok()
    }));
    busbar_chat::lanes::catalog_sync::start_background(state.chat.clone(), stop.clone());
    busbar_chat::model_list::start_prewarm(state.chat.clone(), stop.clone());
    start_retention(state, &stop);
    start_key_hours(state, &stop);
    start_uptime_heartbeat(state, &stop);
    if crate::daemon::is_background_process() {
        start_run_log_rotation(&stop);
    }
    // Go `executor.StartGeminiWebRotation`: renews the Gemini Web session cookies.
    busbar_executor::gemini_web_rotation::start(state.repo.clone(), stop.clone());
}

/// Go `ProvideRouter`: the operator price overlay is pushed once at boot.
fn push_boot_pricing(state: &AppState) {
    match busbar_db::settings::get_settings(&state.db) {
        Ok(settings) => busbar_api::admin::push_user_pricing(&settings),
        Err(error) => tracing::warn!(%error, "user pricing overlay not loaded"),
    }
}

/// Only `busbar start` trims the log, and a busy server that never restarts would fill the disk.
fn start_run_log_rotation(stop: &CancellationToken) {
    let stop = stop.clone();
    let paths = crate::daemon::Paths::resolve();
    tokio::spawn(async move {
        while !cancelled_after(&stop, RUN_LOG_INTERVAL).await {
            let paths = paths.clone();
            if let Ok(Err(error)) =
                tokio::task::spawn_blocking(move || crate::daemon::rotate_run_log(&paths)).await
            {
                tracing::warn!(%error, "background log not rotated");
            }
        }
    });
}

/// Go `db.StartRetentionLoop`: prunes `requestDetails` every 6h (and the usage ledger when the
/// operator set a window), first pass 60s after boot.
fn start_retention(state: &AppState, stop: &CancellationToken) {
    let repo = state.repo.clone();
    let db = state.db.clone();
    let stop = stop.clone();
    tokio::spawn(async move {
        if cancelled_after(&stop, RETENTION_INITIAL_DELAY).await {
            return;
        }
        loop {
            let (repo, db) = (repo.clone(), db.clone());
            if let Err(error) = tokio::task::spawn_blocking(move || retention_pass(&repo, &db)).await {
                tracing::warn!(%error, "[RETENTION] pass panicked");
            }
            if cancelled_after(&stop, RETENTION_INTERVAL).await {
                return;
            }
        }
    });
}

/// One pass; failures log and the next tick retries because pruning only costs disk.
pub(crate) fn retention_pass(repo: &busbar_db::repo::Repo, db: &busbar_db::Db) -> usize {
    let settings = busbar_db::settings::get_settings(db).unwrap_or_default();
    let retention = u64::try_from(settings.retention_days)
        .ok()
        .filter(|days| *days > 0)
        .map_or(busbar_db::usage::DEFAULT_REQUEST_DETAIL_RETENTION, |days| {
            Duration::from_secs(days * 86_400)
        });
    let max_rows = usize::try_from(settings.max_request_records)
        .ok()
        .filter(|rows| *rows > 0)
        .unwrap_or_else(|| repo.request_detail_row_cap(DEFAULT_MAX_REQUEST_RECORDS));
    let mut pruned = 0;
    match repo.prune_request_details(retention, max_rows) {
        Ok(result) if result.total() > 0 => {
            tracing::info!(
                total = result.total(),
                by_age = result.by_age,
                by_size = result.by_size,
                "[RETENTION] pruned requestDetails rows"
            );
            pruned += result.total();
        }
        Ok(_) => {}
        Err(error) => tracing::warn!(%error, "[RETENTION] prune failed"),
    }
    match repo.prune_node_thought_signatures() {
        Ok(rows) if rows > 0 => {
            tracing::info!(rows, "[RETENTION] pruned expired thought signatures of Busbar 1.x");
            pruned += rows;
        }
        Ok(_) => {}
        Err(error) => tracing::warn!(%error, "[RETENTION] thought signature prune failed"),
    }
    if let Some(days) = u64::try_from(settings.usage_history_retention_days)
        .ok()
        .filter(|days| *days > 0)
    {
        let window = Duration::from_secs(days * 86_400);
        match repo.count_expired_usage_history(window) {
            Ok((0, _)) => {}
            Ok(_) => match repo.prune_usage_history(window) {
                Ok(result) => {
                    tracing::info!(
                        rows = result.rows,
                        cutoff = %result.cutoff,
                        carried_tokens = result.carried_tokens,
                        "[RETENTION] pruned usageHistory rows"
                    );
                    pruned += result.rows;
                }
                Err(error) => tracing::warn!(%error, "[RETENTION] usage ledger prune failed"),
            },
            Err(error) => tracing::warn!(%error, "[RETENTION] usage ledger count failed"),
        }
    }
    if pruned > 0
        && let Err(error) = db.with(|conn| {
            conn.execute_batch("PRAGMA optimize")
                .map_err(|error| busbar_core::Error::Db(error.to_string()))
        })
    {
        tracing::warn!(%error, "[RETENTION] PRAGMA optimize failed");
    }
    pruned
}

/// Keeps the hourly sums behind the usage-by-key page up to date. The first start on an older
/// database adds every stored usage row, in small batches.
fn start_key_hours(state: &AppState, stop: &CancellationToken) {
    let repo = state.repo.clone();
    let stop = stop.clone();
    tokio::spawn(async move {
        loop {
            let repo = repo.clone();
            let pause = match tokio::task::spawn_blocking(move || repo.fold_usage_key_hours()).await {
                Ok(Ok(true)) => KEY_HOURS_PAUSE,
                Ok(Ok(false)) => KEY_HOURS_INTERVAL,
                Ok(Err(error)) => {
                    tracing::warn!(%error, "hourly key usage not updated");
                    KEY_HOURS_INTERVAL
                }
                Err(error) => {
                    tracing::warn!(%error, "hourly key usage update panicked");
                    KEY_HOURS_INTERVAL
                }
            };
            if cancelled_after(&stop, pause).await {
                return;
            }
        }
    });
}

/// Go `uptime.Loop`: pushes `up` to the Uptime Kuma URL saved in settings on the saved interval.
fn start_uptime_heartbeat(state: &AppState, stop: &CancellationToken) {
    let db = state.db.clone();
    let http = state.http.clone();
    let stop = stop.clone();
    tokio::spawn(async move {
        loop {
            let settings = busbar_db::settings::get_settings(&db).unwrap_or_default();
            let interval = u64::try_from(settings.uptime_kuma_interval)
                .ok()
                .filter(|seconds| *seconds > 0)
                .map_or(UPTIME_DEFAULT_INTERVAL, Duration::from_secs);
            if cancelled_after(&stop, interval).await {
                return;
            }
            // Read again after the sleep: a URL saved meanwhile must be the one pushed.
            let settings = busbar_db::settings::get_settings(&db).unwrap_or_default();
            if !settings.uptime_kuma_enabled || settings.uptime_kuma_push_url.trim().is_empty() {
                continue;
            }
            if let Err(error) = push_heartbeat(&http, &settings.uptime_kuma_push_url).await {
                tracing::warn!(%error, "[uptime] heartbeat push failed");
            }
        }
    });
}

/// Go `uptime.HTTPPusher.Push` with status `up`: `<base>/up`, a trailing `/up` or `/down` replaced.
pub(crate) async fn push_heartbeat(http: &reqwest::Client, push_url: &str) -> Result<(), String> {
    let mut base = push_url.trim().trim_end_matches('/');
    if let Some((head, last)) = base.rsplit_once('/')
        && matches!(last, "up" | "down")
    {
        base = head;
    }
    if base.is_empty() {
        return Err("uptime: push URL has no host".into());
    }
    let response = http
        .get(format!("{base}/up"))
        .timeout(UPTIME_PUSH_TIMEOUT)
        .send()
        .await
        .map_err(|error| format!("uptime: push: {error}"))?;
    let code = response.status();
    if code.is_success() {
        Ok(())
    } else {
        Err(format!("uptime: push status {}", code.as_u16()))
    }
}

/// True when `stop` fired before `delay` elapsed.
async fn cancelled_after(stop: &CancellationToken, delay: Duration) -> bool {
    tokio::select! {
        () = stop.cancelled() => true,
        () = tokio::time::sleep(delay) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_retention_pass_drops_the_expired_signatures_of_busbar_1() {
        let dir = tempfile::tempdir().expect("dir");
        let db = busbar_db::Db::open(dir.path().join("data.sqlite")).expect("db");
        busbar_db::schema::ensure_core_schema(&db).expect("schema");
        let repo = busbar_db::repo::Repo::new(db.clone());
        repo.set_kv("gemini_thought_signatures", "call", r#"{"signature":"s","expiresAt":1}"#).expect("row");
        assert_eq!(retention_pass(&repo, &db), 1);
        assert_eq!(repo.get_kv("gemini_thought_signatures", "call").expect("read"), "");
    }
}
