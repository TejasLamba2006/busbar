//! Busbar `proxyLogBuffer.js`: the newest proxied upstream attempts, in memory only.

use std::collections::VecDeque;
use std::sync::{LazyLock, Mutex, PoisonError};

use serde::Serialize;

const CAP: usize = 1000;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyLogEntry {
    pub id: u64,
    pub ts: i64,
    /// `relay`, `connection` or `env`.
    pub via: &'static str,
    pub proxy: String,
    pub host: String,
    pub status: Option<u16>,
    pub ok: bool,
    pub error: Option<String>,
    pub latency_ms: u64,
    pub connection_id: Option<String>,
}

#[derive(Default)]
struct Buffer {
    logs: VecDeque<ProxyLogEntry>,
    last_id: u64,
}

static BUFFER: LazyLock<Mutex<Buffer>> = LazyLock::new(Mutex::default);

/// Scheme, host and port only: a proxy URL's credentials never reach the log.
fn mask(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(url) => format!(
            "{}://{}{}",
            url.scheme(),
            url.host_str().unwrap_or_default(),
            url.port().map(|port| format!(":{port}")).unwrap_or_default()
        ),
        Err(_) => "invalid".into(),
    }
}

/// Records one proxied attempt; `target` is the upstream URL (only its host is kept).
pub(crate) fn record(
    via: &'static str,
    proxy: &str,
    target: &str,
    status: Option<u16>,
    error: Option<&str>,
    latency_ms: u64,
) {
    let host = url::Url::parse(target)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_default();
    let mut buffer = BUFFER.lock().unwrap_or_else(PoisonError::into_inner);
    buffer.last_id += 1;
    let entry = ProxyLogEntry {
        id: buffer.last_id,
        ts: chrono::Utc::now().timestamp_millis(),
        via,
        proxy: mask(proxy),
        host,
        ok: status.is_some_and(|status| (200..300).contains(&status)),
        status,
        error: error.map(|error| error.chars().take(200).collect()),
        latency_ms,
        connection_id: None,
    };
    buffer.logs.push_back(entry);
    if buffer.logs.len() > CAP {
        buffer.logs.pop_front();
    }
}

/// The newest `limit` entries with an id above `since`, and how many are held.
pub fn proxy_logs(limit: usize, since: u64) -> (Vec<ProxyLogEntry>, usize) {
    let buffer = BUFFER.lock().unwrap_or_else(PoisonError::into_inner);
    let newer: Vec<&ProxyLogEntry> = buffer.logs.iter().filter(|log| log.id > since).collect();
    let skip = newer.len().saturating_sub(limit.clamp(1, CAP));
    (newer[skip..].iter().map(|log| (*log).clone()).collect(), buffer.logs.len())
}

pub fn clear_proxy_logs() {
    BUFFER.lock().unwrap_or_else(PoisonError::into_inner).logs.clear();
}
