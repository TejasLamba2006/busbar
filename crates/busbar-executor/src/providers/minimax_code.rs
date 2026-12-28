use async_trait::async_trait;
use bytes::Bytes;
use busbar_core::{Error, Result};
use busbar_providers::registry::{AuthScheme, ProviderFormat};
use serde_json::{Value, json};

use crate::{ExecBody, ExecRequest, ExecResponse, Executor};

pub struct MinimaxCodeExecutor;

#[async_trait]
impl Executor for MinimaxCodeExecutor {
    async fn execute(&self, mut req: ExecRequest) -> Result<ExecResponse> {
        // Go `isMinimaxLease`: a desktop-app sign-in carries no stored key, so the bearer comes from
        // the local broker before the request is built.
        let leased = crate::mcodelease::is_lease_auth_type(&req.auth_type)
            || crate::mcodelease::is_lease_connection(Some(&req.conn_data));
        if leased {
            req.credential = crate::mcodelease::get_lease_token(Some(&req.conn_data))
                .await
                .map_err(|error| Error::Transport(error.to_string()))?
                .access_token;
        }
        let lease_data = leased.then(|| req.conn_data.clone());
        forward(req, lease_data).await
    }
}

/// Everything after the bearer is settled: a leased token only differs in the 401 invalidation.
async fn forward(
    mut req: ExecRequest,
    lease_data: Option<serde_json::Map<String, Value>>,
) -> Result<ExecResponse> {
    if req.credential.trim().is_empty() || req.credential.starts_with("vela_ctrl_") {
        return Err(Error::Unauthorized(
            "minimax-code requires an OAuth runtime key".into(),
        ));
    }
    let mut base = req
        .conn_data
        .get("baseUrl")
        .and_then(Value::as_str)
        .unwrap_or(&req.upstream.url)
        .trim_end_matches('/')
        .to_owned();
    for suffix in ["/v1/messages", "/messages"] {
        if let Some(root) = base.strip_suffix(suffix) {
            base = root.to_owned();
            break;
        }
    }
    req.upstream.url = format!("{base}/v1/messages");
    req.upstream.format = ProviderFormat::Claude;
    req.upstream.auth_header = Some("Authorization".into());
    req.upstream.auth_scheme = AuthScheme::Bearer;
    // Go `minimaxCodeHeaders`: these are defaults; the registry's own non-empty static headers win.
    let defaults = [
        ("x-api-key", "sk-xxx".to_owned()),
        ("X-Mavis-Agent-Id", "main".to_owned()),
        ("anthropic-version", "2023-06-01".to_owned()),
        (
            "X-Mavis-Timezone-Offset",
            (-chrono::Local::now().offset().local_minus_utc()).to_string(),
        ),
        (
            "X-Mavis-Session-Id",
            if req.session_id.trim().is_empty() {
                uuid::Uuid::new_v4().to_string()
            } else {
                req.session_id.trim().to_owned()
            },
        ),
    ];
    for (name, value) in defaults {
        let configured = req
            .upstream
            .headers
            .iter()
            .any(|(key, set)| key.eq_ignore_ascii_case(name) && !set.is_empty());
        if !configured {
            req.upstream.headers.push((name.into(), value));
        }
    }
    // Only a Claude client's own body carries a knob the gateway may reject; an OpenAI
    // client's effort was mapped onto output_config on purpose (Go `ForwardMinimaxCode`).
    if req.client_format == busbar_core::ClientFormat::Claude {
        strip_output_config(&mut req.body, &req.model);
    }
    if let Some(object) = req.body.as_object_mut() {
        object
            .entry("model")
            .or_insert(Value::String(req.model.clone()));
    }
    let response = crate::executors::ClaudeExecutor.execute(req).await?;
    // A leased token the desktop app has rotated answers 401: drop the cached copy so the
    // caller's refresh-and-retry asks the broker again.
    if response.status == 401
        && let Some(data) = &lease_data
    {
        crate::mcodelease::invalidate_lease_token(Some(data));
    }
    let (status, body) = normalize_quota_response(response.status, response.body);
    Ok(ExecResponse { status, body, ..response })
}

fn normalize_quota_response(status: u16, body: ExecBody) -> (u16, ExecBody) {
    let ExecBody::Buffered(body) = body else {
        return (status, body);
    };
    if !matches!(status, 402 | 403) || !quota_exhausted(&body) {
        return (status, ExecBody::Buffered(body));
    }
    (429, ExecBody::Buffered(Bytes::from(quota_body(&body))))
}

fn quota_exhausted(body: &[u8]) -> bool {
    let text = String::from_utf8_lossy(body).to_ascii_lowercase();
    [
        "insufficient",
        "balance",
        "credit",
        "quota",
        "exhaust",
        "limit",
        "余额",
        "积分",
        "额度",
        "不足",
        "用完",
        "上限",
    ]
    .iter()
    .any(|word| text.contains(word))
}

fn quota_body(body: &[u8]) -> Vec<u8> {
    let value: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    // Go `quotaMessage`: the first non-blank message of the envelope shapes MiniMax uses, else the raw body.
    let raw = String::from_utf8_lossy(body);
    let message = ["/error/message", "/message", "/msg", "/base_resp/status_msg"]
        .iter()
        .filter_map(|path| value.pointer(path).and_then(Value::as_str))
        .map(str::trim)
        .find(|message| !message.is_empty())
        .unwrap_or_else(|| raw.trim());
    serde_json::to_vec(&json!({"type":"error","error":{"type":"rate_limit_error","message":format!("usage limit reached: {message}")}})).unwrap_or_default()
}

pub(crate) fn strip_output_config(body: &mut Value, model: &str) {
    if model != "MiniMax-M4"
        && let Some(object) = body.as_object_mut()
    {
        object.remove("output_config");
    }
}

#[cfg(test)]
mod output_config_tests {
    use super::*;
    use serde_json::json;

    // go: internal/proxy/executor/minimax_code_quota_test.go::TestNormalizeQuotaResponse
    #[test]
    fn quota_wording_matrix_matches_go() {
        let cases = [
            (402, r#"{"error":{"message":"积分不足，请充值或签到"}}"#, 429),
            (403, r#"{"message":"insufficient balance"}"#, 429),
            (402, "额度已用完", 429),
            (403, r#"{"base_resp":{"status_msg":"credit exhausted"}}"#, 429),
            (429, r#"{"error":{"message":"slow down"}}"#, 429),
            (403, r#"{"error":{"message":"invalid token"}}"#, 403),
            (402, r#"{"error":{"message":"model not found"}}"#, 402),
            (500, r#"{"error":{"message":"insufficient balance"}}"#, 500),
            (200, r#"{"content":[{"type":"text","text":"your balance looks fine"}]}"#, 200),
        ];
        for (status, input, expected) in cases {
            let (actual_status, body) = normalize_quota_response(status, ExecBody::Buffered(Bytes::from(input)));
            assert_eq!(actual_status, expected, "status {status}, body {input}");
            let ExecBody::Buffered(body) = body else {
                panic!("quota normalization must preserve buffered body");
            };
            if expected == 429 && status != 429 {
                let body: Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(body["error"]["type"], "rate_limit_error");
                assert!(body["error"]["message"].as_str().unwrap().contains("usage limit reached"));
                let original: Value = serde_json::from_str(input).unwrap_or(Value::Null);
                let source_message = original.pointer("/error/message").or_else(|| original.get("message")).or_else(|| original.pointer("/base_resp/status_msg")).and_then(Value::as_str).unwrap_or(input);
                assert!(body["error"]["message"].as_str().unwrap().contains(source_message));
            } else {
                assert_eq!(body, input.as_bytes());
            }
        }
    }

    // go: internal/proxy/executor/minimax_code_quota_test.go::TestNormalizeQuotaResponse_ProducesFallbackError
    #[test]
    fn quota_normalization_produces_typed_fallback_status() {
        let input = r#"{"error":{"message":"积分不足"}}"#;
        let (status, normalized) = normalize_quota_response(403, ExecBody::Buffered(Bytes::from(input)));
        assert_eq!(status, 429);
        let ExecBody::Buffered(normalized) = normalized else {
            panic!("quota normalization must preserve buffered body");
        };
        let body: Value = serde_json::from_slice(&normalized).unwrap();
        assert_eq!(body["error"]["type"], "rate_limit_error");
        assert!(body["error"]["message"].as_str().unwrap().contains("积分不足"));
    }

    fn lease_request(base: &str) -> ExecRequest {
        let mut conn_data = serde_json::Map::new();
        conn_data.insert("authType".into(), json!("mcode-lease"));
        conn_data.insert("allowPrivateNetworking".into(), json!(true));
        ExecRequest {
            provider: "minimax-code".into(),
            model: "MiniMax-M2".into(),
            upstream: crate::Upstream {
                url: base.into(),
                format: ProviderFormat::Claude,
                auth_header: None,
                auth_scheme: AuthScheme::Bearer,
                headers: Vec::new(),
            },
            credential: "sk-xxx".into(),
            body: json!({"model":"MiniMax-M2","messages":[{"role":"user","content":"hi"}]}),
            stream: false,
            client_format: busbar_core::ClientFormat::Claude,
            stream_recovery_enabled: false,
            stream_length_continuation_enabled: false,
            connection_id: String::new(),
            auth_type: String::new(),
            api_key_id: String::new(),
            session_id: String::new(),
            conn_data,
            proxy_url: None,
            started: std::time::Instant::now(),
        }
    }

    // go: internal/proxy/executor/minimax_code_lease_test.go::TestMinimaxCodeHeadersUsesLeasedBearer
    #[tokio::test]
    async fn leased_bearer_replaces_the_stored_key_and_keeps_the_placeholder_header() {
        use crate::providers::test_support::{MockResp, spawn_mock};
        let seen = std::sync::Arc::new(parking_lot::Mutex::new(http::HeaderMap::new()));
        let log = seen.clone();
        let base = spawn_mock(move |request| {
            *log.lock() = request.headers;
            MockResp::json(200, r#"{"id":"m","type":"message","role":"assistant","model":"MiniMax-M2","content":[{"type":"text","text":"hi"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}"#)
        })
        .await;
        let mut request = lease_request(&base);
        request.credential = "leased-token-xyz".into();
        let lease_data = Some(request.conn_data.clone());
        forward(request, lease_data).await.expect("forward");
        let headers = seen.lock();
        assert_eq!(headers["authorization"], "Bearer leased-token-xyz");
        // The placeholder the gateway requires beside the real bearer survives a lease.
        assert_eq!(headers["x-api-key"], "sk-xxx");
    }

    // go: internal/proxy/executor/minimax_code_lease_test.go::TestIsLeaseConnectionGatesBorrow
    #[test]
    fn only_a_lease_connection_borrows_the_desktop_token() {
        for (name, data, want) in [
            ("lease", Some(json!({"authType": "mcode-lease"})), true),
            ("oauth", Some(json!({"authType": "oauth"})), false),
            ("absent", Some(json!({"fingerprintId": "f"})), false),
            ("nil", None, false),
        ] {
            let map = data.as_ref().and_then(Value::as_object);
            assert_eq!(crate::mcodelease::is_lease_connection(map), want, "{name}");
        }
    }

    // go: internal/proxy/executor/minimax_code_lease_test.go::TestForwardMinimaxCodeBrokerUnavailableBeforeUpstream
    #[tokio::test]
    async fn a_missing_broker_is_the_answer_before_any_upstream_call() {
        use crate::providers::test_support::{MockResp, spawn_mock};
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = hits.clone();
        let base = spawn_mock(move |_| {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            MockResp::json(200, "{}")
        })
        .await;
        let mut request = lease_request(&base);
        // A data dir with no capability file: no desktop install is running.
        let data_dir = tempfile::tempdir().expect("data dir");
        request
            .conn_data
            .insert("mcodeDataDir".into(), json!(data_dir.path().to_str().unwrap()));
        let direct = crate::mcodelease::get_lease_token(Some(&request.conn_data))
            .await
            .expect_err("a missing broker was not reported");
        assert_eq!(direct.code, crate::mcodelease::CODE_BROKER_UNAVAILABLE);
        match MinimaxCodeExecutor.execute(request).await {
            Err(Error::Transport(message)) => assert_eq!(message, direct.to_string()),
            other => panic!("want the lease failure, got {:?}", other.map(|r| r.status)),
        }
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0, "upstream was called with a placeholder bearer");
    }

    #[test]
    fn keeps_m4_output_config_and_strips_legacy_model_config() {
        let mut m4 = json!({"output_config":{"effort":"high"}});
        strip_output_config(&mut m4, "MiniMax-M4");
        assert_eq!(m4["output_config"]["effort"], "high");
        let mut old = json!({"output_config":{"effort":"high"}});
        strip_output_config(&mut old, "MiniMax-M3");
        assert!(old.get("output_config").is_none());
    }
}
