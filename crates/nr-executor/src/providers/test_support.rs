//! Shared mock-upstream harness for the Go-port provider tests.

use std::sync::Arc;

use axum::{Router, http::Uri};
use bytes::Bytes;
use http::HeaderMap;

pub(crate) struct MockReq {
    pub method: String,
    pub path: String,
    #[expect(dead_code, reason = "mock request preserves query for provider-specific assertions")]
    pub query: String,
    pub headers: HeaderMap,
    pub body: Bytes,
}

pub(crate) struct MockResp {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

impl MockResp {
    pub fn json(status: u16, body: &str) -> Self {
        Self {
            status,
            headers: vec![("content-type", "application/json".into())],
            body: body.into(),
        }
    }
    pub fn sse(body: &str) -> Self {
        Self {
            status: 200,
            headers: vec![("content-type", "text/event-stream".into())],
            body: body.into(),
        }
    }
    pub fn bytes(status: u16, content_type: &'static str, body: Vec<u8>) -> Self {
        Self {
            status,
            headers: vec![("content-type", content_type.into())],
            body,
        }
    }
    pub fn with(mut self, name: &'static str, value: &str) -> Self {
        self.headers.push((name, value.into()));
        self
    }
}

pub(crate) fn header(headers: &HeaderMap, name: &str) -> String {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_owned()
}

/// Serve `handler` on a loopback port; returns the `http://127.0.0.1:port` base URL.
pub(crate) async fn spawn_mock(
    handler: impl Fn(MockReq) -> MockResp + Send + Sync + 'static,
) -> String {
    let handler = Arc::new(handler);
    let app = Router::new().fallback(
        move |method: http::Method, uri: Uri, headers: HeaderMap, body: Bytes| {
            let handler = handler.clone();
            async move {
                let reply = handler(MockReq {
                    method: method.to_string(),
                    path: uri.path().to_owned(),
                    query: uri.query().unwrap_or_default().to_owned(),
                    headers,
                    body,
                });
                let mut response = http::Response::builder().status(reply.status);
                for (name, value) in reply.headers {
                    response = response.header(name, value);
                }
                response.body(axum::body::Body::from(reply.body)).unwrap()
            }
        },
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{address}")
}

/// Serve `parts` as separately flushed chunks of one 200 response (a lying
/// `content-length` is deliberately omitted: the relay must not depend on it).
pub(crate) async fn spawn_chunked(content_type: &'static str, parts: Vec<String>) -> String {
    let parts = Arc::new(parts);
    let app = Router::new().fallback(move || {
        let parts = parts.clone();
        async move {
            let stream = futures::stream::unfold(0usize, move |index| {
                let parts = parts.clone();
                async move {
                    let part = parts.get(index)?.clone();
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                    Some((Ok::<_, std::io::Error>(Bytes::from(part)), index + 1))
                }
            });
            http::Response::builder()
                .status(200)
                .header("content-type", content_type)
                .body(axum::body::Body::from_stream(stream))
                .unwrap()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{address}")
}
