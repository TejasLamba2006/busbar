//! Shared fixtures: temp-db `ApiState`, request driver and a recording loopback upstream.

use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
};

use axum::{
    Router,
    body::{Body, Bytes},
    http::{HeaderMap, Method, Request, StatusCode, Uri},
};
use busbar_api::ApiState;
use busbar_db::{Db, repo::Repo, schema::ensure_core_schema};
use serde_json::{Value, json};
use tower::ServiceExt;

pub fn state() -> (tempfile::TempDir, ApiState) {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("media.sqlite")).unwrap();
    ensure_core_schema(&db).unwrap();
    let repo = Arc::new(Repo::new(db.clone()));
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

pub fn seed(state: &ApiState, id: &str, provider: &str, data: Value) {
    seed_with(state, id, provider, "apikey", 1, data);
}

pub fn seed_with(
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

/// `conn-1` openai connection pointing at `base_url`, the Go `seedOpenAIConn` fixture.
pub fn seed_openai(state: &ApiState, base_url: &str) {
    seed(
        state,
        "conn-1",
        "openai",
        json!({"apiKey": "sk-test", "baseUrl": base_url}),
    );
}

pub fn connection_data(state: &ApiState, id: &str) -> Value {
    let connection = state
        .repo
        .get_provider_connection_by_id(id)
        .unwrap()
        .unwrap();
    serde_json::from_str(&connection.data).unwrap()
}

pub struct Reply {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|error| panic!("not JSON ({error}): {}", self.text()))
    }
    pub fn header(&self, name: &str) -> String {
        self.headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned()
    }
}

pub async fn send_on(
    router: Router<ApiState>,
    state: &ApiState,
    method: &str,
    path: &str,
    content_type: Option<&str>,
    body: Vec<u8>,
    headers: &[(&str, &str)],
) -> Reply {
    let mut builder = Request::builder()
        .method(Method::from_bytes(method.as_bytes()).unwrap())
        .uri(path);
    if let Some(content_type) = content_type {
        builder = builder.header("content-type", content_type);
    }
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let response = router
        .with_state(state.clone())
        .oneshot(builder.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    Reply {
        status: parts.status,
        headers: parts.headers,
        body: bytes.to_vec(),
    }
}

pub async fn send(
    state: &ApiState,
    method: &str,
    path: &str,
    content_type: Option<&str>,
    body: Vec<u8>,
) -> Reply {
    send_on(
        busbar_api::media::engine_routes(),
        state,
        method,
        path,
        content_type,
        body,
        &[],
    )
    .await
}

pub async fn post_json(state: &ApiState, path: &str, body: &str) -> Reply {
    send(
        state,
        "POST",
        path,
        Some("application/json"),
        body.as_bytes().to_vec(),
    )
    .await
}

pub async fn get(state: &ApiState, path: &str) -> Reply {
    send(state, "GET", path, None, Vec::new()).await
}

/// One request an upstream received.
#[derive(Clone, Debug)]
pub struct Seen {
    pub method: String,
    pub path: String,
    pub query: String,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl Seen {
    pub fn header(&self, name: &str) -> String {
        self.headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned()
    }
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|error| panic!("upstream body not JSON ({error})"))
    }
}

pub struct Canned {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

pub fn ok_json(body: &str) -> Canned {
    reply(200, "application/json", body.as_bytes())
}

pub fn reply(status: u16, content_type: &str, body: &[u8]) -> Canned {
    Canned {
        status,
        headers: vec![("content-type".into(), content_type.into())],
        body: body.to_vec(),
    }
}

pub type Log = Arc<Mutex<Vec<Seen>>>;

/// Loopback upstream answering every request with `handler`'s canned reply and recording it.
pub async fn upstream<F>(handler: F) -> (String, Log)
where
    F: Fn(&Seen) -> Canned + Send + Sync + 'static,
{
    let log: Log = Arc::new(Mutex::new(Vec::new()));
    let seen = log.clone();
    let handler = Arc::new(handler);
    let app = Router::new().fallback(move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
        let seen = seen.clone();
        let handler = handler.clone();
        async move {
            let request = Seen {
                method: method.to_string(),
                path: uri.path().to_owned(),
                query: uri.query().unwrap_or_default().to_owned(),
                headers,
                body: body.to_vec(),
            };
            let canned = handler(&request);
            seen.lock().unwrap().push(request);
            let mut response = axum::response::Response::new(Body::from(canned.body));
            *response.status_mut() = StatusCode::from_u16(canned.status).unwrap();
            for (name, value) in canned.headers {
                response.headers_mut().append(
                    axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                    value.parse().unwrap(),
                );
            }
            response
        }
    });
    let address = serve(app).await;
    (format!("http://{address}"), log)
}

pub fn hits(log: &Log) -> usize {
    log.lock().unwrap().len()
}

pub fn last(log: &Log) -> Seen {
    log.lock().unwrap().last().cloned().expect("upstream saw no request")
}

/// Hand-built multipart body: `(name, filename, content-type, bytes)`.
pub fn multipart(parts: &[(&str, Option<&str>, Option<&str>, &[u8])]) -> (String, Vec<u8>) {
    let boundary = "ports-smediab-boundary";
    let mut body = Vec::new();
    for (name, filename, content_type, value) in parts {
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        match filename {
            Some(filename) => body.extend_from_slice(
                format!(
                    "Content-Disposition: form-data; name=\"{name}\"; filename=\"{filename}\"\r\n"
                )
                .as_bytes(),
            ),
            None => body.extend_from_slice(
                format!("Content-Disposition: form-data; name=\"{name}\"\r\n").as_bytes(),
            ),
        }
        if let Some(content_type) = content_type {
            body.extend_from_slice(format!("Content-Type: {content_type}\r\n").as_bytes());
        }
        body.extend_from_slice(b"\r\n");
        body.extend_from_slice(value);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

/// Parses a captured multipart body into `(name, bytes)` pairs.
pub fn multipart_fields(content_type: &str, body: &[u8]) -> Vec<(String, Vec<u8>)> {
    let boundary = content_type
        .split("boundary=")
        .nth(1)
        .expect("boundary")
        .trim_matches('"');
    let delimiter = format!("--{boundary}");
    let text = body;
    let mut fields = Vec::new();
    let mut rest = text;
    let find = |haystack: &[u8], needle: &[u8]| {
        haystack
            .windows(needle.len())
            .position(|window| window == needle)
    };
    while let Some(start) = find(rest, delimiter.as_bytes()) {
        rest = &rest[start + delimiter.len()..];
        if rest.starts_with(b"--") {
            break;
        }
        let rest_trim = rest.strip_prefix(b"\r\n").unwrap_or(rest);
        let Some(head_end) = find(rest_trim, b"\r\n\r\n") else {
            break;
        };
        let head = String::from_utf8_lossy(&rest_trim[..head_end]).into_owned();
        let after = &rest_trim[head_end + 4..];
        let Some(end) = find(after, delimiter.as_bytes()) else {
            break;
        };
        let value = after[..end].strip_suffix(b"\r\n").unwrap_or(&after[..end]);
        let name = head
            .split("name=\"")
            .nth(1)
            .and_then(|tail| tail.split('"').next())
            .unwrap_or_default()
            .to_owned();
        fields.push((name, value.to_vec()));
        rest = &after[end..];
    }
    fields
}

pub fn field(fields: &[(String, Vec<u8>)], name: &str) -> Option<String> {
    fields
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| String::from_utf8_lossy(value).into_owned())
}
