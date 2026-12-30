//! Busbar `proxyLogBuffer.js`: the newest proxied upstream attempts, in memory only.

use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::{LazyLock, Mutex, PoisonError};

use busbar_core::{Error, Result};
use serde::Serialize;

use crate::ExecResponse;

tokio::task_local! {
    /// The connection of the upstream attempt in flight, and whether it has written a row.
    static ATTEMPT: (String, Cell<bool>);
}

/// How a request leaves through a proxy: the row's `via`, proxy URL and target URL.
pub struct Route {
    pub(crate) via: &'static str,
    pub(crate) proxy: String,
    pub(crate) target: String,
}

/// The proxy a request to `target` leaves through, `None` when it goes direct.
pub fn route(relay: Option<&str>, proxy_url: Option<&str>, target: &str) -> Option<Route> {
    match relay {
        Some(relay) => Some(Route { via: "relay", proxy: relay.to_owned(), target: target.to_owned() }),
        None => crate::proxy::proxied_route(proxy_url, target, &crate::pool::process_env),
    }
}

/// Runs one upstream attempt of `connection_id`: rows written inside carry that id, and an
/// executor that sends on its own client, so writes none, gets one row here.
pub async fn attempt(
    route: Option<Route>,
    connection_id: &str,
    run: std::pin::Pin<Box<dyn Future<Output = Result<ExecResponse>> + Send + '_>>,
) -> Result<ExecResponse> {
    let Some(route) = route else {
        return run.await;
    };
    ATTEMPT
        .scope((connection_id.to_owned(), Cell::new(false)), async move {
            let started = std::time::Instant::now();
            let result = run.await;
            if !ATTEMPT.with(|(_, written)| written.get()) {
                let latency = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                let (status, error) = match &result {
                    Ok(response) => (Some(response.status), None),
                    Err(Error::Upstream { status, .. }) => (Some(*status), None),
                    Err(error) => (None, Some(error.to_string())),
                };
                record(route.via, &route.proxy, &route.target, status, error.as_deref(), latency);
            }
            result
        })
        .await
}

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
    let connection_id = ATTEMPT
        .try_with(|(id, written)| {
            written.set(true);
            id.clone()
        })
        .ok()
        .filter(|id| !id.is_empty());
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
        connection_id,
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
