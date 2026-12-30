//! Shared fixtures: a temp-db `ApiState`, a recording loopback upstream, and
//! request helpers that drive the public media routers.

#![allow(dead_code)] // included by several test targets; each target uses a different subset of the helpers

use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, Mutex},
};

use axum::{
    Router,
    body::Body,
    http::{HeaderMap, Request, StatusCode},
};
use busbar_api::ApiState;
use serde_json::Value;
use tower::ServiceExt;

pub fn state() -> (tempfile::TempDir, ApiState) {
    let dir = tempfile::tempdir().unwrap();
    let db = busbar_db::Db::open(dir.path().join("media.sqlite")).unwrap();
    busbar_db::schema::ensure_core_schema(&db).unwrap();
    let repo = Arc::new(busbar_db::repo::Repo::new(db.clone()));
    let state = ApiState::from(busbar_api::ApiParts {
        config: Arc::new(busbar_core::config::Config::isolated()),
        db: db.clone(),
        repo: repo.clone(),
        auth: busbar_auth::AuthState {
            repo: repo.clone(),
            jwt_secret: Arc::from("test"),
            cli_token: Arc::from("test"),
            initial_password: None,
        },
        http: reqwest::Client::new(),
        token_refresher: Arc::new(busbar_auth::token_refresh::NoRefresher),
        process_runner: busbar_api::system::process::default_runner(),
        chat: busbar_chat::ChatState::new(db, repo),
        console_log: busbar_api::system::install_console_log(),
        shutdown: tokio::sync::broadcast::channel(1).0,
        draining: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    });
    (dir, state)
}

pub async fn serve(app: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    address
}

pub fn seed_connection(
    state: &ApiState,
    id: &str,
    provider: &str,
    auth_type: &str,
    priority: i64,
    data: Value,
) {
    let data = data.as_object().cloned().unwrap_or_default();
    state
        .repo
        .create_provider_connection(id, provider, auth_type, id, Some(priority), &data)
        .unwrap();
}

/// API-key connection with `baseUrl` pointing at `base`.
pub fn seed_key(state: &ApiState, id: &str, provider: &str, priority: i64, base: &str) {
    seed_connection(
        state,
        id,
        provider,
        "apikey",
        priority,
        serde_json::json!({"apiKey": format!("key-{id}"), "baseUrl": base}),
    );
}


/// Everything a mock upstream saw for one request.
#[derive(Clone, Debug)]
pub struct Seen {
    pub method: String,
    pub path: String,
    pub query: String,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

impl Seen {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
    pub fn header(&self, name: &str) -> &str {
        self.headers.get(name).map_or("", String::as_str)
    }
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

#[derive(Clone, Default)]
pub struct Log(pub Arc<Mutex<Vec<Seen>>>);

impl Log {
    pub fn len(&self) -> usize {
        self.0.lock().unwrap().len()
    }
    pub fn first(&self) -> Seen {
        self.0.lock().unwrap().first().cloned().expect("no upstream request seen")
    }
}

pub struct Reply {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

pub fn json_reply(status: u16, body: &str) -> Reply {
    Reply {
        status,
        headers: vec![("content-type", "application/json".into())],
        body: body.as_bytes().to_vec(),
    }
}

pub fn bytes_reply(status: u16, content_type: &str, body: &[u8]) -> Reply {
    Reply {
        status,
        headers: vec![("content-type", content_type.into())],
        body: body.to_vec(),
    }
}

/// Loopback upstream answering every path with `respond(&Seen)`; returns its
/// base URL (`http://127.0.0.1:port`, no trailing slash) and the request log.
pub async fn mock<F>(respond: F) -> (String, Log)
where
    F: Fn(&Seen) -> Reply + Send + Sync + 'static,
{
    let log = Log::default();
    let respond = Arc::new(respond);
    let app = Router::new().fallback({
        let log = log.clone();
        move |request: Request<Body>| {
            let log = log.clone();
            let respond = respond.clone();
            async move {
                let (parts, body) = request.into_parts();
                let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
                let seen = Seen {
                    method: parts.method.to_string(),
                    path: parts.uri.path().to_owned(),
                    query: parts.uri.query().unwrap_or_default().to_owned(),
                    headers: parts
                        .headers
                        .iter()
                        .map(|(name, value)| {
                            (
                                name.as_str().to_owned(),
                                value.to_str().unwrap_or_default().to_owned(),
                            )
                        })
                        .collect(),
                    body: body.to_vec(),
                };
                log.0.lock().unwrap().push(seen.clone());
                let reply = respond(&seen);
                let mut response = axum::http::Response::builder()
                    .status(StatusCode::from_u16(reply.status).unwrap());
                for (name, value) in reply.headers {
                    response = response.header(name, value);
                }
                response.body(Body::from(reply.body)).unwrap()
            }
        }
    });
    let address = serve(app).await;
    (format!("http://{address}"), log)
}

/// Mock answering `body` as JSON 200 on every request.
pub async fn mock_json(body: &'static str) -> (String, Log) {
    mock(move |_| json_reply(200, body)).await
}


pub type Out = (StatusCode, HeaderMap, Vec<u8>);

pub fn text(out: &Out) -> String {
    String::from_utf8_lossy(&out.2).into_owned()
}

pub fn json(out: &Out) -> Value {
    serde_json::from_slice(&out.2).unwrap_or(Value::Null)
}

pub async fn call(router: Router<ApiState>, state: &ApiState, request: Request<Body>) -> Out {
    let response = router
        .with_state(state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    (parts.status, parts.headers, bytes.to_vec())
}

pub fn engine() -> Router<ApiState> {
    busbar_api::media::engine_routes()
}


pub async fn post(
    router: Router<ApiState>,
    state: &ApiState,
    path: &str,
    content_type: &str,
    body: Vec<u8>,
    headers: &[(&str, &str)],
) -> Out {
    let mut builder = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", content_type);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    call(router, state, builder.body(Body::from(body)).unwrap()).await
}

/// POST JSON text to the engine router.
pub async fn post_json(state: &ApiState, path: &str, body: &str) -> Out {
    post(
        engine(),
        state,
        path,
        "application/json",
        body.as_bytes().to_vec(),
        &[],
    )
    .await
}




/// One multipart part: text field, or a file with a given content type.
pub enum Part<'a> {
    Field(&'a str, &'a str),
    File(&'a str, &'a str, Option<&'a str>, &'a [u8]),
}

/// Hand-built multipart body; returns `(content_type, body)`.
pub fn multipart(parts: &[Part]) -> (String, Vec<u8>) {
    let boundary = "ports-smediaa-boundary";
    let mut body = Vec::new();
    for part in parts {
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        match part {
            Part::Field(name, value) => {
                body.extend_from_slice(
                    format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(),
                );
                body.extend_from_slice(value.as_bytes());
            }
            Part::File(name, filename, content_type, data) => {
                body.extend_from_slice(
                    format!(
                        "Content-Disposition: form-data; name=\"{name}\"; filename=\"{filename}\"\r\n"
                    )
                    .as_bytes(),
                );
                if let Some(content_type) = content_type {
                    body.extend_from_slice(format!("Content-Type: {content_type}\r\n").as_bytes());
                }
                body.extend_from_slice(b"\r\n");
                body.extend_from_slice(data);
            }
        }
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

pub const PNG_1X1: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
