//! Go `middleware/ratelimit*_test.go`.

mod budget;
mod limits;
mod middleware;
mod queue;

use super::*;
use crate::AuthenticatedApiKey;
use axum::{
    Router,
    body::Body,
    handler::Handler,
    http::{Request, StatusCode},
    middleware::from_fn_with_state,
    response::Response,
};
use busbar_db::repo::ApiKey;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::sync::{mpsc, watch};
use tower::ServiceExt;

pub(super) const MINUTE: Duration = Duration::from_secs(60);

pub(super) fn ms(millis: u64) -> Duration {
    Duration::from_millis(millis)
}

pub(super) fn secs(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

/// An authenticated key row; `fields` are the extra columns (`rateLimitRPM`, `tokenQuota`, ...).
pub(super) fn api_key(id: &str, secret: &str, fields: Value) -> ApiKey {
    ApiKey {
        id: id.into(),
        key: secret.into(),
        name: None,
        machine_id: None,
        is_active: 1,
        created_at: String::new(),
        key_hash: None,
        lookup_hash: None,
        key_display: None,
        extra: fields.as_object().cloned().unwrap_or_default(),
    }
}

pub(super) fn state(limiter: &Arc<RateLimiter>) -> RateLimitState {
    RateLimitState {
        limiter: Arc::clone(limiter),
        defaults: None,
        usage: None,
    }
}

pub(super) fn app<H, T>(state: RateLimitState, handler: H) -> Router
where
    H: Handler<T, ()>,
    T: 'static,
{
    Router::new()
        .fallback(handler)
        .layer(from_fn_with_state(state, require_rate_limit))
}

pub(super) async fn ok() -> StatusCode {
    StatusCode::OK
}

pub(super) fn request(key: &ApiKey, body: &str) -> Request<Body> {
    let mut request = Request::post("/v1/chat/completions")
        .body(Body::from(body.to_owned()))
        .expect("request");
    request
        .extensions_mut()
        .insert(AuthenticatedApiKey(key.clone()));
    request
}

pub(super) async fn send(app: &Router, key: &ApiKey) -> Response {
    send_body(app, key, "").await
}

pub(super) async fn send_body(app: &Router, key: &ApiKey, body: &str) -> Response {
    app.clone()
        .oneshot(request(key, body))
        .await
        .expect("response")
}

pub(super) fn header<'a>(response: &'a Response, name: &str) -> &'a str {
    response
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
}

pub(super) async fn body_text(response: Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .expect("body");
    String::from_utf8_lossy(&bytes).into_owned()
}

/// A latch handlers park on until the test opens it.
#[derive(Clone)]
pub(super) struct Gate(watch::Sender<bool>);

impl Gate {
    pub(super) fn new() -> Self {
        Self(watch::channel(false).0)
    }

    pub(super) fn open(&self) {
        self.0.send_replace(true);
    }

    pub(super) async fn wait(&self) {
        let mut open = self.0.subscribe();
        let _ = open.wait_for(|open| *open).await;
    }
}

/// A handler that reports entry on `entered` and parks on `gate` before answering 200.
pub(super) fn blocking_handler(
    entered: mpsc::UnboundedSender<()>,
    gate: Gate,
) -> impl Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = StatusCode> + Send>>
+ Clone
+ Send
+ Sync
+ 'static {
    move || {
        let (entered, gate) = (entered.clone(), gate.clone());
        Box::pin(async move {
            let _ = entered.send(());
            gate.wait().await;
            StatusCode::OK
        })
    }
}

pub(super) async fn wait_for_queue_len(limiter: &RateLimiter, key: &str, want: usize) {
    let deadline = std::time::Instant::now() + secs(2);
    loop {
        let len = limiter
            .lock()
            .queues
            .get(key)
            .map_or(0, |queue| queue.waiters.len());
        if len >= want {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "queue for {key} never reached {want} waiters"
        );
        tokio::time::sleep(ms(1)).await;
    }
}

pub(super) fn bucket_tokens(limiter: &RateLimiter, key: &str) -> f64 {
    limiter
        .lock()
        .tokens
        .get(key)
        .map_or(-1.0, |bucket| bucket.tokens)
}

pub(super) fn key_name(index: usize) -> String {
    format!("key-{index}")
}

pub(super) fn json_body(model_content: &str) -> String {
    json!({"model":"gpt-4o","messages":[{"role":"user","content":model_content}]}).to_string()
}
