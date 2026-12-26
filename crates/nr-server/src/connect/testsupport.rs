//! Loopback servers for the connect tests. Everything binds 127.0.0.1, so no
//! test reaches a real host or a real credential.

use std::{
    future::Future,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use axum::{Router, body::Body, extract::Request, response::Response};

/// Serves `handler` for every path and returns the base URL (`http://127.0.0.1:port`).
pub async fn serve<F, Fut>(handler: F) -> String
where
    F: Fn(Request) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Response> + Send + 'static,
{
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let address = listener.local_addr().expect("local address");
    let app = Router::new().fallback(handler);
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{address}")
}

pub fn respond(status: u16, body: &str) -> Response {
    Response::builder()
        .status(status)
        .body(Body::from(body.to_owned()))
        .expect("response")
}

pub fn json(status: u16, body: &str) -> Response {
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .expect("response")
}

pub fn redirect(status: u16, location: &str) -> Response {
    Response::builder()
        .status(status)
        .header("location", location)
        .body(Body::empty())
        .expect("response")
}

pub const FIXTURE_PASSWORD: &str = "synthetic-dashboard-pw";
pub const FIXTURE_KEY_NAME: &str = "cli-testbox";
pub const FIXTURE_API_KEY: &str = "sk-connect-fixture-0000000000";

#[derive(Default)]
struct Counters {
    logins: AtomicUsize,
    requests: AtomicUsize,
    cookie_reads: AtomicUsize,
}

/// One fake 9router server: a dashboard login, a key list and the per-tool
/// settings reads.
pub struct ConnectFixture {
    pub url: String,
    counters: Arc<Counters>,
}

impl ConnectFixture {
    /// `no_models`: the settings routes publish no model. `require_cookie`: the
    /// settings route answers 401 the way the real dashboard does behind its auth.
    pub async fn start(no_models: bool, require_cookie: bool) -> Self {
        let counters = Arc::new(Counters::default());
        let shared = counters.clone();
        let url = serve(move |request| {
            let counters = shared.clone();
            async move { handle(&counters, no_models, require_cookie, request).await }
        })
        .await;
        Self { url, counters }
    }

    pub fn login_count(&self) -> usize {
        self.counters.logins.load(Ordering::SeqCst)
    }

    pub fn hits(&self) -> usize {
        self.counters.requests.load(Ordering::SeqCst)
    }

    /// Settings reads that carried a cookie in a run that never logged in, so no
    /// session existed to attach.
    pub fn cookies_without_session(&self) -> usize {
        if self.login_count() > 0 {
            0
        } else {
            self.counters.cookie_reads.load(Ordering::SeqCst)
        }
    }
}

async fn handle(counters: &Counters, no_models: bool, require_cookie: bool, request: Request) -> Response {
    counters.requests.fetch_add(1, Ordering::SeqCst);
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let has_cookie = request.headers().contains_key("cookie");
    match path.as_str() {
        "/api/auth/login" => {
            counters.logins.fetch_add(1, Ordering::SeqCst);
            let body = axum::body::to_bytes(request.into_body(), 1 << 16)
                .await
                .unwrap_or_default();
            if !String::from_utf8_lossy(&body).contains(FIXTURE_PASSWORD) {
                return json(401, r#"{"error":"wrong password"}"#);
            }
            Response::builder()
                .status(200)
                .header("set-cookie", "auth_token=synthetic-session; Path=/")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"success":true}"#))
                .expect("response")
        }
        "/api/keys" => match method.as_str() {
            "GET" => json(
                200,
                &format!(
                    r#"{{"keys":[{{"name":"{FIXTURE_KEY_NAME}","key":"{FIXTURE_API_KEY}","isActive":true}}]}}"#
                ),
            ),
            "POST" => json(
                201,
                &format!(r#"{{"status":"ok","id":"synthetic-id","key":"{FIXTURE_API_KEY}"}}"#),
            ),
            _ => respond(405, ""),
        },
        _ if path.starts_with("/api/cli-tools/") => {
            let id = path
                .trim_start_matches("/api/cli-tools/")
                .trim_end_matches("-settings");
            if method != "GET" {
                return respond(405, "");
            }
            if has_cookie {
                counters.cookie_reads.fetch_add(1, Ordering::SeqCst);
            }
            if no_models {
                return json(200, &format!(r#"{{"tool":"{id}"}}"#));
            }
            if require_cookie && !has_cookie {
                return json(
                    401,
                    r#"{"error":{"code":"invalid_api_key","message":"Unauthorized: dashboard session required"}}"#,
                );
            }
            json(
                200,
                &match id {
                    "claude" => r#"{"tool":"claude","currentConfig":{"tiers":{"sonnet":"cc/claude-sonnet-5-5"}}}"#.to_owned(),
                    "codex" => r#"{"tool":"codex","currentConfig":{"model":"fixture-codex-model"}}"#.to_owned(),
                    "opencode" => r#"{"tool":"opencode","currentConfig":{"model":"9router/ocg/deepseek-flash"}}"#.to_owned(),
                    other => format!(r#"{{"tool":"{other}"}}"#),
                },
            )
        }
        _ => respond(404, ""),
    }
}
