//! Decoded `providerConnections.data` blob (Go `shared.ConnectionData`, `conn_data_memo.go`,
//! `conn_identity.go`).

use std::collections::HashMap;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use busbar_db::repo::ProviderConnection;
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{Map, Value};

/// Parsed fields of a connection's data blob plus the per-request hydrated scalars.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ConnectionData {
    pub api_key: String,
    pub access_token: String,
    pub auth_type: String,
    pub base_url: String,
    pub proxy_pool_id: String,
    pub connection_proxy_enabled: bool,
    pub connection_proxy_url: String,
    pub connection_no_proxy: String,
    pub strict_proxy: bool,
    pub allow_private_networking: bool,
    pub ignore_rate_limit: bool,
    pub media_enabled: Option<bool>,
    pub is_media_active: Option<bool>,
    pub disabled_kinds: Vec<String>,
    pub provider_specific_data: Map<String, Value>,
    /// How the connection rotates over the active pools, when it names no single one.
    #[serde(skip)]
    pub proxy_rotate: Option<&'static str>,
    #[serde(skip)]
    pub resolved_proxy_url: String,
    #[serde(skip)]
    pub resolved_proxy_is_relay: bool,
    #[serde(skip)]
    pub resolved_proxy_pool: String,
    #[serde(skip)]
    pub provider: String,
}

impl ConnectionData {
    /// The pool and endpoint the dashboard stores under `providerSpecificData` count when the
    /// top-level keys are empty.
    pub fn hoist_provider_specific(&mut self) {
        if self.proxy_pool_id.is_empty()
            && let Some(pool) = self
                .provider_specific_data
                .get("proxyPoolId")
                .and_then(Value::as_str)
            && !pool.is_empty()
            && pool != "__none__"
        {
            self.proxy_pool_id = pool.to_owned();
        }
        if self.base_url.is_empty()
            && let Some(url) = self
                .provider_specific_data
                .get("baseUrl")
                .and_then(Value::as_str)
            && !url.trim().is_empty()
        {
            self.base_url = url.trim().to_owned();
        }
    }
}

const MEMO_MAX: usize = 512;

static MEMO: LazyLock<Mutex<HashMap<String, ConnectionData>>> =
    LazyLock::new(|| Mutex::new(HashMap::with_capacity(64)));
static DECODES: AtomicUsize = AtomicUsize::new(0);

/// How many blobs were actually decoded (memo misses); lets a test prove a hit skips the decode.
pub fn connection_data_decodes() -> usize {
    DECODES.load(Ordering::Relaxed)
}

/// Empties the memo so a test measures a cold cache.
pub fn reset_connection_data_memo() {
    MEMO.lock().clear();
}

/// Decode a connection data blob, memoized on its raw bytes. `None` when it cannot be read at
/// all; an empty blob is an empty connection. A hit hands back a copy of the cached struct, so
/// the scalars callers hydrate never reach the memo.
pub fn parse_connection_data(raw: &str) -> Option<ConnectionData> {
    if raw.is_empty() {
        return Some(ConnectionData::default());
    }
    if let Some(cached) = MEMO.lock().get(raw) {
        return Some(cached.clone());
    }
    DECODES.fetch_add(1, Ordering::Relaxed);
    let parsed: ConnectionData = serde_json::from_str(raw).ok()?;
    let mut memo = MEMO.lock();
    if memo.len() >= MEMO_MAX {
        memo.clear();
    }
    memo.insert(raw.to_owned(), parsed.clone());
    Some(parsed)
}

/// A connection's user-facing label, "" when it has none (nil-safe for the virtual no-auth row).
pub fn conn_obj_name(conn: Option<&ProviderConnection>) -> String {
    conn.and_then(|conn| conn.name.clone()).unwrap_or_default()
}

pub fn conn_obj_email(conn: Option<&ProviderConnection>) -> String {
    conn.and_then(|conn| conn.email.clone()).unwrap_or_default()
}
