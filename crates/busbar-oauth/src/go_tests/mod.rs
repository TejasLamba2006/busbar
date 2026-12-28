//! Ports of the Go tests of `internal/proxy/oauth`. Each test carries a
//! `// go: <file>::<Test>` marker for `scripts/go_test_inventory.py`.

mod c12;
mod c13;
mod c14;

use axum::{Router, body::Body, extract::Request, response::Response};
use serde_json::{Map, Value};
use std::{
    future::Future,
    sync::{Arc, Mutex},
};

/// One request as the mock upstream saw it.
#[derive(Clone, Debug)]
pub(crate) struct Seen {
    pub method: String,
    pub path: String,
    pub headers: http::HeaderMap,
    pub body: Vec<u8>,
}

impl Seen {
    pub(crate) fn header(&self, name: &str) -> &str {
        self.headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
    }

    pub(crate) fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub(crate) fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("JSON request body")
    }

    /// The urlencoded body as `(name, value)` pairs.
    pub(crate) fn form(&self) -> Vec<(String, String)> {
        url::form_urlencoded::parse(&self.body)
            .into_owned()
            .collect()
    }

    pub(crate) fn form_value(&self, name: &str) -> String {
        self.form()
            .into_iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value)
            .unwrap_or_default()
    }
}

/// What the mock answers.
pub(crate) struct Reply {
    status: u16,
    body: String,
    headers: Vec<(String, String)>,
}

impl Reply {
    pub(crate) fn new(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            body: body.into(),
            headers: Vec::new(),
        }
    }

    pub(crate) fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }
}

/// A loopback upstream (Go `httptest.NewServer`) that records what it receives.
#[derive(Clone)]
pub(crate) struct Mock {
    pub base: String,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Mock {
    pub(crate) fn requests(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    pub(crate) fn hits(&self) -> usize {
        self.seen.lock().unwrap().len()
    }

    /// Maps the vendor URL `from` onto this mock at `path`.
    pub(crate) fn at(&self, from: &'static str, path: &str) -> (&'static str, String) {
        (from, format!("{}{path}", self.base))
    }
}

/// Serves `handler(request, index)` for every request, in arrival order.
pub(crate) async fn mock(
    handler: impl Fn(&Seen, usize) -> Reply + Send + Sync + 'static,
) -> Mock {
    let seen = Arc::new(Mutex::new(Vec::<Seen>::new()));
    let recorded = seen.clone();
    let handler = Arc::new(handler);
    let router = Router::new().fallback(move |request: Request| {
        let (recorded, handler) = (recorded.clone(), handler.clone());
        async move {
            let (parts, body) = request.into_parts();
            let bytes = axum::body::to_bytes(body, 4 << 20).await.unwrap_or_default();
            let entry = Seen {
                method: parts.method.to_string(),
                path: parts.uri.path().to_owned(),
                headers: parts.headers,
                body: bytes.to_vec(),
            };
            let index = {
                let mut seen = recorded.lock().unwrap();
                seen.push(entry.clone());
                seen.len() - 1
            };
            let reply = handler(&entry, index);
            let mut response = Response::builder().status(reply.status);
            for (name, value) in &reply.headers {
                response = response.header(name, value);
            }
            response.body(Body::from(reply.body)).unwrap()
        }
    });
    let base = crate::test_support::serve(router).await;
    Mock { base, seen }
}

/// A mock that always answers `status` / `body`.
pub(crate) async fn fixed(status: u16, body: &'static str) -> Mock {
    mock(move |_, _| Reply::new(status, body).header("content-type", "application/json")).await
}

/// Runs `future` with each vendor URL prefix remapped to its loopback mock (Go tests reassigning
/// a package-level endpoint variable).
pub(crate) async fn mapped<F: Future>(pairs: Vec<(&'static str, String)>, future: F) -> F::Output {
    crate::endpoint::TEST_ENDPOINTS.scope(pairs, future).await
}

/// A connection row's `data` as the refresher receives it.
pub(crate) fn connection(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        other => panic!("connection must be an object, got {other}"),
    }
}

pub(crate) fn refresher() -> crate::OauthRefresher {
    crate::OauthRefresher::new(reqwest::Client::new())
}

/// Seconds from now until `expires_at`, as the connection update would stamp it.
pub(crate) fn lifetime(expires_at: Option<i64>) -> i64 {
    expires_at.expect("an expiry") - chrono::Utc::now().timestamp()
}

pub(crate) fn assert_lifetime(expires_at: Option<i64>, want: i64) {
    let got = lifetime(expires_at);
    assert!((want - 5..=want + 1).contains(&got), "expires in {got}s, want {want}s");
}

/// Go `providers.IsRefreshGrantDead`.
pub(crate) fn grant_dead(error: &busbar_core::Error) -> bool {
    busbar_chat::service::dead_grant_status(error).is_some()
}

/// Go `providers.IsRefreshUnauthorized`.
pub(crate) fn unauthorized(error: &busbar_core::Error) -> bool {
    matches!(error, busbar_core::Error::Unauthorized(_) | busbar_core::Error::Upstream { status: 401, .. })
}

/// The public half of the P-256 key stored as `jwk` (the JSON a connection keeps under `dpopJwk`).
pub(crate) fn public_key(jwk: &str) -> p256::ecdsa::VerifyingKey {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    let parsed: Value = serde_json::from_str(jwk).expect("a JWK");
    let coordinate = |name: &str| URL_SAFE_NO_PAD.decode(parsed[name].as_str().unwrap()).unwrap();
    let point = [&[0x04][..], &coordinate("x"), &coordinate("y")].concat();
    p256::ecdsa::VerifyingKey::from_sec1_bytes(&point).expect("a P-256 point")
}

/// Whether `proof` is a DPoP JWT signed (raw R||S) by the key behind `jwk`.
pub(crate) fn proof_verifies(jwk: &str, proof: &str) -> bool {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use p256::ecdsa::{Signature, signature::Verifier};
    let parts: Vec<_> = proof.split('.').collect();
    let Some([head, claims, signature]) = parts.get(..3).map(|parts| [parts[0], parts[1], parts[2]]) else {
        return false;
    };
    let Ok(raw) = URL_SAFE_NO_PAD.decode(signature) else {
        return false;
    };
    let Ok(signature) = Signature::from_slice(&raw) else {
        return false;
    };
    public_key(jwk)
        .verify(format!("{head}.{claims}").as_bytes(), &signature)
        .is_ok()
}

/// A proof's claims segment as text.
pub(crate) fn proof_claims(proof: &str) -> String {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    proof
        .split('.')
        .nth(1)
        .and_then(|segment| URL_SAFE_NO_PAD.decode(segment).ok())
        .map(|raw| String::from_utf8_lossy(&raw).into_owned())
        .unwrap_or_default()
}
