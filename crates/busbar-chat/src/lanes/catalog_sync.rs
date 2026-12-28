//! models.dev catalog sync (Go `providers.SyncModelCatalog` / `StartBackgroundCatalogSync`).

use std::{
    collections::BTreeMap,
    sync::{LazyLock, Mutex},
    time::Duration,
};

use busbar_providers::catalog::{self, CatalogModelInput, RawCatalog, SyncedCatalog};
use tokio_util::sync::CancellationToken;

use crate::{ChatState, lanes::catalog::CatalogSyncStatus};

/// Go waits this long after boot before the first sync, so startup never queues behind it.
const FIRST_SYNC_DELAY: Duration = Duration::from_secs(30);
const SYNC_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_BODY_BYTES: usize = 50 << 20;
const KV_SCOPE: &str = "providerCatalog";
const KV_KEY: &str = "modelsDev";

#[derive(Default)]
struct SyncState {
    running: bool,
    last_sync: String,
    last_error: String,
    etag: String,
    model_count: usize,
}

static STATE: LazyLock<Mutex<SyncState>> = LazyLock::new(Mutex::default);

fn state() -> std::sync::MutexGuard<'static, SyncState> {
    STATE.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Go `GetCatalogState` plus the fixed URL and interval the status route reports.
pub fn status() -> CatalogSyncStatus {
    let state = state();
    CatalogSyncStatus {
        running: state.running,
        last_sync: state.last_sync.clone(),
        last_error: state.last_error.clone(),
        etag: state.etag.clone(),
        model_count: state.model_count,
        ..CatalogSyncStatus::empty()
    }
}

fn record_error(error: String) -> String {
    state().last_error.clone_from(&error);
    error
}

/// Clears the `running` flag on every exit path, including a dropped request.
struct Running;

impl Drop for Running {
    fn drop(&mut self) {
        state().running = false;
    }
}

/// One download, merge and store pass. Go refuses a second concurrent pass and answers
/// `If-None-Match` with the last etag, treating 304 as success with nothing to do.
pub async fn sync(chat: &ChatState) -> Result<(), String> {
    let etag = {
        let mut state = state();
        if state.running {
            return Err("sync already in progress".into());
        }
        state.running = true;
        state.etag.clone()
    };
    let _running = Running;
    let url = catalog::MODELS_DEV_CATALOG_URL;
    let client = chat
        .http_pool
        .client(None, "", url, false)
        .await
        .map_err(|error| format!("create catalog request: {error}"))?;
    let mut request = client.get(url).timeout(SYNC_TIMEOUT);
    if !etag.is_empty() {
        request = request.header("If-None-Match", etag);
    }
    let response = request
        .send()
        .await
        .map_err(|error| record_error(format!("catalog request failed: {error}")))?;
    let status = response.status();
    if status == reqwest::StatusCode::NOT_MODIFIED {
        tracing::info!("[catalog_sync] catalog not modified (304)");
        return Ok(());
    }
    if !status.is_success() {
        return Err(record_error(format!(
            "catalog sync non-200 status: {}",
            status.as_u16()
        )));
    }
    let new_etag = response
        .headers()
        .get("etag")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let body = response
        .bytes()
        .await
        .map_err(|error| format!("read catalog body: {error}"))?;
    if body.len() > MAX_BODY_BYTES {
        return Err("read catalog body: response exceeds 50 MiB".into());
    }
    // models.dev is provider id -> {models: {model id -> model}} (Go `catalog_sync.go`).
    #[derive(serde::Deserialize)]
    struct Provider {
        #[serde(default)]
        models: BTreeMap<String, CatalogModelInput>,
    }
    let raw: RawCatalog = serde_json::from_slice::<BTreeMap<String, Provider>>(&body)
        .map_err(|error| record_error(format!("decode catalog json: {error}")))?
        .into_iter()
        .map(|(id, provider)| (id, provider.models))
        .collect();
    let synced_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let synced = catalog::merge_catalog(&raw, synced_at.clone(), new_etag.clone());
    let count = synced.models.len();
    // The in-memory catalog goes live first: a failed store only costs the next boot's warm start.
    catalog::set_synced_catalog(synced.clone());
    crate::lanes::catalog::install_pricing_lookup();
    {
        let mut state = state();
        state.last_sync = synced_at;
        state.last_error.clear();
        state.etag = new_etag;
        state.model_count = count;
    }
    match serde_json::to_string(&synced) {
        Ok(serialized) => {
            if let Err(error) = chat.repo.set_kv(KV_SCOPE, KV_KEY, &serialized) {
                tracing::warn!(%error, "[catalog_sync] store catalog failed");
            }
        }
        Err(error) => tracing::warn!(%error, "[catalog_sync] encode catalog failed"),
    }
    tracing::info!(
        models = count,
        providers = synced.providers.len(),
        "[catalog_sync] catalog synchronized successfully"
    );
    Ok(())
}

/// Go `StartBackgroundCatalogSync`: records the stored catalog, then syncs 30s after boot and
/// every 24h.
pub fn start_background(chat: ChatState, stop: CancellationToken) {
    if let Ok(raw) = chat.repo.get_kv(KV_SCOPE, KV_KEY)
        && let Ok(stored) = serde_json::from_str::<SyncedCatalog>(&raw)
    {
        let mut state = state();
        state.last_sync = stored.synced_at;
        state.model_count = stored.models.len();
    }
    tokio::spawn(async move {
        let mut delay = FIRST_SYNC_DELAY;
        loop {
            tokio::select! {
                () = stop.cancelled() => return,
                () = tokio::time::sleep(delay) => {}
            }
            if let Err(error) = sync(&chat).await {
                tracing::warn!(%error, "[catalog_sync] sync failed");
            }
            delay = Duration::from_secs(catalog::CATALOG_SYNC_INTERVAL_SECS);
        }
    });
}
