//! Headroom proxy management routes: lifecycle, extras, status and a reverse
//! proxy for the Headroom dashboard.

use std::{path::Path, sync::LazyLock, time::Duration};

use axum::{
    Json, Router,
    body::Body,
    extract::{Query, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::{any, get, post},
};
use futures::StreamExt;
use busbar_tokensaver::headroom_detect::{self, COMPRESSION_EXTRAS, DEFAULT_PORT, DEFAULT_URL};
use serde::Deserialize;
use serde_json::{Value, json};

use super::headroom_lifecycle as lifecycle;
use crate::ApiState;

const HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];
const CLIENT_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_DASHBOARD_HTML: usize = 8 << 20;
/// Narrower loopback set used by the reverse-proxy credential guard.
const PROXY_LOOPBACK: &[&str] = &["localhost", "127.0.0.1", "::1"];
const BAD_URL: &str = "Headroom URL must use http or https with a non-empty host";

/// Dashboard routes (`/api/headroom/*`).
pub(super) fn routes() -> Router<ApiState> {
    routes_at("/api/headroom")
}

/// Engine-group aliases (`/headroom/*`) the Go router mounts beside the dashboard ones.
pub(super) fn engine_routes() -> Router<ApiState> {
    routes_at("/headroom").route("/mcp", post(mcp))
}

/// Built-in headroom MCP endpoint (`POST /mcp`, Go `HeadroomHandler.HandleMCP`): one JSON-RPC
/// reply per request, always HTTP 200. The server is process-wide so its counters and session
/// memory survive across requests like Go's single `MCPServer`.
async fn mcp(State(state): State<ApiState>, body: axum::body::Bytes) -> Response {
    use busbar_tokensaver::{headroom_memory::MemoryStore, headroom_server::McpServer};
    static SERVER: std::sync::OnceLock<McpServer> = std::sync::OnceLock::new();
    let server = SERVER.get_or_init(|| {
        McpServer::new(
            Some(state.repo.clone()),
            std::sync::Arc::new(MemoryStore::default()),
        )
    });
    Json(server.handle("POST", &body)).into_response()
}

fn routes_at(prefix: &str) -> Router<ApiState> {
    Router::new()
        .route(&format!("{prefix}/status"), get(status))
        .route(&format!("{prefix}/start"), post(start))
        .route(&format!("{prefix}/restart"), post(restart))
        .route(&format!("{prefix}/stop"), post(stop))
        .route(
            &format!("{prefix}/extras"),
            get(extras).post(extras).delete(extras),
        )
        .route(&format!("{prefix}/proxy"), any(proxy))
        .route(&format!("{prefix}/proxy/{{*path}}"), any(proxy))
}

/// Client for the dashboard reverse proxy: bounded, and never follows redirects.
pub(super) fn build_client(timeout: Duration) -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap_or_default()
}

static CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| build_client(CLIENT_TIMEOUT));

struct Flags {
    url: String,
    engine: &'static str,
    code_aware: bool,
    kompress: bool,
}

/// Settings view; an unreadable or empty row falls back to the defaults.
fn settings(state: &ApiState) -> Flags {
    let data = busbar_db::settings::get_settings(&state.db).ok();
    Flags {
        url: data
            .as_ref()
            .map(|setting| setting.headroom_url.clone())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| DEFAULT_URL.into()),
        engine: data.as_ref().map_or("builtin", |setting| {
            busbar_tokensaver::headroom_process::normalize_engine(&setting.headroom_engine)
        }),
        code_aware: data
            .as_ref()
            .is_some_and(|setting| setting.headroom_code_aware),
        kompress: data
            .as_ref()
            .is_none_or(|setting| setting.headroom_kompress),
    }
}

/// The flat `{error, code}` shape the dashboard parses.
fn error(status: StatusCode, message: &str, code: &str) -> Response {
    let mut value = json!({"error": message});
    if !code.is_empty() {
        value["code"] = json!(code);
    }
    (status, Json(value)).into_response()
}

fn lifecycle_error(error_value: &lifecycle::HeadroomError, bad_request: &[&str]) -> Response {
    let code = error_value.code();
    let status = if bad_request.contains(&code) {
        StatusCode::BAD_REQUEST
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    };
    error(status, &error_value.to_string(), code)
}

async fn status(State(state): State<ApiState>) -> Json<Value> {
    let flags = settings(&state);
    let mut value = lifecycle::status(&CLIENT, &flags.url).await;
    value["url"] = json!(flags.url);
    value["managedPid"] = json!(lifecycle::managed_pid(&state.config.data_dir));
    value["engine"] = json!(flags.engine);
    Json(value)
}

async fn start(State(state): State<ApiState>) -> Response {
    start_inner(state, false).await
}

async fn restart(State(state): State<ApiState>) -> Response {
    start_inner(state, true).await
}

async fn start_inner(state: ApiState, restart: bool) -> Response {
    let flags = settings(&state);
    if !headroom_detect::is_loopback_url(&flags.url) {
        return error(
            StatusCode::BAD_REQUEST,
            "External Headroom proxies must be started outside Busbar",
            "EXTERNAL_PROXY",
        );
    }
    let port = busbar_tokensaver::headroom_process::parse_port(&flags.url).unwrap_or(DEFAULT_PORT);
    let data_dir = &state.config.data_dir;
    let result = if restart {
        lifecycle::restart(data_dir, port, flags.code_aware, flags.kompress).await
    } else {
        lifecycle::start(data_dir, port, flags.code_aware, flags.kompress, None).await
    };
    match result {
        Ok(started) => Json(json!({
            "success": true,
            "pid": started.pid,
            "alreadyRunning": started.already_running,
        }))
        .into_response(),
        Err(failure) => lifecycle_error(&failure, &["NOT_INSTALLED"]),
    }
}

/// Go `startHeadroomOnBoot`: spawns the local proxy sidecar when the operator enabled autostart.
/// The sidecar is detached and survives this process, so it is never tied to shutdown.
pub async fn start_on_boot(state: ApiState) {
    let Ok(data) = busbar_db::settings::get_settings(&state.db) else {
        return;
    };
    if !data.headroom_autostart {
        return;
    }
    let url = if data.headroom_url.is_empty() {
        DEFAULT_URL
    } else {
        &data.headroom_url
    };
    if !headroom_detect::is_loopback_url(url) {
        return;
    }
    let port = busbar_tokensaver::headroom_process::parse_port(url).unwrap_or(DEFAULT_PORT);
    match lifecycle::start(
        &state.config.data_dir,
        port,
        data.headroom_code_aware,
        data.headroom_kompress,
        None,
    )
    .await
    {
        Ok(started) if started.already_running => tracing::info!(
            port,
            pid = started.pid,
            "[headroom] autostart: proxy already running"
        ),
        Ok(started) => tracing::info!(
            port,
            pid = started.pid,
            "[headroom] autostart: started proxy"
        ),
        Err(failure) => tracing::warn!(error = ?failure, "[headroom] autostart failed"),
    }
}

async fn stop(State(state): State<ApiState>) -> Response {
    match lifecycle::stop(&state.config.data_dir).await {
        Ok(result) => {
            let mut value = json!({"stopped": result.stopped});
            if let Some(reason) = result.reason {
                value["reason"] = json!(reason);
            }
            if let Some(pid) = result.pid {
                value["pid"] = json!(pid);
            }
            let status = if result.stopped {
                StatusCode::OK
            } else {
                StatusCode::CONFLICT
            };
            (status, Json(value)).into_response()
        }
        Err(failure) => lifecycle_error(&failure, &[]),
    }
}

#[derive(Deserialize, Default)]
struct ExtrasQuery {
    log: Option<String>,
}

#[derive(Deserialize, Default)]
struct ExtrasBody {
    #[serde(default)]
    extras: Vec<String>,
}

async fn extras(
    State(state): State<ApiState>,
    method: Method,
    Query(query): Query<ExtrasQuery>,
    body: axum::body::Bytes,
) -> Response {
    let data_dir: &Path = &state.config.data_dir;
    match method {
        Method::GET => {
            if query.log.as_deref() == Some("1") {
                return Json(json!({"log": lifecycle::install_log_tail(data_dir, 15)}))
                    .into_response();
            }
            let status = lifecycle::installed_extras(None).await;
            Json(json!({
                "available": COMPRESSION_EXTRAS,
                "installed": status.installed,
                "version": status.version,
                "extras": lifecycle::extras_json(&status),
            }))
            .into_response()
        }
        Method::POST | Method::DELETE => {
            // Next: `req.json().catch(() => ({}))`.
            let requested: ExtrasBody = serde_json::from_slice(&body).unwrap_or_default();
            let (result, bad_request): (_, &[&str]) = if method == Method::POST {
                (
                    lifecycle::install_extras(data_dir, &requested.extras).await,
                    &["NOT_INSTALLED", "NO_PYTHON"],
                )
            } else {
                (
                    lifecycle::uninstall_extras(data_dir, &requested.extras).await,
                    &["NO_PYTHON", "INVALID_EXTRAS"],
                )
            };
            match result {
                Ok(value) => Json(value).into_response(),
                Err(failure) => lifecycle_error(&failure, bad_request),
            }
        }
        _ => error(StatusCode::METHOD_NOT_ALLOWED, "method not allowed", ""),
    }
}

async fn proxy(
    State(state): State<ApiState>,
    method: Method,
    headers: HeaderMap,
    uri: Uri,
    body: axum::body::Bytes,
) -> Response {
    let base = settings(&state).url;
    let path = uri.path();
    let suffix = path
        .strip_prefix("/api/headroom/proxy")
        .or_else(|| path.strip_prefix("/headroom/proxy"))
        .unwrap_or_default()
        .trim_start_matches('/');
    forward(&CLIENT, &base, &method, &headers, suffix, uri.query(), body).await
}

/// Reverse-proxies one request to the Headroom dashboard at `base`.
pub(super) async fn forward(
    client: &reqwest::Client,
    base: &str,
    method: &Method,
    headers: &HeaderMap,
    sub: &str,
    query: Option<&str>,
    body: axum::body::Bytes,
) -> Response {
    let Ok(mut target) = reqwest::Url::parse(base) else {
        return error(StatusCode::INTERNAL_SERVER_ERROR, BAD_URL, "");
    };
    // The url crate skips extra slashes (`http:///x` -> host `x`); Go leaves the host empty.
    let empty_authority = base
        .split_once("://")
        .is_some_and(|(_, rest)| rest.starts_with(['/', '?', '#']) || rest.is_empty());
    if !matches!(target.scheme(), "http" | "https")
        || empty_authority
        || target.host_str().is_none_or(str::is_empty)
    {
        return error(StatusCode::INTERNAL_SERVER_ERROR, BAD_URL, "");
    }
    target.set_path(&format!("/{sub}"));
    target.set_query(query);
    let loopback = PROXY_LOOPBACK.contains(
        &target
            .host_str()
            .unwrap_or_default()
            .trim_matches(['[', ']'])
            .to_ascii_lowercase()
            .as_str(),
    );
    let mut request = client.request(method.clone(), target);
    for (name, value) in headers {
        if HOP.contains(&name.as_str())
            || name == "host"
            // The gateway's own credential: Headroom has no use for it.
            || name == "x-9r-cli-token"
            // Never leak viewer credentials to a non-loopback Headroom host.
            || (!loopback && (name == "cookie" || name == "authorization" || name == "x-api-key"))
        {
            continue;
        }
        request = request.header(name, value);
    }
    if *method != Method::GET && *method != Method::HEAD {
        request = request.body(body);
    }
    let upstream = match request.send().await {
        Ok(response) => response,
        Err(failure) => return error(StatusCode::BAD_GATEWAY, &failure.to_string(), ""),
    };
    let status = upstream.status();
    let upstream_headers = upstream.headers().clone();
    let rewrite = sub == "dashboard"
        && upstream_headers
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.contains("text/html"));
    let mut output = if rewrite {
        // Read at most MAX_DASHBOARD_HTML bytes, like io.LimitReader.
        let mut html = Vec::new();
        let mut stream = upstream.bytes_stream();
        while let Some(chunk) = stream.next().await {
            match chunk {
                Ok(chunk) => {
                    let room = MAX_DASHBOARD_HTML - html.len();
                    html.extend_from_slice(&chunk[..chunk.len().min(room)]);
                    if html.len() >= MAX_DASHBOARD_HTML {
                        break;
                    }
                }
                Err(failure) => {
                    return error(StatusCode::INTERNAL_SERVER_ERROR, &failure.to_string(), "");
                }
            }
        }
        Response::new(Body::from(headroom_detect::rewrite_dashboard_html(
            &String::from_utf8_lossy(&html),
        )))
    } else {
        Response::new(Body::from_stream(upstream.bytes_stream()))
    };
    *output.status_mut() = status;
    for (name, value) in &upstream_headers {
        if HOP.contains(&name.as_str()) || (rewrite && name == reqwest::header::CONTENT_LENGTH) {
            continue;
        }
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name.as_str().as_bytes()),
            HeaderValue::from_bytes(value.as_bytes()),
        ) {
            output.headers_mut().append(name, value);
        }
    }
    output
}

#[cfg(test)]
#[path = "tools_headroom_test.rs"]
mod tools_headroom_test;
