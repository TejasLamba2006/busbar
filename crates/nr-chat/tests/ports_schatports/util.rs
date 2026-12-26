//! Request helpers shared by the ports in this target.
#![allow(dead_code)]

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::common::{Fixture, Reply};

/// Posts JSON with extra request headers and returns status, headers and body text.
pub async fn post_h(
    app: &Router,
    path: &str,
    headers: &[(&str, &str)],
    body: &Value,
) -> (StatusCode, HeaderMap, String) {
    let mut builder = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json");
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let response = app
        .clone()
        .oneshot(builder.body(Body::from(body.to_string())).expect("request"))
        .await
        .expect("route");
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, 1 << 24).await.unwrap_or_default();
    (
        parts.status,
        parts.headers,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

/// An SSE answer carrying `frames` verbatim.
pub fn sse(frames: &str) -> Reply {
    Reply {
        status: 200,
        headers: vec![("content-type".into(), "text/event-stream".into())],
        body: frames.into(),
        ..Reply::default()
    }
}

/// A user turn on `model`.
pub fn user_turn(model: &str, text: &str) -> Value {
    json!({"model": model, "messages": [{"role": "user", "content": text}]})
}

impl Fixture {
    /// A provider node whose prefix routes to `base_url`.
    pub fn node(&self, id: &str, prefix: &str, api_type: &str, base_url: &str) {
        let data = json!({"prefix": prefix, "apiType": api_type, "baseUrl": base_url});
        let nr_db_obj = data.as_object().cloned().expect("object");
        self.repo
            .create_provider_node(id, Some(api_type), Some("Node"), &nr_db_obj)
            .expect("provider node");
    }

    /// An apikey connection for a node or provider that takes its endpoint from elsewhere.
    pub fn keyed_conn(&self, provider: &str, id: &str, priority: i64, key: &str) {
        let data = json!({"apiKey": key, "allowPrivateNetworking": true});
        self.insert_conn(provider, id, priority, &data.to_string());
    }

    pub fn model_locked(&self, id: &str, model: &str) -> bool {
        self.repo
            .is_connection_model_locked(id, model)
            .expect("lock lookup")
    }
}

/// A loopback upstream whose answer depends on the request path and headers.
pub struct PathMock {
    pub url: String,
    pub hits: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    pub seen: std::sync::Arc<parking_lot::Mutex<Vec<(String, std::collections::HashMap<String, String>)>>>,
}

impl PathMock {
    pub fn hits(&self) -> usize {
        self.hits.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn hits_on(&self, path: &str) -> usize {
        self.seen.lock().iter().filter(|(p, _)| p == path).count()
    }
}

pub async fn spawn_by_path(
    script: impl Fn(&str, &std::collections::HashMap<String, String>) -> Reply + Send + Sync + 'static,
) -> PathMock {
    let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
    let (h, s, script) = (hits.clone(), seen.clone(), std::sync::Arc::new(script));
    let app = Router::new().fallback(move |request: Request<Body>| {
        let (h, s, script) = (h.clone(), s.clone(), script.clone());
        async move {
            let path = request.uri().path().to_owned();
            let headers: std::collections::HashMap<String, String> = request
                .headers()
                .iter()
                .filter_map(|(k, v)| Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned())))
                .collect();
            h.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            s.lock().push((path.clone(), headers.clone()));
            let reply = script(&path, &headers);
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
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("mock bind");
    let address = listener.local_addr().expect("mock address");
    tokio::spawn(async move { axum::serve(listener, app).await.expect("mock server") });
    PathMock { url: format!("http://{address}"), hits, seen }
}

/// GET `uri` and return status and body text.
pub async fn get(app: &Router, uri: &str) -> (StatusCode, String) {
    let response = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).expect("request"))
        .await
        .expect("route");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 32 << 20)
        .await
        .unwrap_or_default();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}
