//! A fake Zed cloud on a loopback port: mints LLM tokens, serves the model catalogue, records the
//! shape of both auth layers and answers `/completions` from a scripted reply. A streamed reply
//! can be gated, so a test decides when the upstream sends its next frame.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use http::{HeaderMap, Method, Response, Uri};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::{Notify, Semaphore};

use super::auth::{COMPLETIONS_PATH, LLM_TOKENS_PATH, MODELS_PATH, SYSTEM_ID_HEADER};

/// An unsigned JWT whose payload carries `exp`; the gateway never verifies the signature.
pub(super) fn jwt(exp: i64) -> String {
    let encode = |bytes: &[u8]| URL_SAFE_NO_PAD.encode(bytes);
    let payload = serde_json::to_vec(&json!({"exp": exp})).unwrap();
    format!("{}.{}.sig", encode(br#"{"alg":"HS256"}"#), encode(&payload))
}

pub(super) enum Reply {
    Plain {
        status: u16,
        content_type: &'static str,
        body: String,
        headers: Vec<(&'static str, &'static str)>,
    },
    /// Sends `first`, then waits for `gate` before sending `rest`.
    Gated {
        first: String,
        gate: Arc<Notify>,
        rest: String,
    },
}

impl Reply {
    pub(super) fn ndjson(body: &str) -> Self {
        Self::Plain {
            status: 200,
            content_type: "application/x-ndjson",
            body: body.to_owned(),
            headers: Vec::new(),
        }
    }

    pub(super) fn sse(body: &str) -> Self {
        Self::Plain {
            status: 200,
            content_type: "text/event-stream",
            body: body.to_owned(),
            headers: Vec::new(),
        }
    }

    pub(super) fn status(status: u16, body: &str) -> Self {
        Self::Plain {
            status,
            content_type: "application/json",
            body: body.to_owned(),
            headers: Vec::new(),
        }
    }
}

#[derive(Default)]
pub(super) struct Seen {
    pub token_calls: usize,
    pub token_method: String,
    pub token_auth: String,
    pub token_system: String,
    pub token_body: Value,
    pub models_calls: usize,
    pub models_auth: String,
    pub completion_calls: usize,
    pub completion_auth: Vec<String>,
    pub completion_system: String,
    pub completion_accept: String,
    pub envelope: Value,
}

struct Shared {
    seen: Mutex<Seen>,
    reply: Box<dyn Fn(usize) -> Reply + Send + Sync>,
    models: Option<String>,
    mint_gate: Option<Arc<Semaphore>>,
    mint_reject: Option<(u16, &'static str)>,
}

pub(super) struct Probe {
    pub base: String,
    shared: Arc<Shared>,
}

impl Probe {
    pub(super) async fn start(reply: impl Fn(usize) -> Reply + Send + Sync + 'static) -> Self {
        Self::start_with(reply, None, None).await
    }

    /// `models` is the `/models` body; `mint_gate`, when set, holds every token mint until the
    /// test releases it.
    pub(super) async fn start_with(
        reply: impl Fn(usize) -> Reply + Send + Sync + 'static,
        models: Option<&str>,
        mint_gate: Option<Arc<Semaphore>>,
    ) -> Self {
        Self::start_all(reply, models, mint_gate, None).await
    }

    /// A cloud whose token exchange refuses every credential with `(status, body)`.
    pub(super) async fn rejecting_mint(status: u16, body: &'static str) -> Self {
        Self::start_all(
            |_| Reply::status(200, "{}"),
            None,
            None,
            Some((status, body)),
        )
        .await
    }

    async fn start_all(
        reply: impl Fn(usize) -> Reply + Send + Sync + 'static,
        models: Option<&str>,
        mint_gate: Option<Arc<Semaphore>>,
        mint_reject: Option<(u16, &'static str)>,
    ) -> Self {
        let shared = Arc::new(Shared {
            seen: Mutex::new(Seen::default()),
            reply: Box::new(reply),
            models: models.map(str::to_owned),
            mint_gate,
            mint_reject,
        });
        let handler = shared.clone();
        let app = Router::new().fallback(
            move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
                let shared = handler.clone();
                async move { shared.handle(method, uri.path(), headers, body).await }
            },
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            base: format!("http://{address}"),
            shared,
        }
    }

    pub(super) fn seen<T>(&self, read: impl FnOnce(&Seen) -> T) -> T {
        read(&self.shared.seen.lock())
    }
}

fn header(headers: &HeaderMap, name: &str) -> String {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned()
}

impl Shared {
    async fn handle(
        &self,
        method: Method,
        path: &str,
        headers: HeaderMap,
        body: Bytes,
    ) -> Response<Body> {
        let json_body = || serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null);
        match path {
            LLM_TOKENS_PATH => {
                {
                    let mut seen = self.seen.lock();
                    seen.token_calls += 1;
                    seen.token_method = method.to_string();
                    seen.token_auth = header(&headers, "authorization");
                    seen.token_system = header(&headers, SYSTEM_ID_HEADER);
                    seen.token_body = json_body();
                }
                if let Some(gate) = &self.mint_gate {
                    gate.acquire().await.unwrap().forget();
                }
                if let Some((status, body)) = self.mint_reject {
                    return plain(status, "application/json", body.into(), &[]);
                }
                let token = jwt(chrono::Utc::now().timestamp() + 7200);
                plain(
                    200,
                    "application/json",
                    json!({"token": token}).to_string(),
                    &[],
                )
            }
            MODELS_PATH => {
                {
                    let mut seen = self.seen.lock();
                    seen.models_calls += 1;
                    seen.models_auth = header(&headers, "authorization");
                }
                match &self.models {
                    Some(models) => plain(200, "application/json", models.clone(), &[]),
                    None => plain(404, "application/json", "{}".into(), &[]),
                }
            }
            COMPLETIONS_PATH => {
                let attempt = {
                    let mut seen = self.seen.lock();
                    seen.completion_calls += 1;
                    seen.completion_auth.push(header(&headers, "authorization"));
                    seen.completion_system = header(&headers, SYSTEM_ID_HEADER);
                    seen.completion_accept = header(&headers, "accept");
                    seen.envelope = json_body();
                    seen.completion_calls
                };
                match (self.reply)(attempt) {
                    Reply::Plain {
                        status,
                        content_type,
                        body,
                        headers,
                    } => plain(status, content_type, body, &headers),
                    Reply::Gated { first, gate, rest } => {
                        let stream = async_stream::stream! {
                            yield Ok::<_, std::io::Error>(Bytes::from(first));
                            gate.notified().await;
                            yield Ok(Bytes::from(rest));
                        };
                        Response::builder()
                            .status(200)
                            .header("content-type", "application/x-ndjson")
                            .body(Body::from_stream(stream))
                            .unwrap()
                    }
                }
            }
            _ => plain(404, "text/plain", "unexpected upstream path".into(), &[]),
        }
    }
}

fn plain(
    status: u16,
    content_type: &str,
    body: String,
    headers: &[(&str, &str)],
) -> Response<Body> {
    let mut response = Response::builder()
        .status(status)
        .header("content-type", content_type);
    for (name, value) in headers {
        response = response.header(*name, *value);
    }
    response.body(Body::from(body)).unwrap()
}
