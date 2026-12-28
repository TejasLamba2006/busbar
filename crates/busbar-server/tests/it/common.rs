//! Port of the Go `internal/integration` harness: the real router over a private
//! on-disk SQLite database, plus in-process fake upstreams that record requests.
// Included by many test targets; each uses a different subset of the helpers.
#![allow(dead_code)]

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    body::{Body, Bytes, to_bytes},
    http::{HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode},
};
use busbar_db::{
    Db,
    repo::{CreateApiKeyParams, Repo},
};
use busbar_server::{App, AppState, Config, build_router};
use serde_json::{Map, Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

pub const TEST_API_KEY: &str = "sk-integration-test-key";

/// A fully wired gateway: production router, isolated database, one seeded client key.
pub struct Env {
    app: App,
    pub state: AppState,
    pub repo: Arc<Repo>,
    pub db: Db,
    pub api_key: String,
    pub dir: TempDir,
}

pub fn env() -> Env {
    Env::new()
}

impl Env {
    pub fn new() -> Env {
        Self::with_config(|_| {})
    }

    pub fn with_config(tune: impl FnOnce(&mut Config)) -> Env {
        let dir = tempfile::tempdir().expect("temp data dir");
        let mut config = Config {
            host: "127.0.0.1".into(),
            port: 0,
            data_dir: dir.path().to_owned(),
            jwt_secret: Some("integration-suite-jwt-secret".into()),
            rtk_enabled: false,
            caveman_enabled: false,
            ponytail_enabled: false,
            ..Config::default()
        };
        tune(&mut config);
        let state = AppState::open(config).expect("app state");
        let repo = state.repo.clone();
        let db = state.db.clone();
        // Token savers pinned off so upstream assertions compare bodies byte for byte.
        let mut off = Map::new();
        for key in [
            "rtkEnabled",
            "cavemanEnabled",
            "ponytailEnabled",
            "adhdEnabled",
            "injectionGuardEnabled",
        ] {
            off.insert(key.into(), json!(false));
        }
        busbar_db::settings::patch_settings(&db, &off).expect("pin token savers off");
        repo.create_api_key(CreateApiKeyParams {
            id: "integration-key".into(),
            key: TEST_API_KEY.into(),
            name: Some("Integration Suite".into()),
            machine_id: Some("integration-machine".into()),
            key_display: None,
            token_quota: 0,
            context_limit: 0,
        })
        .expect("seed api key");
        Env {
            app: build_router(state.clone()),
            state,
            repo,
            db,
            api_key: TEST_API_KEY.into(),
            dir,
        }
    }

    pub fn req(&self, method: Method, path: &str) -> Req<'_> {
        Req {
            env: self,
            method,
            path: path.to_owned(),
            body: None,
            content_type: None,
            headers: Vec::new(),
            key: Some(self.api_key.clone()),
            owner: true,
        }
    }

    pub async fn get(&self, path: &str) -> Res {
        self.req(Method::GET, path).send().await
    }

    pub async fn post(&self, path: &str, body: &Value) -> Res {
        self.req(Method::POST, path).json(body).send().await
    }

    pub async fn put(&self, path: &str, body: &Value) -> Res {
        self.req(Method::PUT, path).json(body).send().await
    }

    pub async fn patch(&self, path: &str, body: &Value) -> Res {
        self.req(Method::PATCH, path).json(body).send().await
    }

    pub async fn delete(&self, path: &str) -> Res {
        self.req(Method::DELETE, path).send().await
    }

    /// Rebuilds the router over the same state, as a fresh connection would see it.
    pub async fn send(&self, request: Request<Body>) -> Res {
        // Usage is written in the background; a test that reads it wants the turns it just made.
        if request.uri().path().starts_with("/api/usage/") {
            self.flush_usage().await;
        }
        let response = self
            .app
            .clone()
            .oneshot(request)
            .await
            .expect("router response");
        let (parts, body) = response.into_parts();
        let body = to_bytes(body, 64 * 1024 * 1024)
            .await
            .expect("response body");
        Res {
            status: parts.status.as_u16(),
            headers: parts.headers,
            body: body.to_vec(),
        }
    }

    /// A fake provider answering with `handler`.
    pub async fn upstream(
        &self,
        handler: impl Fn(&UpReq) -> Reply + Send + Sync + 'static,
    ) -> Upstream {
        Upstream::start(handler).await
    }

    pub async fn add_connection(
        &self,
        id: &str,
        provider: &str,
        name: &str,
        up: &Upstream,
        api_key: &str,
    ) {
        self.add_connection_priority(id, provider, name, up, api_key, 1)
            .await;
    }

    pub async fn add_connection_priority(
        &self,
        id: &str,
        provider: &str,
        name: &str,
        up: &Upstream,
        api_key: &str,
        priority: i64,
    ) {
        let mut data = Map::new();
        data.insert("apiKey".into(), json!(api_key));
        data.insert(
            "baseUrl".into(),
            json!(format!("{}/chat/completions", up.url)),
        );
        self.repo
            .create_provider_connection(id, provider, "apikey", name, Some(priority), &data)
            .expect("create connection");
        let stored = self
            .repo
            .get_provider_connection_by_id(id)
            .expect("read back connection")
            .expect("connection stored");
        assert!(
            stored.data.contains(&up.url),
            "connection {id} stored data {:?} lacks the fake upstream URL",
            stored.data
        );
    }

    pub fn add_combo(&self, id: &str, name: &str, models: &[&str]) {
        let encoded = serde_json::to_string(models).expect("combo models");
        self.repo
            .create_combo(id, name, Some("llm"), &encoded, "", "fallback")
            .expect("create combo");
    }

    /// The common fixture: one DeepSeek connection answering a canned completion.
    pub async fn provider() -> (Env, Upstream) {
        let env = Env::new();
        let up = env.upstream(|_| chat_completion()).await;
        env.add_connection(
            "conn-deepseek",
            "deepseek",
            "DeepSeek Integration",
            &up,
            "sk-upstream",
        )
        .await;
        (env, up)
    }

    pub fn add_node(&self, id: &str, node_type: &str, name: &str, data: Value) {
        let data = data.as_object().expect("node data object").clone();
        self.repo
            .create_provider_node(id, Some(node_type), Some(name), &data)
            .expect("create provider node");
    }

    /// Waits for queued usage writes to land.
    pub async fn flush_usage(&self) {
        let writer = self.state.chat.usage_writer.clone();
        let drained = tokio::task::spawn_blocking(move || writer.flush(Duration::from_secs(10)))
            .await
            .expect("flush task");
        assert!(drained, "usage writer did not drain");
    }

    pub async fn usage_rows(&self) -> Vec<busbar_db::usage::UsageHistoryRow> {
        self.flush_usage().await;
        self.repo
            .get_recent_usage_history(100)
            .expect("usage history")
    }

    pub async fn request_details(&self) -> Vec<busbar_db::usage::RequestDetailListRow> {
        self.flush_usage().await;
        self.repo
            .get_request_details_paged(100, 0, None)
            .expect("request details")
            .0
    }

    /// Mints a client key through the dashboard route; returns `(id, plaintext)`.
    pub async fn create_key(&self, name: &str) -> (String, String) {
        let res = self.post("/api/keys", &json!({"name": name})).await;
        assert_eq!(res.status, 200, "create key: {}", res.trunc());
        let out = res.json();
        let key = out["key"].as_str().unwrap_or_default().to_owned();
        assert!(!key.is_empty(), "create returned no plaintext key");
        (out["id"].as_str().unwrap_or_default().to_owned(), key)
    }

    /// Mints a client key with a fixed secret `sk-<name>`; returns `(id, plaintext)`.
    pub async fn limit_key(&self, name: &str) -> (String, String) {
        let res = self
            .post(
                "/api/keys",
                &json!({"key": format!("sk-{name}"), "name": name}),
            )
            .await;
        assert_eq!(res.status, 200, "create key: {}", res.trunc());
        let out = res.json();
        (
            out["id"].as_str().unwrap_or_default().to_owned(),
            out["key"].as_str().unwrap_or_default().to_owned(),
        )
    }

    /// `usedTokens` of one key in `GET /api/keys`.
    pub async fn key_usage_from_list(&self, id: &str) -> i64 {
        let res = self.get("/api/keys").await;
        res.assert_status(200);
        res.json()
            .as_array()
            .and_then(|rows| rows.iter().find(|row| row["id"] == id))
            .unwrap_or_else(|| panic!("key {id} is missing from GET /api/keys"))["usedTokens"]
            .as_i64()
            .unwrap_or(0)
    }

    /// Polls until the key shows recorded spend (usage writes are asynchronous).
    pub async fn wait_for_key_usage(&self, id: &str) -> i64 {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut last = 0;
        while std::time::Instant::now() < deadline {
            last = self.key_usage_from_list(id).await;
            if last > 0 {
                return last;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        last
    }

    /// A connection with raw JSON `data`, as the Go tests seed them.
    pub fn add_connection_data(&self, id: &str, provider: &str, name: &str, data: Value) {
        let data = data.as_object().expect("connection data object").clone();
        self.repo
            .create_provider_connection(id, provider, "apikey", name, Some(1), &data)
            .expect("create connection");
    }

    /// The OpenCode Zen connection every zen/model-test case seeds.
    pub fn add_zen_connection_at(&self, base_url: &str) {
        self.add_connection_data(
            "conn-ocz",
            "opencode-zen",
            "OpenCode Zen",
            json!({"apiKey": "sk-zen", "baseUrl": base_url}),
        );
        let stored = self
            .repo
            .get_provider_connection_by_id("conn-ocz")
            .expect("read back")
            .expect("stored");
        assert!(
            stored.data.contains(base_url),
            "connection did not persist the fake upstream URL"
        );
    }

    pub fn add_zen_connection(&self, up: &Upstream) {
        self.add_zen_connection_at(&format!("{}/zen/v1/chat/completions", up.url));
    }

    pub fn connection_data(&self, id: &str) -> Value {
        let conn = self
            .repo
            .get_provider_connection_by_id(id)
            .expect("get connection")
            .expect("connection");
        serde_json::from_str(&conn.data).expect("connection data")
    }

    pub fn backoff_level(&self, id: &str) -> i64 {
        self.connection_data(id)["backoffLevel"]
            .as_i64()
            .unwrap_or(0)
    }

    pub fn park_until(&self, id: &str, minutes: i64, backoff: i64, message: &str) {
        let until = (chrono::Utc::now() + chrono::Duration::minutes(minutes))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        self.repo
            .lock_connection_rate_limit(id, &until, 429, message, backoff)
            .expect("park account");
    }

    /// Replaces router after enabling safe cleanup, without swapping database handles.
    pub fn enable_safe_cleanup(&mut self) {
        self.patch_settings(json!({"safeCleanupEnabled": true}));
        self.app = build_router(self.state.clone());
    }

    /// Merges top-level settings.
    /// Request diagnostics are off on a new installation.
    pub fn keep_request_details(&self) {
        self.patch_settings(serde_json::json!({"enableObservability": true}));
    }

    pub fn patch_settings(&self, updates: Value) {
        let map = updates.as_object().expect("settings object").clone();
        busbar_db::settings::patch_settings(&self.db, &map).expect("patch settings");
    }
}

impl Default for Env {
    fn default() -> Self {
        Self::new()
    }
}

/// A request under construction.
pub struct Req<'a> {
    env: &'a Env,
    method: Method,
    path: String,
    body: Option<Vec<u8>>,
    content_type: Option<&'static str>,
    headers: Vec<(String, String)>,
    key: Option<String>,
    /// A dashboard request that names no credential of its own is the operator's: it carries the
    /// CLI token, because an API key never acts as the owner.
    owner: bool,
}

impl Req<'_> {
    pub fn json(mut self, body: &Value) -> Self {
        self.body = Some(serde_json::to_vec(body).expect("encode body"));
        self.content_type = Some("application/json");
        self
    }

    pub fn raw(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = Some(body.into());
        self.content_type = Some("application/json");
        self
    }

    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }

    pub fn api_key(mut self, key: &str) -> Self {
        self.owner = false;
        self.key = if key.is_empty() {
            None
        } else {
            Some(key.to_owned())
        };
        self
    }

    pub fn no_auth(mut self) -> Self {
        self.owner = false;
        self.key = None;
        self
    }

    pub async fn send(self) -> Res {
        let mut builder = Request::builder().method(self.method).uri(&self.path);
        if let Some(content_type) = self.content_type {
            builder = builder.header("content-type", content_type);
        }
        if let Some(key) = &self.key {
            builder = builder.header("authorization", format!("Bearer {key}"));
        }
        let named = self.headers.iter().any(|(name, _)| {
            name.eq_ignore_ascii_case("cookie") || name.eq_ignore_ascii_case("authorization")
        });
        if self.owner && !named && self.path.starts_with("/api/") {
            builder = builder.header(busbar_auth::CLI_TOKEN_HEADER, self.env.state.auth.cli_token.as_ref());
        }
        for (name, value) in &self.headers {
            builder = builder.header(
                HeaderName::from_bytes(name.as_bytes()).expect("header name"),
                HeaderValue::from_str(value).expect("header value"),
            );
        }
        let request = builder
            .body(self.body.map_or_else(Body::empty, Body::from))
            .expect("request");
        self.env.send(request).await
    }
}

/// A completed HTTP exchange with the body drained.
pub struct Res {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl Res {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|error| panic!("decode response body {:?}: {error}", self.trunc()))
    }

    pub fn header(&self, name: &str) -> String {
        self.headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned()
    }

    /// `error.message` of the OpenAI-style error envelope.
    pub fn error_message(&self) -> String {
        let value = self.json();
        let message = value["error"]["message"].as_str().unwrap_or_default();
        assert!(
            !message.is_empty(),
            "expected an error envelope with a message, got {:?}",
            self.trunc()
        );
        message.to_owned()
    }

    pub fn trunc(&self) -> String {
        let text = self.text();
        if text.len() <= 512 {
            return text;
        }
        let mut end = 512;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}…(truncated)", &text[..end])
    }

    pub fn assert_status(&self, want: u16) {
        assert_eq!(self.status, want, "body: {}", self.trunc());
    }
}

/// `error.type` of the gateway's OpenAI-style envelope.
pub fn refusal_type(res: &Res) -> String {
    res.json()["error"]["type"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

/// `data:` payloads of an SSE body, in order.
pub fn sse_data_lines(body: &str) -> Vec<String> {
    body.lines()
        .filter_map(|line| line.trim().strip_prefix("data:"))
        .map(|payload| payload.trim().to_owned())
        .filter(|payload| !payload.is_empty())
        .collect()
}

/// The fixed prompt every chat request carries; unremarkable so no bypass path fires.
pub fn chat_body(model: &str, stream: bool) -> Value {
    json!({
        "model": model,
        "stream": stream,
        "messages": [{"role": "user", "content": "Summarize the Go memory model."}],
    })
}

pub fn claude_messages_body(model: &str, stream: bool) -> Value {
    json!({
        "model": model,
        "max_tokens": 512,
        "stream": stream,
        "system": "be terse",
        "messages": [{"role": "user", "content": "Summarize the Go memory model."}],
    })
}

/// One request a fake upstream observed.
#[derive(Clone, Debug)]
pub struct UpReq {
    pub n: usize,
    pub method: String,
    pub path: String,
    pub query: String,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl UpReq {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    pub fn model(&self) -> String {
        self.json()["model"].as_str().unwrap_or_default().to_owned()
    }

    pub fn header(&self, name: &str) -> String {
        self.headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned()
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// A scripted upstream answer: status, headers and body chunks with optional pauses.
#[derive(Clone, Default)]
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub chunks: Vec<(Duration, Vec<u8>)>,
}

impl Reply {
    pub fn new(status: u16, content_type: &str, body: impl Into<Vec<u8>>) -> Reply {
        Reply {
            status,
            headers: vec![("content-type".into(), content_type.into())],
            chunks: vec![(Duration::ZERO, body.into())],
        }
    }

    pub fn json(status: u16, body: &str) -> Reply {
        Reply::new(status, "application/json", body)
    }

    pub fn sse(body: &str) -> Reply {
        let mut reply = Reply::new(200, "text/event-stream", body);
        reply
            .headers
            .push(("cache-control".into(), "no-cache".into()));
        reply
    }

    pub fn header(mut self, name: &str, value: &str) -> Reply {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// Streams `chunks`, pausing before each.
    pub fn paced(mut self, chunks: Vec<(Duration, Vec<u8>)>) -> Reply {
        self.chunks = chunks;
        self
    }
}

pub const CHAT_COMPLETION_JSON: &str = r#"{
  "id": "chatcmpl-integration",
  "object": "chat.completion",
  "created": 1700000000,
  "model": "upstream-model",
  "choices": [
    {"index": 0, "message": {"role": "assistant", "content": "upstream reply"}, "finish_reason": "stop"}
  ],
  "usage": {"prompt_tokens": 11, "completion_tokens": 7, "total_tokens": 18}
}"#;

pub fn chat_completion() -> Reply {
    Reply::json(200, CHAT_COMPLETION_JSON)
}

pub const SSE_STREAM_BODY: &str = concat!(
    "data: {\"id\":\"chatcmpl-stream\",\"object\":\"chat.completion.chunk\",\"model\":\"upstream-model\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\"},\"finish_reason\":null}]}\n\n",
    "data: {\"id\":\"chatcmpl-stream\",\"object\":\"chat.completion.chunk\",\"model\":\"upstream-model\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"streamed \"},\"finish_reason\":null}]}\n\n",
    "data: {\"id\":\"chatcmpl-stream\",\"object\":\"chat.completion.chunk\",\"model\":\"upstream-model\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"reply\"},\"finish_reason\":null}]}\n\n",
    "data: {\"id\":\"chatcmpl-stream\",\"object\":\"chat.completion.chunk\",\"model\":\"upstream-model\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":13,\"completion_tokens\":5,\"total_tokens\":18}}\n\n",
    "data: [DONE]\n\n",
);

pub fn stream_reply() -> Reply {
    Reply::sse(SSE_STREAM_BODY)
}

type Handler = Arc<dyn Fn(&UpReq) -> Reply + Send + Sync>;

/// A fake LLM provider on a loopback port that records every request it serves.
pub struct Upstream {
    pub url: String,
    requests: Arc<Mutex<Vec<UpReq>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Upstream {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Upstream {
    pub async fn start(handler: impl Fn(&UpReq) -> Reply + Send + Sync + 'static) -> Upstream {
        let handler: Handler = Arc::new(handler);
        let requests: Arc<Mutex<Vec<UpReq>>> = Arc::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind upstream");
        let url = format!("http://{}", listener.local_addr().expect("upstream addr"));
        let recorded = requests.clone();
        let app = axum::Router::new().fallback(move |request: Request<Body>| {
            let handler = handler.clone();
            let recorded = recorded.clone();
            async move {
                let (parts, body) = request.into_parts();
                let body = to_bytes(body, 64 * 1024 * 1024).await.unwrap_or_default();
                let recorded_request = {
                    let mut guard = recorded.lock().expect("upstream log");
                    let recorded_request = UpReq {
                        n: guard.len() + 1,
                        method: parts.method.to_string(),
                        path: parts.uri.path().to_owned(),
                        query: parts.uri.query().unwrap_or_default().to_owned(),
                        headers: parts.headers,
                        body: body.to_vec(),
                    };
                    guard.push(recorded_request.clone());
                    recorded_request
                };
                reply_response(handler(&recorded_request))
            }
        });
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Upstream {
            url,
            requests,
            task,
        }
    }

    pub fn count(&self) -> usize {
        self.requests.lock().expect("upstream log").len()
    }

    pub fn requests(&self) -> Vec<UpReq> {
        self.requests.lock().expect("upstream log").clone()
    }

    pub fn last(&self) -> UpReq {
        self.requests
            .lock()
            .expect("upstream log")
            .last()
            .cloned()
            .expect("upstream received no requests")
    }

    /// `base_url` a connection should carry to chat through this upstream.
    pub fn chat_url(&self) -> String {
        format!("{}/chat/completions", self.url)
    }
}

fn reply_response(reply: Reply) -> axum::response::Response {
    let status = StatusCode::from_u16(if reply.status == 0 { 200 } else { reply.status })
        .unwrap_or(StatusCode::OK);
    let mut builder = axum::response::Response::builder().status(status);
    for (name, value) in &reply.headers {
        builder = builder.header(name, value);
    }
    let chunks = reply.chunks;
    let stream = async_stream::stream! {
        for (pause, chunk) in chunks {
            if !pause.is_zero() {
                tokio::time::sleep(pause).await;
            }
            yield Ok::<Bytes, std::io::Error>(Bytes::from(chunk));
        }
    };
    builder
        .body(Body::from_stream(stream))
        .expect("upstream response")
}
