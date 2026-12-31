// Shared by several test targets; each target uses a different subset of these helpers.
#![allow(dead_code)]

use busbar_db::repo::ProviderConnection;
use serde_json::json;

/// A bare connection row (`id`, active) for pure ordering tests.
pub fn conn(id: &str) -> ProviderConnection {
    serde_json::from_value(json!({
        "id": id, "provider": "deepseek", "authType": "apikey", "isActive": 1,
        "createdAt": "2026-07-18T00:00:00Z", "updatedAt": "2026-07-18T00:00:00Z"
    }))
    .expect("connection row")
}

pub fn conn_used(id: &str, last_used_at: &str) -> ProviderConnection {
    let mut conn = conn(id);
    conn.last_used_at = Some(last_used_at.into());
    conn
}

pub fn ids(conns: &[ProviderConnection]) -> Vec<String> {
    conns.iter().map(|conn| conn.id.clone()).collect()
}

use std::sync::Arc;

use busbar_chat::ChatState;
use busbar_db::repo::Repo;
use busbar_db::{Db, SqlExt, schema::ensure_core_schema};
use tempfile::NamedTempFile;

/// Sends this thread's log lines to `subscriber` until the guard goes.
///
/// While `tracing` knows a single subscriber it asks only the thread that reaches a log line first
/// and keeps that answer for every thread, so a parallel test could switch a captured line off. The
/// second subscriber, which takes nothing, makes it ask all of them.
pub fn capture_logs(subscriber: impl tracing::Subscriber + Send + Sync) -> tracing::subscriber::DefaultGuard {
    static SECOND: std::sync::OnceLock<tracing::Dispatch> = std::sync::OnceLock::new();
    SECOND.get_or_init(|| tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default()));
    tracing::subscriber::set_default(subscriber)
}

/// A fresh database with the core schema and a chat state over it.
pub struct Fixture {
    pub _file: NamedTempFile,
    pub db: Db,
    pub repo: Arc<Repo>,
    pub state: ChatState,
}

pub fn fixture() -> Fixture {
    // Listings must not depend on the public internet: a feed is only read from a mocked baseUrl.
    static OFFLINE: std::sync::Once = std::sync::Once::new();
    // Request details are off until an operator enables them; most route tests read them.
    OFFLINE.call_once(|| unsafe {
        std::env::set_var("NINEROUTER_NO_PUBLIC_MODEL_FEEDS", "1");
        std::env::set_var("ENABLE_REQUEST_LOGS", "true");
    });
    let file = NamedTempFile::new().expect("temp db");
    let db = Db::open(file.path()).expect("open db");
    ensure_core_schema(&db).expect("schema");
    let repo = Arc::new(Repo::new(db.clone()));
    let state = ChatState::new(db.clone(), repo.clone());
    Fixture {
        _file: file,
        db,
        repo,
        state,
    }
}

impl Fixture {
    /// Inserts an active apikey connection row with a raw data blob.
    pub fn insert_conn(&self, provider: &str, id: &str, priority: i64, data: &str) {
        let (provider, id, data) = (provider.to_owned(), id.to_owned(), data.to_owned());
        self.db
            .with(move |c| {
                c.execute(
                    "INSERT INTO providerConnections (id, provider, authType, name, priority, isActive, data, createdAt, updatedAt) VALUES (?, ?, 'apikey', ?, ?, 1, ?, '2026-07-18T00:00:00Z', '2026-07-18T00:00:00Z')",
                    rusqlite::params![id, provider, id, priority, data],
                )
                .db()
            })
            .expect("insert connection");
    }

    pub fn deepseek(&self, id: &str, priority: i64, data: &str) {
        self.insert_conn("deepseek", id, priority, data);
    }

    pub fn raw_settings(&self, json: &str) {
        let json = json.to_owned();
        self.db
            .with(move |c| {
                c.execute(
                    "INSERT INTO settings (id, data) VALUES (1, ?) ON CONFLICT(id) DO UPDATE SET data = excluded.data",
                    [json],
                )
                .db()
            })
            .expect("write settings");
    }

    pub fn exec(&self, sql: &str, params: Vec<String>) {
        let sql = sql.to_owned();
        self.db
            .with(move |c| {
                c.execute(&sql, rusqlite::params_from_iter(params.iter()))
                    .db()
            })
            .expect("exec");
    }
}

pub fn iso_in(delta: chrono::Duration) -> String {
    (chrono::Utc::now() + delta).to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

pub fn cooldown_data(until: Option<&str>) -> String {
    match until {
        Some(until) => {
            json!({"apiKey": "sk-test-deepseek-key", "rateLimitedUntil": until}).to_string()
        }
        None => json!({"apiKey": "sk-test-deepseek-key"}).to_string(),
    }
}

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use tower::ServiceExt;

/// One scripted upstream answer.
#[derive(Clone, Default)]
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
    pub delay: Duration,
}

impl Reply {
    pub fn json(status: u16, body: &str) -> Self {
        Self {
            status,
            headers: vec![("content-type".into(), "application/json".into())],
            body: body.into(),
            delay: Duration::ZERO,
        }
    }
    pub fn ok(content: &str) -> Self {
        Self::json(200, &json!({"id":"chatcmpl-1","object":"chat.completion","model":"m","choices":[{"index":0,"message":{"role":"assistant","content":content},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1}}).to_string())
    }
    pub fn header(mut self, name: &str, value: &str) -> Self {
        // A second content type would never win: the client reads the first one.
        if name.eq_ignore_ascii_case("content-type") {
            self.headers.retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
        }
        self.headers.push((name.into(), value.into()));
        self
    }
    pub fn after(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }
}

/// A running scripted upstream: counts requests and records their bodies.
pub struct Mock {
    pub url: String,
    pub hits: Arc<AtomicUsize>,
    pub bodies: Arc<parking_lot::Mutex<Vec<Value>>>,
    /// Request path, one per request.
    pub paths: Arc<parking_lot::Mutex<Vec<String>>>,
    /// Lowercased request headers, one map per request.
    pub headers: Arc<parking_lot::Mutex<Vec<std::collections::HashMap<String, String>>>>,
}

impl Mock {
    pub fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

use serde_json::Value;

/// Starts an upstream answering every path with `script(hit_number, request_body)`.
pub async fn spawn_mock(script: impl Fn(usize, &Value) -> Reply + Send + Sync + 'static) -> Mock {
    let hits = Arc::new(AtomicUsize::new(0));
    let bodies = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let headers = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let paths = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let (h, b, hd, pa, script) = (
        hits.clone(),
        bodies.clone(),
        headers.clone(),
        paths.clone(),
        Arc::new(script),
    );
    let app = Router::new().fallback(move |request: Request<Body>| {
        let (h, b, hd, pa, script) = (h.clone(), b.clone(), hd.clone(), pa.clone(), script.clone());
        async move {
            pa.lock().push(request.uri().path().to_owned());
            hd.lock().push(
                request
                    .headers()
                    .iter()
                    .filter_map(|(name, value)| {
                        Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned()))
                    })
                    .collect(),
            );
            let bytes = axum::body::to_bytes(request.into_body(), 1 << 24)
                .await
                .unwrap_or_default();
            let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            let n = h.fetch_add(1, Ordering::SeqCst) + 1;
            b.lock().push(body.clone());
            let reply = script(n, &body);
            if !reply.delay.is_zero() {
                tokio::time::sleep(reply.delay).await;
            }
            let mut response = axum::response::Response::new(Body::from(reply.body));
            *response.status_mut() = StatusCode::from_u16(reply.status).unwrap_or(StatusCode::OK);
            for (name, value) in reply.headers {
                if let (Ok(name), Ok(value)) = (
                    axum::http::HeaderName::from_bytes(name.as_bytes()),
                    axum::http::HeaderValue::from_str(&value),
                ) {
                    response.headers_mut().append(name, value);
                }
            }
            response
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("mock bind");
    let address = listener.local_addr().expect("mock address");
    tokio::spawn(async move { axum::serve(listener, app).await.expect("mock server") });
    Mock {
        url: format!("http://{address}"),
        hits,
        bodies,
        paths,
        headers,
    }
}

impl Fixture {
    /// An apikey connection pointed at a mock upstream.
    pub fn upstream_conn(&self, provider: &str, id: &str, priority: i64, url: &str) {
        let data =
            json!({"apiKey": format!("sk-{id}"), "baseUrl": url, "allowPrivateNetworking": true});
        self.insert_conn(provider, id, priority, &data.to_string());
    }

    pub fn app(&self) -> Router {
        busbar_chat::routes().with_state(self.state.clone())
    }

    pub fn combo(&self, name: &str, models: &[&str], strategy: &str) {
        self.repo
            .create_combo(
                &format!("combo-{name}"),
                name,
                Some("llm"),
                &json!(models).to_string(),
                "",
                strategy,
            )
            .expect("combo");
    }

    pub fn connection_data(&self, id: &str) -> String {
        self.repo
            .get_provider_connection_by_id(id)
            .expect("read")
            .expect("row")
            .data
    }
}

/// Posts JSON to a route and returns status, headers and body text.
pub async fn call(app: &Router, path: &str, body: &Value) -> (StatusCode, HeaderMap, String) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(path)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .expect("request"),
        )
        .await
        .expect("route");
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, 1 << 24)
        .await
        .unwrap_or_default();
    (
        parts.status,
        parts.headers,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

pub fn chat(model: &str) -> Value {
    json!({"model": model, "messages": [{"role": "user", "content": "hello"}]})
}
