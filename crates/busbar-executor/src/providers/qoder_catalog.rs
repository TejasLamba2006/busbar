//! Qoder `model_config` cache (Go `qoder_catalog.go`, `qoder_catalog_refresh.go`).
//!
//! `model_config` is not derivable from the request: Qoder publishes it in the live catalogue
//! and expects it echoed back inside the chat payload, so chat fetches the catalogue itself.

use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

use parking_lot::RwLock;
use serde_json::{Map, Value, json};

use super::{
    qoder_aliases,
    qoder_cosy::{QoderCosyCreds, build_cosy_headers},
    qoder_credentials::{Doer, QoderError},
    qoder_endpoints::{self, Region},
    qoder_request::model_key,
};

/// Upstream's cache TTL; the retry window below covers the unfetched-catalog case instead.
pub(crate) const CATALOG_TTL: Duration = Duration::from_secs(3600);
/// Holds non-forced fetches off after a failed attempt on a credential with no live snapshot.
/// Forced fetches (chat's last resort, the post-login fill) ignore it.
pub(crate) const CATALOG_RETRY_WINDOW: Duration = Duration::from_secs(30);

pub(crate) const HOLDOFF_MESSAGE: &str =
    "qoder: model catalogue fetch failed recently; retrying shortly";

/// One credential's snapshot. A placeholder (no configs, no expiry) only records the attempt,
/// and every config reader treats it as a miss.
#[derive(Clone, Default)]
pub(crate) struct Catalog {
    /// Every entry the account published, `enable:false` ones included: chat needs the config
    /// of a model the IDE hides just as much as of a visible one.
    pub raw_configs: HashMap<String, Map<String, Value>>,
    /// Every advertised id (raw keys and sanitized display names) to the raw key.
    pub names: HashMap<String, String>,
    pub attempted_at: Option<Instant>,
    pub expires_at: Option<Instant>,
}

impl Catalog {
    fn expired(&self) -> bool {
        self.expires_at.is_none_or(|at| Instant::now() > at)
    }
}

pub(crate) static CATALOGS: LazyLock<RwLock<HashMap<String, Arc<Catalog>>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));
static FLIGHTS: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Go `qoderCatalogKey`: the user id plus the token kind keeps two accounts, and a PAT-versus-
/// device-token pair on one account, from sharing an entry one of them could not fetch.
pub(crate) fn catalog_key(creds: &QoderCosyCreds, region: Region) -> String {
    format!("{region:?}\0{}\0{}", creds.user_id, creds.auth_token)
}

/// Go `qoderDefensiveCopy`: the caller mutates `model_config` when applying a context tier, so a
/// shared cached map must never be handed out directly.
fn defensive_copy(config: Option<&Map<String, Value>>, key: &str) -> Option<Map<String, Value>> {
    let mut copied = config?.clone();
    copied.insert("key".into(), json!(key));
    Some(copied)
}

fn live_entry(creds: &QoderCosyCreds, region: Region) -> Option<Arc<Catalog>> {
    CATALOGS
        .read()
        .get(&catalog_key(creds, region))
        .filter(|entry| !entry.expired())
        .cloned()
}

/// Go `qoderCachedModelConfig`: never touches the network.
pub(crate) fn cached_model_config(
    creds: &QoderCosyCreds,
    region: Region,
    key: &str,
) -> Option<Map<String, Value>> {
    let entry = live_entry(creds, region)?;
    defensive_copy(entry.raw_configs.get(key), key)
}

/// Go `qoderCachedModelConfigAny`: a live entry regardless of model key.
pub(crate) fn cached_catalog(creds: &QoderCosyCreds, region: Region) -> Option<Arc<Catalog>> {
    live_entry(creds, region)
}

/// Go `qoderCatalogKeyForID`: the cached-catalog half of [`resolve_model_key`].
pub(crate) fn catalog_key_for_id(
    creds: &QoderCosyCreds,
    region: Region,
    id: &str,
) -> Option<String> {
    qoder_aliases::key_from_names(&live_entry(creds, region)?.names, id)
}

/// Go `qoderResolveModelKey`: qualifier stripped, then the live catalog's names, then the static
/// alias table, then pass-through. The catalog wins so an account whose display names differ
/// from the marketing names resolves the way its own model list says.
pub(crate) fn resolve_model_key(creds: &QoderCosyCreds, region: Region, model: &str) -> String {
    let key = model_key(model);
    if key.is_empty() {
        return key;
    }
    if let Some(canonical) = catalog_key_for_id(creds, region, &key) {
        return canonical;
    }
    qoder_aliases::static_alias(&key).map_or(key, str::to_owned)
}

/// Go `qoderStaticModelConfigs`: the frontier pair Sonus/Cantus is often absent from the
/// per-account list even for accounts that can use it, and chat does not validate
/// `model_config.key` against the catalog. A fallback only: a live entry always wins.
pub(crate) fn static_model_config(key: &str) -> Option<Map<String, Value>> {
    let display = match key {
        "smodel" => "Sonus",
        "cmodel" => "Cantus",
        _ => return None,
    };
    let Value::Object(config) = json!({
        "model": "", "format": "openai", "source": "system", "url": "",
        "key": key, "display_name": display,
        "is_vl": true, "is_reasoning": true, "max_input_tokens": 180000,
    }) else {
        return None;
    };
    Some(config)
}

/// Go `qoderConfigFromCatalog`: the snapshot's own names win over the static alias table. The
/// returned copy carries the raw key, never the friendly id: `model_config.key` routes the chat.
fn config_from_catalog(catalog: &Catalog, id: &str) -> Option<Map<String, Value>> {
    let mut key = model_key(id);
    if let Some(canonical) = qoder_aliases::key_from_names(&catalog.names, &key) {
        key = canonical;
    } else if let Some(alias) = qoder_aliases::static_alias(&key) {
        key = alias.to_owned();
    }
    defensive_copy(catalog.raw_configs.get(&key), &key)
}

/// Go `qoderModelConfig`: resolves `model_config` for a model key, fetching the live catalogue
/// when the cache cannot answer. It force-refreshes once before giving up (a first request has
/// an empty cache by definition), and the static blocks are the last resort.
pub(crate) async fn model_config(
    doer: &dyn Doer,
    creds: &QoderCosyCreds,
    region: Region,
    requested: &str,
) -> Result<Map<String, Value>, QoderError> {
    let resolved = resolve_model_key(creds, region, requested);
    if let Some(config) = cached_model_config(creds, region, &resolved) {
        return Ok(config);
    }
    if let Ok(catalog) = fetch_catalog(doer, creds, region, false).await
        && let Some(config) = config_from_catalog(&catalog, requested)
    {
        return Ok(config);
    }
    let refreshed = fetch_catalog(doer, creds, region, true).await?;
    if let Some(config) = config_from_catalog(&refreshed, requested) {
        return Ok(config);
    }
    if let Some(config) = static_model_config(&resolved) {
        return Ok(config);
    }
    Err(QoderError::BadRequest(format!(
        "qoder: model_config for {requested:?} not yet known (run a model list fetch or check upstream connectivity)"
    )))
}

/// Go `qoderCatalogRetryHoldoff`: only a credential without a live snapshot obeys the window;
/// an expired but filled entry still refetches (its stale configs stay usable meanwhile).
pub(crate) fn retry_holdoff(creds: &QoderCosyCreds, region: Region) -> bool {
    let guard = CATALOGS.read();
    let Some(entry) = guard.get(&catalog_key(creds, region)) else {
        return false;
    };
    entry.raw_configs.is_empty()
        && entry
            .attempted_at
            .is_some_and(|at| at.elapsed() < CATALOG_RETRY_WINDOW)
}

/// Go `qoderRecordCatalogAttempt`: stamps the fetch start, creating an empty placeholder when
/// none exists.
fn record_attempt(creds: &QoderCosyCreds, region: Region) {
    let mut guard = CATALOGS.write();
    let key = catalog_key(creds, region);
    let mut entry = guard
        .get(&key)
        .map(|entry| (**entry).clone())
        .unwrap_or_default();
    entry.attempted_at = Some(Instant::now());
    guard.insert(key, Arc::new(entry));
}

/// Go `qoderFetchCatalog`: concurrent misses for one credential collapse into one upstream
/// request; forced callers bypass the cache and get their own fetch.
pub(crate) async fn fetch_catalog(
    doer: &dyn Doer,
    creds: &QoderCosyCreds,
    region: Region,
    force: bool,
) -> Result<Arc<Catalog>, QoderError> {
    if creds.user_id.is_empty() {
        return Err(QoderError::Other(
            "qoder: model catalogue needs the account user id — re-authorize this connection"
                .into(),
        ));
    }
    if creds.auth_token.is_empty() {
        return Err(QoderError::Other(
            "qoder: model catalogue needs an auth token".into(),
        ));
    }
    if force {
        return fetch_catalog_once(doer, creds, region).await;
    }
    if retry_holdoff(creds, region) {
        return Err(QoderError::Other(HOLDOFF_MESSAGE.into()));
    }
    let key = catalog_key(creds, region);
    let flight = FLIGHTS
        .lock()
        .expect("Qoder catalog flight mutex poisoned")
        .entry(key)
        .or_default()
        .clone();
    let _leader = flight.lock().await;
    if let Some(cached) = cached_catalog(creds, region) {
        return Ok(cached);
    }
    if retry_holdoff(creds, region) {
        return Err(QoderError::Other(HOLDOFF_MESSAGE.into()));
    }
    fetch_catalog_once(doer, creds, region).await
}

/// Go `qoderFetchCatalogOnce`: the COSY-signed GET of `/algo/api/v2/model/list`.
async fn fetch_catalog_once(
    doer: &dyn Doer,
    creds: &QoderCosyCreds,
    region: Region,
) -> Result<Arc<Catalog>, QoderError> {
    record_attempt(creds, region);
    let model_list_url =
        qoder_endpoints::endpoints_for(qoder_endpoints::provider_id_for_region(region))
            .model_list_url_for_token(&creds.auth_token);
    let mut headers =
        build_cosy_headers(&[], model_list_url, creds, None).map_err(QoderError::Other)?;
    headers.insert("Accept".into(), "application/json".into());
    // gzip triggers signature validation on Qoder's CDN; force identity.
    headers.insert("Accept-Encoding".into(), "identity".into());
    let (status, body) = doer
        .send("GET", model_list_url, &headers, None)
        .await
        .map_err(|error| QoderError::Other(format!("qoder model list: {error}")))?;
    if !(200..300).contains(&status) {
        return Err(QoderError::Other(format!(
            "qoder model list returned {status}"
        )));
    }
    let parsed: Value = serde_json::from_slice(&body)
        .map_err(|error| QoderError::Other(format!("qoder model list was not JSON: {error}")))?;
    let raw_configs = parsed
        .get("chat")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .filter_map(|entry| {
            let key = entry.get("key")?.as_str().filter(|key| !key.is_empty())?;
            Some((key.to_owned(), entry.clone()))
        })
        .collect::<HashMap<_, _>>();
    if raw_configs.is_empty() {
        return Err(QoderError::Other(
            "qoder model list carried no models".into(),
        ));
    }
    let now = Instant::now();
    let catalog = Arc::new(Catalog {
        names: qoder_aliases::catalog_names(&raw_configs),
        raw_configs,
        attempted_at: Some(now),
        expires_at: Some(now + CATALOG_TTL),
    });
    CATALOGS
        .write()
        .insert(catalog_key(creds, region), catalog.clone());
    Ok(catalog)
}

/// Go `RefreshQoderCatalog`: the post-login fill. Failure leaves any existing snapshot in place.
/// OAuth owns the bounded, best-effort request lifecycle; this only fills executor cache.
/// `origin` rewrites the upstream host for tests; production callers pass `None`.
pub async fn refresh_qoder_catalog(
    client: &reqwest::Client,
    provider: &str,
    user_id: &str,
    auth_token: &str,
    machine_id: &str,
    origin: Option<&str>,
) -> Result<(), String> {
    if auth_token.trim().is_empty() || super::qoder_cosy::is_qoder_pat(auth_token) || user_id.is_empty() {
        return Ok(());
    }
    let creds = QoderCosyCreds {
        user_id: user_id.to_owned(),
        auth_token: auth_token.to_owned(),
        machine_id: machine_id.to_owned(),
        ..QoderCosyCreds::default()
    };
    let doer = super::qoder_credentials::ClientDoer {
        client: client.clone().into(),
        origin: origin.map(str::to_owned),
    };
    let region = super::qoder_endpoints::region_of(provider);
    fetch_catalog(&doer, &creds, region, true)
        .await
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// Go `endpoints.ModelListURLForToken` for a provider id or alias (`qdteam` is the CN Teams
/// deployment): where one account's signed model list is read.
pub fn qoder_model_list_url(provider: &str, token: &str) -> &'static str {
    let resolved = busbar_providers::registry::resolve_alias(provider);
    qoder_endpoints::endpoints_for(resolved).model_list_url_for_token(token)
}

/// The signed, account-bound model list of Go `fetchQoderLiveCatalog`: the raw `chat` entries,
/// `enable:false` ones included. A PAT is traded for a job token first (the user id is looked up
/// when the connection stores none). `None` on any failure so the caller keeps its static list.
/// `origin` rewrites the upstream host for tests; production callers pass `None`.
pub async fn fetch_qoder_account_models(
    client: &reqwest::Client,
    provider: &str,
    token: &str,
    user_id: &str,
    machine_id: &str,
    origin: Option<&str>,
) -> Option<Vec<Value>> {
    if token.is_empty() {
        return None;
    }
    let resolved = busbar_providers::registry::resolve_alias(provider);
    let endpoints = qoder_endpoints::endpoints_for(resolved);
    let doer = super::qoder_credentials::ClientDoer {
        client: client.clone().into(),
        origin: origin.map(str::to_owned),
    };
    let mut token = token.to_owned();
    let mut user_id = user_id.to_owned();
    if super::qoder_cosy::is_qoder_pat(&token) {
        token = super::qoder_credentials::exchange_job_token(
            &doer,
            endpoints.job_token_exchange_url,
            &token,
        )
        .await
        .ok()
        .filter(|job| !job.is_empty())?;
        if user_id.is_empty() {
            user_id =
                super::qoder_credentials::fetch_user_id(&doer, endpoints.user_info_url, &token)
                    .await;
        }
    }
    if user_id.is_empty() {
        return None;
    }
    let url = endpoints.model_list_url_for_token(&token);
    let creds = QoderCosyCreds {
        user_id,
        auth_token: token,
        machine_id: machine_id.to_owned(),
        ..QoderCosyCreds::default()
    };
    let mut headers = build_cosy_headers(&[], url, &creds, None).ok()?;
    headers.insert("Accept".into(), "application/json".into());
    // gzip triggers signature validation on Qoder's CDN; force identity.
    headers.insert("Accept-Encoding".into(), "identity".into());
    let (status, body) = doer.send("GET", url, &headers, None).await.ok()?;
    if !(200..300).contains(&status) {
        return None;
    }
    let parsed: Value = serde_json::from_slice(&body).ok()?;
    Some(parsed.get("chat")?.as_array()?.clone())
}

#[cfg(test)]
pub(crate) async fn refresh_catalog(
    doer: &dyn Doer,
    creds: &QoderCosyCreds,
    region: Region,
) -> Result<(), QoderError> {
    fetch_catalog(doer, creds, region, true).await.map(|_| ())
}
