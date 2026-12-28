//! Go `live_catalog_*_test.go`, ported (see the `// go:` markers): the live model catalogues of
//! `/v1/models`, their negative/stale caches, shared fetch and prewarm.

#[path = "../common/mod.rs"]
mod common;

mod claude;
mod codex;
mod commandcode;
mod flight;
mod handler;
mod kiro;
mod minimax;
mod modelsfeed;
mod parsers;
mod qoder;

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use axum::{Router, body::Body, http::Request, http::StatusCode};
use busbar_chat::live_catalog::{Config, Endpoints, LiveCatalog};
use busbar_db::repo::ProviderConnection;
use serde_json::{Value, json};
use tower::ServiceExt;

use common::Fixture;

/// One request an upstream received.
#[derive(Clone, Debug, Default)]
pub struct Seen {
    pub path: String,
    pub query: String,
    /// Lowercased header names.
    pub headers: HashMap<String, String>,
}

impl Seen {
    pub fn header(&self, name: &str) -> &str {
        self.headers.get(name).map_or("", String::as_str)
    }
}

/// Holds an answer back until the test opens the gate.
pub struct Gate(tokio::sync::watch::Sender<bool>);

impl Gate {
    pub fn closed() -> Arc<Self> {
        Arc::new(Self(tokio::sync::watch::channel(false).0))
    }

    pub fn open(&self) {
        self.0.send_replace(true);
    }

    async fn wait(&self) {
        let mut open = self.0.subscribe();
        let _ = open.wait_for(|open| *open).await;
    }
}

pub struct Answer {
    pub status: u16,
    pub body: String,
    pub gate: Option<Arc<Gate>>,
}

impl Answer {
    pub fn json(body: &str) -> Self {
        Self {
            status: 200,
            body: body.to_owned(),
            gate: None,
        }
    }

    pub fn status(status: u16) -> Self {
        Self {
            status,
            body: String::new(),
            gate: None,
        }
    }

    pub fn after(mut self, gate: &Arc<Gate>) -> Self {
        self.gate = Some(gate.clone());
        self
    }
}

pub struct Upstream {
    pub url: String,
    log: Arc<Mutex<Vec<Seen>>>,
}

impl Upstream {
    pub fn hits(&self) -> usize {
        self.log.lock().expect("log").len()
    }

    pub fn seen(&self) -> Vec<Seen> {
        self.log.lock().expect("log").clone()
    }

    pub fn last(&self) -> Seen {
        self.seen().pop().expect("the upstream was never called")
    }
}

/// A loopback upstream answering `script(request, hit_number)` for every path.
pub async fn upstream(script: impl Fn(&Seen, usize) -> Answer + Send + Sync + 'static) -> Upstream {
    let log = Arc::new(Mutex::new(Vec::new()));
    let script = Arc::new(script);
    let shared = log.clone();
    let app = Router::new().fallback(move |request: Request<Body>| {
        let (log, script) = (shared.clone(), script.clone());
        async move {
            let seen = Seen {
                path: request.uri().path().to_owned(),
                query: request.uri().query().unwrap_or_default().to_owned(),
                headers: request
                    .headers()
                    .iter()
                    .filter_map(|(name, value)| {
                        Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned()))
                    })
                    .collect(),
            };
            let hit = {
                let mut log = log.lock().expect("log");
                log.push(seen.clone());
                log.len()
            };
            let answer = script(&seen, hit);
            if let Some(gate) = &answer.gate {
                gate.wait().await;
            }
            let mut response = axum::response::Response::new(Body::from(answer.body));
            *response.status_mut() = StatusCode::from_u16(answer.status).unwrap_or(StatusCode::OK);
            response.headers_mut().insert(
                "content-type",
                axum::http::HeaderValue::from_static("application/json"),
            );
            response
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
    Upstream {
        url: format!("http://{address}"),
        log,
    }
}

/// A catalogue whose resolvers dial `endpoints` and cache for `ttl`.
pub fn catalog(endpoints: Endpoints) -> Arc<LiveCatalog> {
    catalog_with(Config {
        endpoints,
        ..Config::default()
    })
}

pub fn catalog_with(config: Config) -> Arc<LiveCatalog> {
    Arc::new(LiveCatalog::new(config))
}

/// A fixture whose live catalogue dials `endpoints`.
pub fn fixture_with(endpoints: Endpoints) -> Fixture {
    let mut fixture = common::fixture();
    fixture.state.live_catalog = catalog(endpoints);
    fixture
}

/// A connection row as the resolver reads it.
pub fn conn(id: &str, provider: &str, data: &str) -> ProviderConnection {
    serde_json::from_value(json!({
        "id": id, "provider": provider, "authType": "apikey", "isActive": 1, "data": data,
        "createdAt": "2026-07-18T00:00:00Z", "updatedAt": "2026-07-18T00:00:00Z"
    }))
    .expect("connection row")
}

/// The `data` array of `GET /v1/models`.
pub async fn models(fixture: &Fixture) -> Vec<Value> {
    let response = fixture
        .app()
        .oneshot(
            Request::builder()
                .uri("/v1/models")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("route");
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 32 << 20)
        .await
        .expect("body");
    serde_json::from_slice::<Value>(&bytes).expect("models JSON")["data"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

pub fn ids(entries: &[Value]) -> Vec<String> {
    entries
        .iter()
        .filter_map(|entry| entry["id"].as_str().map(str::to_owned))
        .collect()
}

pub fn has(ids: &[String], id: &str) -> bool {
    ids.iter().any(|candidate| candidate == id)
}

/// Live catalogues publish provider-wide limits and lane contracts; tests that read those back
/// for the same provider take this lock so they cannot overwrite each other.
pub static PROVIDER_GLOBALS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
