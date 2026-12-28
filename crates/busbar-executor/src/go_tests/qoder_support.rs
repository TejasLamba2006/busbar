//! Shared fixtures for the Qoder ports (internal/proxy/executor/qoder_*_test.go).

use std::{collections::HashMap, sync::Arc};

use async_trait::async_trait;
use futures::StreamExt;
use busbar_core::{ClientFormat, Error};
use busbar_providers::registry::{AuthScheme, ProviderFormat};
use serde_json::{Map, Value, json};

use crate::{
    ExecBody, ExecRequest, ExecResponse, Upstream,
    providers::{
        qoder_aliases,
        qoder_catalog::{CATALOGS, Catalog, catalog_key},
        qoder_cosy::QoderCosyCreds,
        qoder_credentials::Doer,
        qoder_endpoints::Region,
    },
};

/// Go `qoderSeedCatalog`: installs a `model_config` for creds, so a test does not have to stand up
/// a model list. Every test owns its credential (the cache is process-wide and tests run in
/// parallel), so there is nothing to clean up.
pub(super) fn seed_catalog(creds: &QoderCosyCreds, region: Region, configs: Value) {
    let raw: HashMap<String, Map<String, Value>> = configs
        .as_object()
        .expect("configs object")
        .iter()
        .map(|(key, config)| {
            (
                key.clone(),
                config.as_object().expect("config object").clone(),
            )
        })
        .collect();
    let now = std::time::Instant::now();
    CATALOGS.write().insert(
        catalog_key(creds, region),
        Arc::new(Catalog {
            names: qoder_aliases::catalog_names(&raw),
            raw_configs: raw,
            attempted_at: None,
            expires_at: Some(now + std::time::Duration::from_secs(3600)),
        }),
    );
}

pub(super) fn creds_for(tag: &str) -> QoderCosyCreds {
    QoderCosyCreds {
        user_id: format!("user-{tag}"),
        auth_token: format!("auth-token-{tag}"),
        machine_id: "machine-1".into(),
        ..QoderCosyCreds::default()
    }
}

/// Go `qoderFixture`.
pub(super) fn fixture(tag: &str) -> QoderCosyCreds {
    let creds = creds_for(tag);
    seed_catalog(
        &creds,
        Region::Intl,
        json!({"qfmodel": {"key": "qfmodel", "max_input_tokens": 131072.0, "max_output_tokens": 8192.0, "is_reasoning": true}}),
    );
    creds
}

/// Go `qoderParityCreds`: a credential no other test uses.
pub(super) fn parity_creds(suffix: &str) -> QoderCosyCreds {
    QoderCosyCreds {
        user_id: format!("parity-user-{suffix}"),
        auth_token: format!("dt-parity-{suffix}"),
        machine_id: "m1".into(),
        ..QoderCosyCreds::default()
    }
}

/// Go `qoderCountingDoer`: serves one canned model-list answer and counts calls.
pub(super) struct CountingDoer {
    pub calls: std::sync::atomic::AtomicUsize,
    pub state: std::sync::Mutex<(String, Option<String>)>,
}

impl CountingDoer {
    pub(super) fn ok(body: &str) -> Self {
        Self {
            calls: 0.into(),
            state: std::sync::Mutex::new((body.into(), None)),
        }
    }

    pub(super) fn failing(message: &str) -> Self {
        Self {
            calls: 0.into(),
            state: std::sync::Mutex::new((String::new(), Some(message.into()))),
        }
    }

    pub(super) fn recover(&self, body: &str) {
        *self.state.lock().unwrap() = (body.into(), None);
    }

    pub(super) fn fail(&self, message: &str) {
        *self.state.lock().unwrap() = (String::new(), Some(message.into()));
    }

    pub(super) fn calls(&self) -> usize {
        self.calls.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[async_trait]
impl Doer for CountingDoer {
    async fn send(
        &self,
        _method: &str,
        _url: &str,
        _headers: &HashMap<String, String>,
        _body: Option<&[u8]>,
    ) -> Result<(u16, Vec<u8>), String> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let (body, error) = self.state.lock().unwrap().clone();
        match error {
            Some(error) => Err(error),
            None => Ok((200, body.into_bytes())),
        }
    }
}

/// A doer that hands every call to a closure (Go test `do := func(...)`).
pub(super) struct FnDoer<F>(pub F);

#[async_trait]
impl<F> Doer for FnDoer<F>
where
    F: Fn(&str, &str) -> (u16, Vec<u8>) + Send + Sync,
{
    async fn send(
        &self,
        method: &str,
        url: &str,
        _headers: &HashMap<String, String>,
        _body: Option<&[u8]>,
    ) -> Result<(u16, Vec<u8>), String> {
        Ok((self.0)(method, url))
    }
}

/// Go `qoderSSE`: each `data:` line is a `{statusCodeValue, body}` envelope whose `body` is a JSON
/// *string* holding the chunk.
pub(super) fn qoder_sse(chunks: &[&str]) -> String {
    let mut out = String::new();
    for chunk in chunks {
        let frame = json!({
            "headers": {"Content-Type": ["application/json"]},
            "body": chunk,
            "statusCodeValue": 200,
            "statusCode": "OK",
        });
        out.push_str(&format!("data: {frame}\n\n"));
    }
    out.push_str("event:finish\n");
    out.push_str("data: {\"firstTokenDuration\":10,\"totalDuration\":20,\"serverDuration\":5}\n\n");
    out
}

/// Go `qoderEnvelopeError`: one non-200 envelope.
pub(super) fn envelope_error(status: i64, body: &str) -> String {
    let frame = json!({
        "headers": {"Content-Type": ["application/json"]},
        "body": body,
        "statusCodeValue": status,
        "statusCode": "BAD_REQUEST",
    });
    format!("data: {frame}\n\n")
}

/// Go `qoderChunk`: one OpenAI chat-completion chunk, to be wrapped by [`qoder_sse`].
pub(super) fn chunk(delta: &str, finish: &str) -> String {
    format!(
        r#"{{"id":"chatcmpl-1","object":"chat.completion.chunk","created":1,"choices":[{{"index":0,"delta":{delta},"finish_reason":{finish}}}]}}"#
    )
}

pub(super) const QUEUED_INNER: &str = r#"{"code":"10605","message":"{\"isQueued\":true,\"queueType\":\"p3\",\"retryAfterSeconds\":30,\"subCode\":\"RESOURCE_LIMIT\"}","subCode":"RESOURCE_LIMIT"}"#;

/// Go `qoderRequest`: a request that satisfies the COSY signer, with the catalogue seeded because
/// chat resolves `model_config` from the live model list before it sends anything.
pub(super) fn request(base: &str, tag: &str) -> ExecRequest {
    let creds = creds_for(tag);
    seed_catalog(
        &creds,
        Region::Intl,
        json!({"model": {"key": "model", "max_input_tokens": 131072.0, "max_output_tokens": 8192.0}}),
    );
    exec_request(
        base,
        &creds,
        json!({"model": "qd/model", "messages": [{"role": "user", "content": "hi"}], "stream": false}),
        false,
    )
}

pub(super) fn exec_request(
    base: &str,
    creds: &QoderCosyCreds,
    body: Value,
    stream: bool,
) -> ExecRequest {
    let mut conn = Map::new();
    conn.insert("userId".into(), json!(creds.user_id));
    if !creds.machine_id.is_empty() {
        conn.insert("machineId".into(), json!(creds.machine_id));
    }
    conn.insert("baseUrl".into(), json!(base));
    conn.insert("allowPrivateNetworking".into(), json!(true));
    ExecRequest {
        stream_recovery_enabled: false,
        stream_length_continuation_enabled: false,
        provider: "qoder".into(),
        model: "model".into(),
        upstream: Upstream {
            url: base.to_owned(),
            format: ProviderFormat::OpenAi,
            auth_header: None,
            auth_scheme: AuthScheme::Bearer,
            headers: Vec::new(),
        },
        credential: creds.auth_token.clone(),
        body,
        stream,
        client_format: ClientFormat::Chat,
        connection_id: String::new(),
        auth_type: "oauth".into(),
        api_key_id: String::new(),
        session_id: String::new(),
        conn_data: conn,
        proxy_url: None,
        started: std::time::Instant::now(),
    }
}

/// The answer a client would read, whichever way it was delivered.
pub(super) async fn body_of(response: ExecResponse) -> String {
    match response.body {
        ExecBody::Buffered(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        ExecBody::Stream(mut stream) => {
            let mut out = Vec::new();
            while let Some(chunk) = stream.next().await {
                out.extend_from_slice(&chunk.expect("stream chunk"));
            }
            String::from_utf8_lossy(&out).into_owned()
        }
    }
}

/// The upstream status and body of an `Error::Upstream`.
pub(super) fn upstream_of(error: Error) -> (u16, String) {
    match error {
        Error::Upstream { status, body } => (status, body),
        other => panic!("want an upstream error, got {other:?}"),
    }
}
