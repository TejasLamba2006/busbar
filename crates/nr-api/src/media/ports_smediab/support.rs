//! Recording loopback upstream shared by the ported media tests.

use std::sync::{Arc, Mutex};

use axum::{
    Router,
    body::{Body, Bytes},
    http::{HeaderMap, HeaderName, StatusCode, Uri},
    response::Response,
    routing::any,
};

#[derive(Clone, Debug)]
pub(super) struct Cap {
    pub path: String,
    pub query: String,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl Cap {
    pub(super) fn header(&self, name: &str) -> String {
        self.headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned()
    }

    pub(super) fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).expect("upstream body is JSON")
    }
}

pub(super) type Caps = Arc<Mutex<Vec<Cap>>>;

pub(super) struct Canned {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

pub(super) fn canned(status: u16, content_type: &str, body: impl Into<Vec<u8>>) -> Canned {
    Canned {
        status,
        headers: vec![("content-type", content_type.to_owned())],
        body: body.into(),
    }
}

/// Upstream answering every request with `handler`'s reply; each request is recorded.
pub(super) fn capture_with(
    handler: impl Fn(&Cap) -> Canned + Send + Sync + 'static,
) -> (Router, Caps) {
    let caps: Caps = Arc::default();
    let seen = caps.clone();
    let handler = Arc::new(handler);
    let router = Router::new().fallback(any(
        move |uri: Uri, headers: HeaderMap, body: Bytes| {
            let seen = seen.clone();
            let handler = handler.clone();
            async move {
                let cap = Cap {
                    path: uri.path().to_owned(),
                    query: uri.query().unwrap_or_default().to_owned(),
                    headers,
                    body: body.to_vec(),
                };
                let reply = handler(&cap);
                seen.lock().unwrap().push(cap);
                let mut response = Response::new(Body::from(reply.body));
                *response.status_mut() = StatusCode::from_u16(reply.status).unwrap();
                for (name, value) in reply.headers {
                    response
                        .headers_mut()
                        .append(HeaderName::from_static(name), value.parse().unwrap());
                }
                response
            }
        },
    ));
    (router, caps)
}

pub(super) fn capture(status: u16, content_type: &str, body: &str) -> (Router, Caps) {
    let content_type = content_type.to_owned();
    let body = body.to_owned();
    capture_with(move |_| canned(status, &content_type, body.clone()))
}

pub(super) fn caps_len(caps: &Caps) -> usize {
    caps.lock().unwrap().len()
}

pub(super) fn last_cap(caps: &Caps) -> Cap {
    caps.lock()
        .unwrap()
        .last()
        .cloned()
        .expect("upstream saw no request")
}
