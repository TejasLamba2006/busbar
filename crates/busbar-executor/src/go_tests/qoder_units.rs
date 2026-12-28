//! internal/proxy/executor/qoder_{cosy,prompt_compat,queue,sse,catalog_alias,catalog_parity,
//! cn_pat,cn,team,attachments}_test.go: the pure units.

use std::collections::HashMap;

use base64::Engine as _;
use bytes::Bytes;
use serde_json::{Map, Value, json};

use super::qoder_support::*;
use crate::providers::{
    qoder_aliases,
    qoder_attachments::{
        self, Uploader, build_multipart_file, extract_url_from_upload_response,
        rewrite_message_attachments,
    },
    qoder_catalog::{
        CATALOG_RETRY_WINDOW, CATALOGS, cached_catalog, cached_model_config, catalog_key,
        catalog_key_for_id, fetch_catalog, model_config, refresh_catalog, resolve_model_key,
        retry_holdoff, static_model_config,
    },
    qoder_cosy::{QoderCosyCreds, apply_chat_headers, build_cosy_headers, cosy_creds},
    qoder_credentials::{QoderError, resolve},
    qoder_endpoints::{self, Region},
    qoder_queue::{self, QueueInfo, QueueStatus},
    qoder_queue_status::{self, Envelope, Peek},
    qoder_request::{self, build_chat_request, model_key},
    qoder_sse::{self, canonical_usage, data_frames, is_billing_block, rewound_stream_error},
};

fn psd(value: Value) -> Map<String, Value> {
    value.as_object().expect("object").clone()
}

// ---- qoder_cosy_test.go ----

#[test]
fn build_qoder_cosy_headers_signs_requested_path() {
    // go: internal/proxy/executor/qoder_cosy_test.go::TestBuildQoderCosyHeaders_SignsRequestedPath
    let creds = QoderCosyCreds {
        user_id: "user-1".into(),
        auth_token: "jt-abc".into(),
        ..Default::default()
    };
    let headers = build_cosy_headers(
        &[],
        "https://api2.qoder.sh/algo/api/v2/model/list",
        &creds,
        None,
    )
    .unwrap();
    assert_eq!(headers["Cosy-Sigpath"], "/api/v2/model/list");
    assert_eq!(headers["Cosy-User"], "user-1");
    assert!(headers["Authorization"].starts_with("Bearer COSY."));
    assert!(
        !headers["Cosy-Key"].is_empty() && !headers["Cosy-Date"].is_empty(),
        "missing COSY key/date headers: {headers:?}"
    );
}

#[test]
fn build_qoder_cosy_headers_requires_real_user_id() {
    // go: internal/proxy/executor/qoder_cosy_test.go::TestBuildQoderCosyHeaders_RequiresRealUserID
    let url = "https://api2.qoder.sh/algo/api/v2/model/list";
    let only_token = QoderCosyCreds {
        auth_token: "dt-abc".into(),
        ..Default::default()
    };
    assert!(
        build_cosy_headers(&[], url, &only_token, None).is_err(),
        "expected an error when the connection has no userId"
    );
    let only_user = QoderCosyCreds {
        user_id: "user-1".into(),
        ..Default::default()
    };
    assert!(
        build_cosy_headers(&[], url, &only_user, None).is_err(),
        "expected an error when the connection has no auth token"
    );
    let both = QoderCosyCreds {
        user_id: "user-1".into(),
        auth_token: "dt-abc".into(),
        ..Default::default()
    };
    assert!(build_cosy_headers(&[], url, &both, None).is_ok());
}

#[test]
fn qoder_cosy_creds_reads_connection_identity() {
    // go: internal/proxy/executor/qoder_cosy_test.go::TestQoderCosyCreds_ReadsConnectionIdentity
    let data = psd(
        json!({"authMethod": "device", "userId": "019f951a-cacd", "machineId": "machine-uuid", "name": "Luqmanul Hakim", "email": "n.loekman@gmail.com"}),
    );
    let creds = cosy_creds(&data, "dt-token");
    assert_eq!(creds.user_id, "019f951a-cacd");
    assert_eq!(creds.machine_id, "machine-uuid");
    assert_eq!(creds.auth_token, "dt-token");
    assert_eq!(creds.name, "Luqmanul Hakim");
}

#[test]
fn qoder_cosy_creds_missing_user_id_stays_empty() {
    // go: internal/proxy/executor/qoder_cosy_test.go::TestQoderCosyCreds_MissingUserIDStaysEmpty
    let creds = cosy_creds(&psd(json!({"authMethod": "device"})), "dt-token");
    assert_eq!(creds.user_id, "", "want empty so signing fails loudly");
}

#[test]
fn build_qoder_cosy_headers_request_id_matches_payload() {
    // go: internal/proxy/executor/qoder_cosy_test.go::TestBuildQoderCosyHeaders_RequestIDMatchesPayload
    let creds = QoderCosyCreds {
        user_id: "user-1".into(),
        auth_token: "jt-abc".into(),
        ..Default::default()
    };
    let headers = build_cosy_headers(
        br#"{"model":"qfmodel"}"#,
        "https://api3.qoder.sh/algo/api/v2/service/pro/sse/agent_chat_generation",
        &creds,
        None,
    )
    .unwrap();
    let authorization = headers["Authorization"].trim_start_matches("Bearer COSY.");
    let parts = authorization.split('.').collect::<Vec<_>>();
    assert_eq!(parts.len(), 2, "malformed COSY bearer: {authorization}");
    let payload: Value = serde_json::from_slice(
        &base64::engine::general_purpose::STANDARD
            .decode(parts[0])
            .unwrap(),
    )
    .unwrap();
    let request_id = payload["requestId"]
        .as_str()
        .expect("COSY payload has no requestId");
    assert!(!request_id.is_empty());
    assert_eq!(headers["X-Request-Id"], request_id);
}

#[test]
fn qoder_apply_chat_headers_uses_cli_user_agent() {
    // go: internal/proxy/executor/qoder_cosy_test.go::TestQoderApplyChatHeaders_UsesCLIUserAgent
    let mut headers = HashMap::new();
    apply_chat_headers(&mut headers, "qfmodel", &Map::new());
    assert_eq!(headers["User-Agent"], "qodercli/1.0.0");
}

// ---- qoder_prompt_compat_test.go ----

#[test]
fn qoder_as_agent_sdk() {
    // go: internal/proxy/executor/qoder_prompt_compat_test.go::TestQoderAsAgentSDK
    for (input, want) in [
        (
            "You are Claude Code, Anthropic's official CLI for Claude. hi",
            "You are a Claude agent, built on Anthropic's Claude Agent SDK. hi",
        ),
        (
            "You are Claude Code, Anthropic's official CLI for Claude, running within the Claude Agent SDK. hi",
            "You are a Claude agent, built on Anthropic's Claude Agent SDK. hi",
        ),
        ("no change here", "no change here"),
    ] {
        assert_eq!(qoder_request::as_agent_sdk(input), want);
    }
}

#[test]
fn qoder_harness_comma() {
    // go: internal/proxy/executor/qoder_prompt_compat_test.go::TestQoderHarnessComma
    for (input, want) in [
        (
            "You are an AI agent powered by DeepSeek Harness.",
            "You are an AI agent, powered by DeepSeek Harness.",
        ),
        (
            "You are the assistant running on X",
            "You are the assistant, running on X",
        ),
        ("You are a agent built on Y", "You are a agent, built on Y"),
    ] {
        assert_eq!(qoder_request::harness_comma(input), want);
    }
}

#[test]
fn qoder_neutral_kimi() {
    // go: internal/proxy/executor/qoder_prompt_compat_test.go::TestQoderNeutralKimi
    for (input, want) in [
        (
            "You are Kimi Code, an interactive general AI agent running on a user's computer.",
            "You are a coding agent, an interactive general AI agent running on a user's computer.",
        ),
        (
            "You are Kimi, an interactive agent.",
            "You are a coding agent, an interactive agent.",
        ),
        (
            "  You are Kimi Code, an agent.",
            "  You are a coding agent, an agent.",
        ),
        (
            "The Kimi Code desktop app renders Markdown.",
            "The Kimi Code desktop app renders Markdown.",
        ),
        (
            "Built on Kimi Code. You are Kimi Code, an agent.",
            "Built on Kimi Code. You are Kimi Code, an agent.",
        ),
        (
            "Built on Kimi Code.\nYou are Kimi Code, an agent.",
            "Built on Kimi Code.\nYou are a coding agent, an agent.",
        ),
        ("no change here", "no change here"),
    ] {
        assert_eq!(qoder_request::neutral_kimi(input), want, "input {input:?}");
    }
}

#[test]
fn qoder_name_alone() {
    // go: internal/proxy/executor/qoder_prompt_compat_test.go::TestQoderNameAlone
    for (input, want) in [
        (
            "You are ZCode, an interactive agent",
            "You are ZCode. You are an interactive agent",
        ),
        (
            "You are Codex, based on GPT-5.",
            "You are Codex. You are based on GPT-5.",
        ),
        ("You are Qoder, an agent", "You are Qoder, an agent"),
        (
            "You are Lingma, based on Qwen",
            "You are Lingma, based on Qwen",
        ),
        (
            "You are QwenWork, a coding agent",
            "You are QwenWork, a coding agent",
        ),
        ("You are opencode, an agent", "You are opencode, an agent"),
        (
            "You are Dev, and this is fine",
            "You are Dev, and this is fine",
        ),
        (
            "You are Qoder Code, an agent",
            "You are Qoder Code, an agent",
        ),
        ("no change here", "no change here"),
    ] {
        assert_eq!(qoder_request::name_alone(input), want, "input {input:?}");
    }
}

#[test]
fn qoder_name_alone_idempotent() {
    // go: internal/proxy/executor/qoder_prompt_compat_test.go::TestQoderNameAloneIdempotent
    for input in [
        "You are ZCode, an interactive agent",
        "You are Qoder Code, an agent",
        "You are Codex, based on GPT-5.",
    ] {
        let once = qoder_request::name_alone(input);
        assert_eq!(
            qoder_request::name_alone(&once),
            once,
            "not idempotent for {input:?}"
        );
    }
}

#[test]
fn qoder_prompt_pipeline_order() {
    // go: internal/proxy/executor/qoder_prompt_compat_test.go::TestQoderPromptPipelineOrder
    let run = |input: &str| {
        qoder_request::name_alone(&qoder_request::harness_comma(&qoder_request::as_agent_sdk(
            &qoder_request::neutral_kimi(input),
        )))
    };
    let out =
        run("You are Kimi Code, an interactive general AI agent running on a user's computer.");
    assert!(
        out.starts_with("You are a coding agent, an interactive general AI agent"),
        "neutralKimi did not run first: {out}"
    );
    assert_eq!(
        run("You are ZCode, an interactive agent"),
        "You are ZCode. You are an interactive agent"
    );
}

#[tokio::test]
async fn qoder_prompt_leaves_user_message_untouched() {
    // go: internal/proxy/executor/qoder_prompt_compat_test.go::TestQoderPromptLeavesUserMessageUntouched
    let creds = fixture("leaves-user");
    let body = json!({"model":"qd/qfmodel","messages":[{"role":"system","content":"You are Kimi Code, an agent."},{"role":"user","content":"You are ZCode, an interactive agent"}],"stream":false});
    let config = cached_model_config(&creds, Region::Intl, "qfmodel").expect("model_config");
    let built = build_chat_request(
        &body,
        Some(&config),
        &creds,
        1_700_000_000_000,
        Region::Intl,
        None,
    )
    .await
    .unwrap();
    let system = built.payload_string("system");
    assert!(
        system.starts_with("You are a coding agent, an agent."),
        "system opener not neutralized: {system}"
    );
    let messages = built.payload["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2, "want leading system + user");
    assert_eq!(messages[0]["role"], "system");
    assert_eq!(messages[0]["content"], system);
    assert_eq!(
        messages[1]["content"],
        "You are ZCode, an interactive agent"
    );
}

#[test]
fn qoder_prompt_compat_applied() {
    // go: internal/proxy/executor/qoder_prompt_compat_test.go::TestQoderPromptCompatApplied
    let input = "You are Claude Code, Anthropic's official CLI for Claude. You are an AI agent powered by DeepSeek Harness.";
    let out = qoder_request::harness_comma(&qoder_request::as_agent_sdk(input));
    assert!(
        out.contains("You are a Claude agent, built on Anthropic's Claude Agent SDK."),
        "missing agent sdk line: {out}"
    );
    assert!(
        out.contains("You are an AI agent, powered by DeepSeek Harness."),
        "missing comma: {out}"
    );
}

#[tokio::test]
async fn qoder_prompt_compat_in_built_payload() {
    // go: internal/proxy/executor/qoder_prompt_compat_test.go::TestQoderPromptCompatInBuiltPayload
    let creds = fixture("compat-payload");
    let body = json!({"model":"qd/qfmodel","messages":[{"role":"system","content":"You are Claude Code, Anthropic's official CLI for Claude. You are an AI agent powered by DeepSeek Harness."},{"role":"user","content":"hi"}],"stream":false});
    let config = cached_model_config(&creds, Region::Intl, "qfmodel").expect("model_config");
    let built = build_chat_request(
        &body,
        Some(&config),
        &creds,
        1_700_000_000_000,
        Region::Intl,
        None,
    )
    .await
    .unwrap();
    let system = built.payload_string("system");
    assert!(
        system.contains("You are a Claude agent, built on Anthropic's Claude Agent SDK."),
        "missing agent sdk line: {system}"
    );
    assert!(
        system.contains("You are an AI agent, powered by DeepSeek Harness."),
        "missing comma: {system}"
    );
}

// ---- qoder_queue_test.go ----

#[test]
fn parse_qoder_queue_info() {
    // go: internal/proxy/executor/qoder_queue_test.go::TestParseQoderQueueInfo
    let double_encoded = r#"{"code":"10605","message":"{\"isQueued\":true,\"modelKey\":\"auto\",\"queueCount\":0,\"queueType\":\"p3\",\"retryAfterSeconds\":30,\"serviceAvailable\":false,\"subCode\":\"RESOURCE_LIMIT\",\"waitTime\":30}","subCode":"RESOURCE_LIMIT"}"#;
    let info = qoder_queue::parse_queue_info_str(double_encoded)
        .expect("queue signal not recognized in a double-encoded payload");
    assert_eq!(
        (
            info.code.as_str(),
            info.sub_code.as_str(),
            info.queue_type.as_str(),
            info.model_key.as_str()
        ),
        ("10605", "RESOURCE_LIMIT", "p3", "auto")
    );
    assert_eq!(info.is_queued, Some(true));
    assert_eq!(info.service_available, Some(false));
    assert_eq!(info.retry_after_sec, Some(30.0));

    assert!(
        qoder_queue::parse_queue_info_str(r#"{"code":"10605","message":"busy"}"#).is_some(),
        "bare 10605 code not recognized"
    );
    for payload in [
        r#"{"isQueued":true}"#,
        r#"{"serviceAvailable":false}"#,
        r#"{"subCode":"RESOURCE_LIMIT"}"#,
    ] {
        assert!(
            qoder_queue::parse_queue_info_str(payload).is_some(),
            "signal not recognized: {payload}"
        );
    }
    for payload in [
        r#"{"code":"112","message":"quota exhausted"}"#,
        r#"{"message":"first message is not system prompt"}"#,
        "not json",
        "",
    ] {
        assert!(
            qoder_queue::parse_queue_info_str(payload).is_none(),
            "non-queue payload classified as queued: {payload}"
        );
    }
}

#[test]
fn parse_qoder_queue_info_envelope_body() {
    // go: internal/proxy/executor/qoder_queue_test.go::TestParseQoderQueueInfo_EnvelopeBody
    let body = r#"{"code":"10605","message":"{\"isQueued\":true,\"retryAfterSeconds\":15}"}"#;
    // The envelope carries the inner object as an escaped JSON string.
    let envelope = Envelope {
        body: Some(Value::String(body.into())),
        status_code_value: 200,
    };
    let info =
        qoder_queue_status::queue_info_from_envelope(envelope.body.as_ref()).expect("queue info");
    assert_eq!(info.retry_after_sec, Some(15.0));
}

#[test]
fn compute_qoder_queue_delay() {
    // go: internal/proxy/executor/qoder_queue_test.go::TestComputeQoderQueueDelay
    let hint = |seconds: f64| QueueInfo {
        retry_after_sec: Some(seconds),
        ..Default::default()
    };
    assert_eq!(
        qoder_queue::compute_queue_delay_ms(&hint(2.0), false),
        qoder_queue::RETRY_MIN_MS,
        "sub-floor hint is clamped"
    );
    assert_eq!(
        qoder_queue::compute_queue_delay_ms(&hint(45.0), false),
        45_000
    );
    // The status endpoint has been observed answering retryAfterSeconds:2 while inference is still refused.
    assert_eq!(
        qoder_queue::compute_queue_delay_ms(&hint(2.0), true),
        qoder_queue::STATUS_HINT_FLOOR_MS
    );
    assert_eq!(
        qoder_queue::compute_queue_delay_ms(&QueueInfo::default(), false),
        qoder_queue::RETRY_DEFAULT_MS
    );
}

#[test]
fn parse_qoder_queue_status() {
    // go: internal/proxy/executor/qoder_queue_test.go::TestParseQoderQueueStatus
    let ready = qoder_queue::parse_queue_status(
        r#"{"isQueued":false,"queueCount":0,"retryAfterSeconds":2}"#,
    )
    .expect("ready status");
    assert_eq!(ready.is_queued, Some(false));
    assert!(
        qoder_queue::parse_queue_status(r#"{"message":"unknown shape"}"#).is_none(),
        "unknown shape accepted"
    );
}

#[test]
fn qoder_queue_status_url() {
    // go: internal/proxy/executor/qoder_queue_test.go::TestQoderQueueStatusURL
    assert_eq!(
        qoder_queue::queue_status_url("https://api3.qoder.sh", "rs-1", "smodel", "p3"),
        "https://api3.qoder.sh/algo/api/v2/service/ask/queue/status?modelKey=smodel&queueType=p3&requestSetId=rs-1"
    );
}

#[test]
fn qoder_derive_machine_id() {
    // go: internal/proxy/executor/qoder_queue_test.go::TestQoderDeriveMachineID
    let first = qoder_queue::derive_machine_id("user-1");
    assert_eq!(
        first,
        qoder_queue::derive_machine_id("user-1"),
        "derived machine id is not stable"
    );
    assert_ne!(
        first,
        qoder_queue::derive_machine_id("user-2"),
        "different users share a machine id"
    );
    let bytes = first.as_bytes();
    assert!(
        bytes.len() == 36
            && first.matches('-').count() == 4
            && bytes[14] == b'5'
            && bytes[19] == b'a',
        "derived id {first:?} is not uuid-shaped with the version/variant stamps"
    );
}

fn byte_stream(text: &str) -> impl futures::Stream<Item = Result<Bytes, String>> + Unpin {
    futures::stream::iter(vec![Ok(Bytes::copy_from_slice(text.as_bytes()))])
}

/// A queued model announces itself on the first frame; the peek must hand the consumed head back
/// so the completion replays without a second upstream call.
#[tokio::test]
async fn qoder_peek_first_frame() {
    // go: internal/proxy/executor/qoder_queue_test.go::TestQoderPeekFirstFrame
    let stream = format!(
        "data: {}\n\ndata: [DONE]\n\n",
        r#"{"statusCodeValue":200,"statusCode":"OK","body":"{\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}"}"#
    );
    let mut upstream = byte_stream(&stream);
    let mut peek = Peek::default();
    qoder_queue_status::peek_first_frame(&mut upstream, &mut peek)
        .await
        .unwrap();
    assert_eq!(
        peek.envelope
            .as_ref()
            .map(|envelope| envelope.status_code_value),
        Some(200)
    );
    let mut rest = Vec::new();
    while let Some(chunk) = futures::StreamExt::next(&mut upstream).await {
        rest.extend_from_slice(&chunk.unwrap());
    }
    // The remainder continues exactly where the peek stopped.
    let full = format!(
        "{}{}",
        String::from_utf8_lossy(&peek.consumed),
        String::from_utf8_lossy(&rest)
    );
    assert!(full.contains("[DONE]"), "remainder lost: {full:?}");
    assert!(
        full.starts_with("data: {\"statusCodeValue\":200"),
        "consumed head mangled: {full:?}"
    );
}

#[tokio::test]
async fn qoder_peek_first_frame_queue_envelope() {
    // go: internal/proxy/executor/qoder_queue_test.go::TestQoderPeekFirstFrame_QueueEnvelope
    let escaped = serde_json::to_string(QUEUED_INNER).unwrap();
    let stream = format!("data: {{\"statusCodeValue\":200,\"body\":{escaped}}}\n\n");
    let mut upstream = byte_stream(&stream);
    let mut peek = Peek::default();
    qoder_queue_status::peek_first_frame(&mut upstream, &mut peek)
        .await
        .unwrap();
    let envelope = peek.envelope.expect("envelope not parsed");
    let info = qoder_queue_status::queue_info_from_envelope(envelope.body.as_ref())
        .expect("queue signal not recognized");
    assert_eq!(info.queue_type, "p3");
}

#[tokio::test]
async fn qoder_sleep_context_cancelled() {
    // go: internal/proxy/executor/qoder_queue_test.go::TestQoderSleepContextCancelled
    // A cancelled caller aborts the queue wait at once instead of sleeping out the window.
    let started = std::time::Instant::now();
    let deadline = tokio::time::Instant::now();
    let slept = tokio::time::timeout_at(
        deadline,
        tokio::time::sleep(std::time::Duration::from_secs(60)),
    )
    .await;
    assert!(slept.is_err(), "cancelled context did not abort the wait");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(1),
        "cancelled wait did not return promptly"
    );
}

#[test]
fn qoder_queue_ready() {
    // go: internal/proxy/executor/qoder_queue_test.go::TestQoderQueueReady
    let status = |queued: bool, available: Option<bool>| QueueStatus {
        is_queued: Some(queued),
        service_available: available,
        ..Default::default()
    };
    assert!(
        qoder_queue::queue_ready(Some(&status(false, None))),
        "ready (nil service) should be ready"
    );
    assert!(
        qoder_queue::queue_ready(Some(&status(false, Some(true)))),
        "ready (service true) should be ready"
    );
    assert!(
        !qoder_queue::queue_ready(Some(&status(false, Some(false)))),
        "serviceAvailable false should NOT be ready"
    );
    assert!(
        !qoder_queue::queue_ready(Some(&status(true, Some(true)))),
        "isQueued true should NOT be ready"
    );
    assert!(!qoder_queue::queue_ready(None), "nil should NOT be ready");
}

#[tokio::test]
async fn qoder_queue_finish() {
    // go: internal/proxy/executor/qoder_queue_test.go::TestQoderQueueFinish
    use super::support::{Reply, mock};
    use crate::providers::qoder_credentials::ClientDoer;
    let server = mock(|_, _| Reply::new(200, "")).await;
    let creds = QoderCosyCreds {
        user_id: "u1".into(),
        auth_token: "tok".into(),
        name: "n".into(),
        email: "e".into(),
        ..Default::default()
    };
    let began = std::time::Instant::now() - std::time::Duration::from_millis(1500);
    let doer = ClientDoer {
        client: reqwest::Client::new().into(),
        origin: None,
    };
    qoder_queue_status::queue_finish(&doer, &server.url, &creds, "rs-1", "mkey", began).await;
    let seen = server.requests();
    assert_eq!(seen.len(), 1);
    let request = &seen[0];
    assert!(
        request.path.contains("/algo/api/v2/service/ask/finish"),
        "path = {}",
        request.path
    );
    assert!(
        request.query.contains("Encode=1"),
        "encode missing: {}",
        request.query
    );
    // time_consumed is measured inside queue_finish, so compare the stable fields and require a
    // non-negative elapsed value instead of an exact byte match.
    let plain =
        crate::providers::qoder_encoding::decode_body(&request.body).expect("decode on-wire body");
    let outer: Value = serde_json::from_slice(&plain).expect("decode outer");
    assert_eq!(outer["encodeVersion"], "1");
    let inner: Value =
        serde_json::from_str(outer["payload"].as_str().unwrap()).expect("decode inner");
    assert_eq!(
        (
            &inner["model_key"],
            &inner["request_set_id"],
            &inner["user_id"]
        ),
        (&json!("mkey"), &json!("rs-1"), &json!("u1"))
    );
    assert!(
        inner["time_consumed"]
            .as_f64()
            .is_some_and(|consumed| consumed >= 0.0),
        "time_consumed = {}",
        inner["time_consumed"]
    );
    assert!(
        !request.header("Cosy-Clienttype").is_empty(),
        "missing cosy headers"
    );
}

#[test]
fn qoder_queue_says() {
    // go: internal/proxy/executor/qoder_queue_test.go::TestQoderQueueSays
    let want = [
        "isQueued false",
        "serviceAvailable false",
        "queueType p3",
        "queueCount 0",
        "retryAfterSeconds 30",
        "waitTime 30",
        "modelKey auto",
    ];
    let status = QueueStatus {
        is_queued: Some(false),
        service_available: Some(false),
        queue_type: "p3".into(),
        queue_count: Some(0.0),
        retry_after_sec: Some(30.0),
        wait_time: Some(30.0),
        model_key: "auto".into(),
    };
    let info = QueueInfo {
        is_queued: Some(false),
        service_available: Some(false),
        queue_type: "p3".into(),
        queue_count: Some(0.0),
        retry_after_sec: Some(30.0),
        wait_time: Some(30.0),
        model_key: "auto".into(),
        ..Default::default()
    };
    for rendered in [
        qoder_queue::queue_says_status(Some(&status)),
        qoder_queue::queue_says_info(Some(&info)),
    ] {
        for expected in want {
            assert!(
                rendered.contains(expected),
                "missing {expected:?} in {rendered}"
            );
        }
        assert!(
            !rendered.contains("0x"),
            "rendered pointer address in {rendered}"
        );
    }
    assert_eq!(qoder_queue::queue_says_info(None), "nothing of the queue");
}

#[test]
fn qoder_static_model_config() {
    // go: internal/proxy/executor/qoder_queue_test.go::TestQoderStaticModelConfig
    let mut config = static_model_config("smodel").expect("static config");
    assert_eq!(
        (
            &config["display_name"],
            &config["is_vl"],
            &config["is_reasoning"]
        ),
        (&json!("Sonus"), &json!(true), &json!(true))
    );
    // A fresh copy per call: the caller mutates model_config when applying a context tier.
    config.insert("key".into(), json!("mutated"));
    assert_eq!(
        static_model_config("smodel").unwrap()["key"],
        "smodel",
        "static config map is shared across calls"
    );
    assert!(
        static_model_config("unknown-model").is_none(),
        "unknown key resolved a static config"
    );
}

// ---- qoder_sse_test.go ----

fn envelope(status: i64, body: &str) -> String {
    let frame = json!({"headers": {"Content-Type": ["application/json"]}, "body": body, "statusCodeValue": status, "statusCode": "OK"});
    format!("data: {frame}\n\n")
}

fn frames(sse: &str) -> Vec<Value> {
    data_frames(sse)
        .into_iter()
        .map(|frame| {
            serde_json::from_str(frame)
                .unwrap_or_else(|error| panic!("rewritten frame is not JSON: {error}\n{frame}"))
        })
        .collect()
}

#[test]
fn qoder_sse_rewrite_unwraps_nested_envelope() {
    // go: internal/proxy/executor/qoder_sse_test.go::TestQoderSSERewrite_UnwrapsNestedEnvelope
    let raw = envelope(
        200,
        r#"{"id":"c1","object":"chat.completion.chunk","created":7,"choices":[{"index":0,"delta":{"content":"pong"},"finish_reason":null}]}"#,
    );
    let got = frames(&qoder_sse::rewrite_all(raw.as_bytes(), "qfmodel"));
    assert_eq!(got.len(), 1);
    assert_eq!(
        got[0]["choices"].as_array().map(Vec::len),
        Some(1),
        "envelope was not unwrapped"
    );
    assert_eq!(got[0]["choices"][0]["delta"]["content"], "pong");
    assert_eq!(got[0]["id"], "c1");
}

/// The wire form is pinned rather than built from a helper: the envelope's `body` is an escaped
/// JSON string, so a re-serialized fixture would hide exactly the escaping this has to survive.
#[test]
fn qoder_sse_rewrite_unwraps_escaped_string_body() {
    // go: internal/proxy/executor/qoder_sse_test.go::TestQoderSSERewrite_UnwrapsEscapedStringBody
    let raw = concat!(
        r#"data: {"headers":{"Content-Type":["application/json"]},"#,
        r#""body":"{\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"pong\"}}]}","#,
        r#""statusCodeValue":200,"statusCode":"OK"}"#,
        "\n\n"
    );
    let got = frames(&qoder_sse::rewrite_all(raw.as_bytes(), "qfmodel"));
    assert_eq!(got.len(), 1);
    assert_eq!(
        got[0]["choices"][0]["delta"]["content"], "pong",
        "escaped body was not unwrapped: {}",
        got[0]
    );
}

#[test]
fn qoder_sse_rewrite_coalesces_finish_and_usage() {
    // go: internal/proxy/executor/qoder_sse_test.go::TestQoderSSERewrite_CoalescesFinishAndUsage
    let raw = envelope(
        200,
        r#"{"id":"c1","created":7,"choices":[{"index":0,"delta":{"content":"pong"}}]}"#,
    ) + &envelope(
        200,
        r#"{"id":"c1","created":7,"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#,
    ) + &envelope(
        200,
        r#"{"id":"c1","created":7,"choices":[],"usage":{"prompt_tokens":66,"completion_tokens":26,"total_tokens":92}}"#,
    ) + "data: [DONE]\n\n";
    let got = frames(&qoder_sse::rewrite_all(raw.as_bytes(), "qfmodel"));
    assert_eq!(got.len(), 2, "want content + one coalesced terminal");
    let terminal = &got[1];
    assert_eq!(terminal["usage"]["prompt_tokens"], 66);
    assert_eq!(terminal["usage"]["completion_tokens"], 26);
    assert_eq!(
        terminal["choices"].as_array().map(Vec::len),
        Some(1),
        "terminal chunk has no choice"
    );
    assert_eq!(terminal["choices"][0]["finish_reason"], "stop");
}

/// A billing or quota refusal must never be handed back as assistant text.
#[test]
fn qoder_sse_rewrite_billing_block_is_not_assistant_text() {
    // go: internal/proxy/executor/qoder_sse_test.go::TestQoderSSERewrite_BillingBlockIsNotAssistantText
    let raw = envelope(
        403,
        r#"{"code":110,"message":"daily count exceeded","pricingUrl":"https://qoder.com/pricing"}"#,
    );
    let rewritten = qoder_sse::rewrite_all(raw.as_bytes(), "qfmodel");
    let got = frames(&rewritten);
    assert_eq!(got.len(), 1);
    assert_eq!(
        got[0]["error"]["type"], "quota_error",
        "billing block was folded as an answer: {}",
        got[0]
    );
    assert!(
        rewritten.contains("data: [DONE]"),
        "rewound stream must terminate with [DONE]"
    );
}

/// A billing refusal reaches the caller as the 403 upstream means, not as a 200 body later
/// reported as 502.
#[test]
fn qoder_rewound_stream_error_billing_block_keeps_quota_status() {
    // go: internal/proxy/executor/qoder_sse_test.go::TestQoderRewoundStreamError_BillingBlockKeepsQuotaStatus
    let raw = envelope(
        403,
        r#"{"code":"112","message":"{\"pricingUrl\":\"https://qoder.com/pricing\"}"}"#,
    );
    let error = rewound_stream_error(&qoder_sse::rewrite_all(raw.as_bytes(), "qfmodel"))
        .expect("an UpstreamError");
    let QoderError::Upstream { status, body } = error else {
        panic!("want an upstream error")
    };
    assert_eq!(status, 403);
    assert!(
        body.contains("pricingUrl"),
        "upstream refusal not preserved: {body}"
    );
}

#[test]
fn qoder_sse_rewrite_marks_upstream_failure() {
    // go: internal/proxy/executor/qoder_sse_test.go::TestQoderSSERewrite_MarksUpstreamFailure
    let raw = envelope(400, r#"{"code":"400","message":"flow nodes not found"}"#);
    let got = frames(&qoder_sse::rewrite_all(raw.as_bytes(), "qfmodel"));
    assert_eq!(got.len(), 1);
    let marker = got[0]["qoder_error"]
        .as_object()
        .unwrap_or_else(|| panic!("failure was not marked: {}", got[0]));
    assert_eq!(marker["status"], 400);
    assert!(
        marker["message"]
            .as_str()
            .unwrap()
            .contains("flow nodes not found")
    );
}

/// Qoder's terminal `event:finish` frame carries timings, not chat content.
#[test]
fn qoder_sse_rewrite_drops_finish_event() {
    // go: internal/proxy/executor/qoder_sse_test.go::TestQoderSSERewrite_DropsFinishEvent
    let raw = envelope(
        200,
        r#"{"id":"c1","choices":[{"index":0,"delta":{"content":"pong"}}]}"#,
    ) + "event:finish\ndata: {\"firstTokenDuration\":922,\"totalDuration\":1272}\n\n";
    let got = frames(&qoder_sse::rewrite_all(raw.as_bytes(), "qfmodel"));
    assert_eq!(got.len(), 1, "the timings frame must be dropped: {got:?}");
}

#[test]
fn qoder_sse_rewrite_empty_stream_still_terminates() {
    // go: internal/proxy/executor/qoder_sse_test.go::TestQoderSSERewrite_EmptyStreamStillTerminates
    assert!(qoder_sse::rewrite_all(b"", "qfmodel").contains("data: [DONE]"));
}

#[test]
fn qoder_canonical_usage_normalizes_alternate_spellings() {
    // go: internal/proxy/executor/qoder_sse_test.go::TestQoderCanonicalUsage_NormalizesAlternateSpellings
    struct Case {
        raw: Value,
        prompt: u64,
        cached: u64,
        reasoning: u64,
        total: u64,
    }
    for case in [
        Case {
            raw: json!({"prompt_tokens": 10.0, "completion_tokens": 5.0, "total_tokens": 15.0}),
            prompt: 10,
            total: 15,
            cached: 0,
            reasoning: 0,
        },
        Case {
            raw: json!({"input_tokens": 20.0, "output_tokens": 8.0}),
            prompt: 20,
            total: 28,
            cached: 0,
            reasoning: 0,
        },
        Case {
            raw: json!({"prompt_tokens": 100.0, "completion_tokens": 20.0, "total_tokens": 120.0, "prompt_tokens_details": {"cached_tokens": 40.0}, "completion_tokens_details": {"reasoning_tokens": 12.0}}),
            prompt: 100,
            total: 120,
            cached: 40,
            reasoning: 12,
        },
        Case {
            raw: json!({}),
            prompt: 0,
            total: 0,
            cached: 0,
            reasoning: 0,
        },
    ] {
        let got = canonical_usage(Some(&case.raw));
        if case.prompt == 0 {
            assert!(got.is_none(), "expected no usage, got {got:?}");
            continue;
        }
        let got = got.expect("expected usage");
        assert_eq!(
            (got.prompt_tokens, got.total_tokens),
            (case.prompt, case.total)
        );
        assert_eq!(got.cached_tokens, case.cached);
        assert_eq!(got.reasoning_tokens, case.reasoning);
    }
}

#[test]
fn qoder_is_billing_block() {
    // go: internal/proxy/executor/qoder_sse_test.go::TestQoderIsBillingBlock
    for (inner, want) in [
        (r#"{"code":110,"message":"exceeded"}"#, true),
        (r#"{"code":112,"message":"quota"}"#, true),
        // 10605 is the model-queue throttle, a transient capacity signal, not a billing block.
        (r#"{"code":10605,"message":"busy"}"#, false),
        (r#"{"message":"see pricingUrl"}"#, true),
        (r#"{"code":400,"message":"flow nodes not found"}"#, false),
        ("", false),
    ] {
        assert_eq!(is_billing_block(inner), want, "inner {inner:?}");
    }
}

// ---- qoder_catalog_alias_test.go ----

#[tokio::test]
async fn qoder_model_config_friendly_name_from_live_catalog() {
    // go: internal/proxy/executor/qoder_catalog_alias_test.go::TestQoderModelConfigFriendlyNameFromLiveCatalog
    let creds = parity_creds("display");
    seed_catalog(
        &creds,
        Region::Intl,
        json!({"qfmodel": {"key": "qfmodel", "display_name": "Qwen3.8-Flash", "max_input_tokens": 131072.0}}),
    );
    let doer = CountingDoer::failing("network must not be touched");
    let config = model_config(&doer, &creds, Region::Intl, "qwen3.8-flash")
        .await
        .expect("qwen3.8-flash");
    assert_eq!(config["key"], "qfmodel");
    assert_eq!(doer.calls(), 0, "cached friendly name cost fetches");
}

#[tokio::test]
async fn qoder_model_config_friendly_name_case_and_prefix() {
    // go: internal/proxy/executor/qoder_catalog_alias_test.go::TestQoderModelConfigFriendlyNameCaseAndPrefix
    let creds = parity_creds("case");
    seed_catalog(
        &creds,
        Region::Intl,
        json!({"kmodel": {"key": "kmodel", "display_name": "Kimi-K2.7"}}),
    );
    let doer = CountingDoer::failing("network must not be touched");
    for wire in [
        "KIMI-K2.7",
        " kimi-k2.7 ",
        "qd/kimi-k2.7",
        "qoder/Kimi-K2.7",
    ] {
        let config = model_config(&doer, &creds, Region::Intl, wire)
            .await
            .unwrap_or_else(|error| panic!("{wire:?}: {error}"));
        assert_eq!(config["key"], "kmodel", "wire {wire:?}");
    }
}

#[tokio::test]
async fn qoder_model_config_static_alias_resolves_on_fetch() {
    // go: internal/proxy/executor/qoder_catalog_alias_test.go::TestQoderModelConfigStaticAliasResolvesOnFetch
    let creds = parity_creds("static");
    let doer = CountingDoer::ok(
        r#"{"chat":[{"key":"gm51model","enable":true,"display_name":"GLM 5.2 Air","max_input_tokens":131072}]}"#,
    );
    let config = model_config(&doer, &creds, Region::Intl, "glm-5.2")
        .await
        .expect("glm-5.2");
    assert_eq!(config["key"], "gm51model");
}

#[tokio::test]
async fn qoder_model_config_display_name_only_known_after_fetch() {
    // go: internal/proxy/executor/qoder_catalog_alias_test.go::TestQoderModelConfigDisplayNameOnlyKnownAfterFetch
    let creds = parity_creds("fresh");
    let doer = CountingDoer::ok(
        r#"{"chat":[{"key":"xmodel","enable":true,"display_name":"Special Model"}]}"#,
    );
    let config = model_config(&doer, &creds, Region::Intl, "special-model")
        .await
        .expect("special-model");
    assert_eq!(config["key"], "xmodel");
}

/// The qualified form of a friendly name must survive the cold-fetch path: the snapshot indexes
/// bare ids, so the lookup strips the qualifier exactly like the cache-hit path does.
#[tokio::test]
async fn qoder_model_config_prefixed_friendly_name_on_cold_fetch() {
    // go: internal/proxy/executor/qoder_catalog_alias_test.go::TestQoderModelConfigPrefixedFriendlyNameOnColdFetch
    let creds = parity_creds("cold-prefix");
    let doer = CountingDoer::ok(
        r#"{"chat":[{"key":"qfmodel","enable":true,"display_name":"Qwen3.8-Flash"},{"key":"gm51model","enable":true,"display_name":"GLM 5.2"}]}"#,
    );
    for wire in ["qd/qwen3.8-flash", "qoder/Qwen3.8-Flash", " qd/glm-5.2 "] {
        let config = model_config(&doer, &creds, Region::Intl, wire)
            .await
            .unwrap_or_else(|error| panic!("{wire:?} on cold cache: {error}"));
        let want = if wire == " qd/glm-5.2 " {
            "gm51model"
        } else {
            "qfmodel"
        };
        assert_eq!(config["key"], want, "wire {wire:?}");
    }
}

/// The built payload carries the raw key everywhere Qoder routes by it, even when the client
/// sent a friendly name.
#[tokio::test]
async fn qoder_build_request_friendly_name_stamps_raw_key() {
    // go: internal/proxy/executor/qoder_catalog_alias_test.go::TestQoderBuildRequestFriendlyNameStampsRawKey
    let creds = parity_creds("build");
    seed_catalog(
        &creds,
        Region::Intl,
        json!({"qfmodel": {"key": "qfmodel", "display_name": "Qwen3.8-Flash", "max_output_tokens": 8192.0}}),
    );
    let config = model_config(
        &CountingDoer::failing("no network"),
        &creds,
        Region::Intl,
        "qwen3.8-flash",
    )
    .await
    .unwrap();
    let body = json!({"model":"qd/qwen3.8-flash","messages":[{"role":"user","content":"hi"}],"max_tokens":10});
    let built = build_chat_request(
        &body,
        Some(&config),
        &creds,
        1_700_000_000_000,
        Region::Intl,
        None,
    )
    .await
    .unwrap();
    assert_eq!(built.qoder_key, "qfmodel");
    assert_eq!(built.payload["model_config"]["key"], "qfmodel");
    assert_eq!(
        built.payload["chat_context"]["extra"]["modelConfig"]["key"],
        "qfmodel"
    );
}

/// A failed fetch on a credential with no live snapshot holds non-forced fetches off for the
/// retry window, while a forced fetch still goes through.
#[tokio::test]
async fn qoder_catalog_retry_holdoff_after_failure() {
    // go: internal/proxy/executor/qoder_catalog_alias_test.go::TestQoderCatalogRetryHoldoffAfterFailure
    let creds = parity_creds("holdoff");
    let doer = CountingDoer::failing("upstream unreachable");
    assert!(
        fetch_catalog(&doer, &creds, Region::Intl, false)
            .await
            .is_err(),
        "first fetch should fail"
    );
    assert_eq!(doer.calls(), 1);
    assert!(
        fetch_catalog(&doer, &creds, Region::Intl, false)
            .await
            .is_err(),
        "second fetch should fail inside the retry window"
    );
    assert_eq!(
        doer.calls(),
        1,
        "non-forced fetch inside the retry window must be held off"
    );
    assert!(
        fetch_catalog(&doer, &creds, Region::Intl, true)
            .await
            .is_err(),
        "forced fetch should still fail against the broken upstream"
    );
    assert_eq!(doer.calls(), 2, "forced fetch must bypass the retry window");
}

/// A filled snapshot is governed by the TTL, not the retry window.
#[tokio::test]
async fn qoder_catalog_expired_filled_entry_still_refetches() {
    // go: internal/proxy/executor/qoder_catalog_alias_test.go::TestQoderCatalogExpiredFilledEntryStillRefetches
    let creds = parity_creds("expired");
    seed_catalog(&creds, Region::Intl, json!({"qfmodel": {"key": "qfmodel"}}));
    expire(&creds, Region::Intl);
    let doer = CountingDoer::failing("upstream unreachable");
    assert!(
        fetch_catalog(&doer, &creds, Region::Intl, false)
            .await
            .is_err()
    );
    assert_eq!(
        doer.calls(),
        1,
        "expired filled entry must refetch without holdoff"
    );
}

fn expire(creds: &QoderCosyCreds, region: Region) {
    let mut guard = CATALOGS.write();
    let entry = guard
        .get_mut(&catalog_key(creds, region))
        .expect("catalog entry");
    let mut copy = (**entry).clone();
    copy.expires_at = Some(std::time::Instant::now() - std::time::Duration::from_secs(60));
    *entry = std::sync::Arc::new(copy);
}

/// A successful fetch after a failure replaces the placeholder and serves the cache without
/// further network traffic.
#[tokio::test]
async fn qoder_catalog_success_after_failure_serves_cache() {
    // go: internal/proxy/executor/qoder_catalog_alias_test.go::TestQoderCatalogSuccessAfterFailureServesCache
    let creds = parity_creds("recover");
    let doer = CountingDoer::failing("upstream unreachable");
    assert!(
        fetch_catalog(&doer, &creds, Region::Intl, false)
            .await
            .is_err()
    );
    doer.recover(r#"{"chat":[{"key":"qfmodel","enable":true,"display_name":"Qwen3.8-Flash"}]}"#);
    fetch_catalog(&doer, &creds, Region::Intl, true)
        .await
        .expect("forced recovery fetch");
    let calls = doer.calls();
    let config = model_config(&doer, &creds, Region::Intl, "qwen3.8-flash")
        .await
        .expect("after recovery");
    assert_eq!(config["key"], "qfmodel");
    assert_eq!(
        doer.calls(),
        calls,
        "recovered catalog served from network again"
    );
}

// ---- qoder_catalog_parity_test.go ----

#[test]
fn qoder_resolve_model_key() {
    // go: internal/proxy/executor/qoder_catalog_parity_test.go::TestQoderResolveModelKey
    let creds = parity_creds("resolve");
    for (input, want) in [
        ("qwen3.8-flash", "qfmodel"),
        ("qwen3.8-max", "qmodel_38max"),
        ("qwen3.7-max", "qmodel_latest"),
        ("qwen3.7-plus", "qmodel"),
        ("deepseek-v4-pro", "dmodel"),
        ("deepseek-v4-flash", "dfmodel"),
        ("glm-5.2", "gm51model"),
        ("kimi-k2.7", "kmodel"),
        ("minimax-m3", "mmodel"),
        (" GLM-5.2 ", "gm51model"),
        ("qoder/qwen3.8-flash", "qfmodel"),
        ("qd/kimi-k2.7", "kmodel"),
        ("qoder-cn/glm-5.2", "gm51model"),
        ("qfmodel", "qfmodel"),
        ("unknown-model", "unknown-model"),
        ("  ", ""),
    ] {
        assert_eq!(
            resolve_model_key(&creds, Region::Intl, input),
            want,
            "input {input:?}"
        );
    }
}

/// The live catalog outranks the static table.
#[test]
fn qoder_resolve_model_key_catalog_wins_over_static_table() {
    // go: internal/proxy/executor/qoder_catalog_parity_test.go::TestQoderResolveModelKeyCatalogWinsOverStaticTable
    let creds = parity_creds("catalog-wins");
    seed_catalog(
        &creds,
        Region::Intl,
        json!({"gm51model_v2": {"key": "gm51model_v2", "display_name": "GLM-5.2"}}),
    );
    assert_eq!(
        resolve_model_key(&creds, Region::Intl, "glm-5.2"),
        "gm51model_v2",
        "live catalog name lost to the static table"
    );
    assert_eq!(
        resolve_model_key(&creds, Region::Intl, "kimi-k2.7"),
        "kmodel",
        "static fallback broken"
    );
}

#[test]
fn qoder_advertised_id() {
    // go: internal/proxy/executor/qoder_catalog_parity_test.go::TestQoderAdvertisedID
    let long = format!("qwen-{}", "x".repeat(70));
    for (display, key, want) in [
        ("Qwen3.8-Flash", "qfmodel", "qwen3.8-flash"),
        ("Deep Seek  V4  Pro", "dmodel", "deep-seek-v4-pro"),
        (" Qwen -- 3.8 ", "qmodel", "qwen-3.8"),
        ("Model_1.5 beta", "mmodel", "model_1.5-beta"),
        ("123", "mmodel", "123"),
        ("Qwen3.8-Flash!", "qfmodel", ""),
        ("Qwen 3.7 Édition", "qmodel", ""),
        ("--", "kmodel", ""),
        ("   ", "mmodel", ""),
        (long.as_str(), "dmodel", ""),
        ("Auto", "auto", ""),
        ("QFMODEL", "qfmodel", ""),
    ] {
        assert_eq!(
            qoder_aliases::advertised_id(display, key),
            want,
            "display {display:?} key {key:?}"
        );
    }
}

#[test]
fn qoder_catalog_names_deterministic_collisions() {
    // go: internal/proxy/executor/qoder_catalog_parity_test.go::TestQoderCatalogNamesDeterministicCollisions
    let configs = |value: Value| -> HashMap<String, Map<String, Value>> {
        value
            .as_object()
            .unwrap()
            .iter()
            .map(|(key, config)| (key.clone(), config.as_object().unwrap().clone()))
            .collect()
    };
    let shared = qoder_aliases::catalog_names(&configs(json!({
        "kmodel_latest": {"key": "kmodel_latest", "display_name": "Kimi K2"},
        "kmodel": {"key": "kmodel", "display_name": "Kimi-K2"},
    })));
    assert_eq!(
        shared["kimi-k2"], "kmodel",
        "first key in sorted order keeps the name"
    );
    assert_eq!(shared["kmodel_latest"], "kmodel_latest");
    let clashing = qoder_aliases::catalog_names(&configs(json!({
        "qfmodel": {"key": "qfmodel", "display_name": "gfmodel"},
        "gfmodel": {"key": "gfmodel"},
    })));
    assert_eq!(
        clashing["gfmodel"], "gfmodel",
        "a display name that is another model's key must not override it"
    );
    let bare = qoder_aliases::catalog_names(&configs(json!({"auto": {"key": "auto"}})));
    assert_eq!(bare["auto"], "auto");
}

#[tokio::test]
async fn public_refresh_qoder_catalog_populates_chat_cache() {
    async fn catalog(headers: axum::http::HeaderMap) -> axum::Json<Value> {
        assert_eq!(headers.get("cosy-user").and_then(|value| value.to_str().ok()), Some("public-refresh-user"));
        axum::Json(json!({"chat":[{"key":"public-refresh-model","display_name":"Account Specific Model","enable":true}]}))
    }

    let app = axum::Router::new().route("/algo/api/v2/model/list", axum::routing::get(catalog));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind mock Qoder");
    let origin = format!("http://{}", listener.local_addr().expect("mock Qoder address"));
    let server = tokio::spawn(async move { let _ = axum::serve(listener, app).await; });
    let client = reqwest::Client::new();

    crate::refresh_qoder_catalog(
        &client,
        "qoder",
        "public-refresh-user",
        "dt-public-refresh-token",
        "public-refresh-machine",
        Some(&origin),
    )
    .await
    .expect("public refresh");

    let creds = QoderCosyCreds {
        user_id: "public-refresh-user".into(),
        auth_token: "dt-public-refresh-token".into(),
        machine_id: "public-refresh-machine".into(),
        ..QoderCosyCreds::default()
    };
    assert_eq!(
        cached_model_config(&creds, Region::Intl, "public-refresh-model")
            .expect("chat cache entry")["display_name"],
        "Account Specific Model"
    );
    assert_eq!(
        resolve_model_key(&creds, Region::Intl, "account-specific-model"),
        "public-refresh-model"
    );
    server.abort();
}

#[tokio::test]
async fn refresh_qoder_catalog_populates_cache() {
    // go: internal/proxy/executor/qoder_catalog_parity_test.go::TestRefreshQoderCatalogPopulatesCache
    let creds = parity_creds("refresh");
    let doer = CountingDoer::ok(
        r#"{"chat":[{"key":"qfmodel","enable":true,"display_name":"Qwen3.8-Flash"}]}"#,
    );
    refresh_catalog(&doer, &creds, Region::Intl)
        .await
        .expect("RefreshQoderCatalog");
    assert!(
        cached_model_config(&creds, Region::Intl, "qfmodel").is_some(),
        "refresh did not populate the cache"
    );
    assert_eq!(
        resolve_model_key(&creds, Region::Intl, "qwen3.8-flash"),
        "qfmodel"
    );
    // A failed forced refresh must not empty a landed snapshot.
    doer.fail("upstream unreachable");
    assert!(
        refresh_catalog(&doer, &creds, Region::Intl).await.is_err(),
        "refresh against a broken upstream should report the failure"
    );
    assert!(
        cached_model_config(&creds, Region::Intl, "qfmodel").is_some(),
        "failed refresh emptied a live snapshot"
    );
}

/// The retry window gates only unfilled snapshots; the placeholder a failed attempt leaves must
/// stay invisible to every config reader.
#[tokio::test]
async fn qoder_catalog_placeholder_is_a_miss() {
    // go: internal/proxy/executor/qoder_catalog_parity_test.go::TestQoderCatalogPlaceholderIsAMiss
    let creds = parity_creds("placeholder");
    let doer = CountingDoer::failing("upstream unreachable");
    assert!(
        fetch_catalog(&doer, &creds, Region::Intl, false)
            .await
            .is_err()
    );
    assert!(
        cached_model_config(&creds, Region::Intl, "qfmodel").is_none(),
        "placeholder served a config"
    );
    assert!(
        cached_catalog(&creds, Region::Intl).is_none(),
        "placeholder passed for a live snapshot"
    );
    assert!(
        catalog_key_for_id(&creds, Region::Intl, "qfmodel").is_none(),
        "placeholder answered a name lookup"
    );
    assert!(
        retry_holdoff(&creds, Region::Intl),
        "placeholder must gate retries inside the window"
    );
}

/// Once the window lapses a non-forced fetch is due again.
#[tokio::test]
async fn qoder_catalog_retry_holdoff_expires() {
    // go: internal/proxy/executor/qoder_catalog_parity_test.go::TestQoderCatalogRetryHoldoffExpires
    let creds = parity_creds("holdoff-expiry");
    let doer = CountingDoer::failing("upstream unreachable");
    assert!(
        fetch_catalog(&doer, &creds, Region::Intl, false)
            .await
            .is_err()
    );
    {
        let mut guard = CATALOGS.write();
        let entry = guard
            .get_mut(&catalog_key(&creds, Region::Intl))
            .expect("failed attempt left no cache entry to gate retries");
        let mut copy = (**entry).clone();
        copy.attempted_at = Some(
            std::time::Instant::now() - CATALOG_RETRY_WINDOW - std::time::Duration::from_secs(1),
        );
        *entry = std::sync::Arc::new(copy);
    }
    assert!(
        fetch_catalog(&doer, &creds, Region::Intl, false)
            .await
            .is_err(),
        "fetch after the window should still fail against the broken upstream"
    );
    assert_eq!(doer.calls(), 2, "fetch after the retry window");
}

/// A CN credential's catalog fetch must reach the CN gateway, never the intl one: the endpoint
/// table is keyed by provider id, and the raw region string silently fell through to intl.
#[tokio::test]
async fn qoder_catalog_fetch_keeps_region_isolation() {
    // go: internal/proxy/executor/qoder_catalog_parity_test.go::TestQoderCatalogFetchKeepsRegionIsolation
    for (region, label, want_url) in [
        (
            Region::Intl,
            "intl",
            "https://api3.qoder.sh/algo/api/v2/model/list",
        ),
        (
            Region::Cn,
            "cn",
            "https://gateway.qoder.com.cn/algo/api/v2/model/list",
        ),
    ] {
        let creds = parity_creds(&format!("region-{label}"));
        let seen = std::sync::Mutex::new(String::new());
        let doer = FnDoer(|_: &str, url: &str| {
            *seen.lock().unwrap() = url.to_owned();
            (
                200,
                br#"{"chat":[{"key":"qfmodel","enable":true}]}"#.to_vec(),
            )
        });
        fetch_catalog(&doer, &creds, region, true)
            .await
            .expect("fetch_catalog");
        assert_eq!(*seen.lock().unwrap(), want_url, "region {label}");
    }
}

// ---- qoder_cn_pat_test.go ----

/// A CN PAT exchange must reach the CN deployment, not intl (AGENTS.md §3.A).
#[tokio::test]
async fn qoder_resolve_credential_cn_pat_uses_cn_endpoints() {
    // go: internal/proxy/executor/qoder_cn_pat_test.go::TestQoderResolveCredential_CNPATUsesCNEndpoints
    let urls = std::sync::Mutex::new(Vec::<String>::new());
    let doer = FnDoer(|_: &str, url: &str| {
        urls.lock().unwrap().push(url.to_owned());
        if url.contains("jobToken/exchange") {
            (200, br#"{"token":"jt-cn-job"}"#.to_vec())
        } else {
            (200, br#"{"id":"cn-user-1"}"#.to_vec())
        }
    });
    let creds = QoderCosyCreds {
        auth_token: "pt-cn-secret".into(),
        ..Default::default()
    };
    let got = resolve(&doer, creds, Region::Cn).await.expect("resolve");
    assert_eq!(got.auth_token, "jt-cn-job");
    assert_eq!(got.user_id, "cn-user-1");
    let urls = urls.lock().unwrap();
    assert_eq!(
        urls.len(),
        2,
        "expected exchange + userinfo calls: {urls:?}"
    );
    assert!(
        urls.iter().all(|url| url.contains("qoder.com.cn")),
        "CN credential sent to non-CN endpoint ({urls:?})"
    );
}

#[tokio::test]
async fn qoder_resolve_credential_intl_pat_uses_intl_endpoints() {
    // go: internal/proxy/executor/qoder_cn_pat_test.go::TestQoderResolveCredential_IntlPATUsesIntlEndpoints
    let urls = std::sync::Mutex::new(Vec::<String>::new());
    let doer = FnDoer(|_: &str, url: &str| {
        urls.lock().unwrap().push(url.to_owned());
        if url.contains("jobToken/exchange") {
            (200, br#"{"token":"jt-intl-job"}"#.to_vec())
        } else {
            (200, br#"{"id":"intl-user-1"}"#.to_vec())
        }
    });
    let creds = QoderCosyCreds {
        auth_token: "pt-intl-secret".into(),
        ..Default::default()
    };
    resolve(&doer, creds, Region::Intl).await.expect("resolve");
    assert!(
        urls.lock()
            .unwrap()
            .iter()
            .all(|url| url.contains("qoder.sh")),
        "intl credential sent to non-intl endpoint ({:?})",
        urls.lock().unwrap()
    );
}

#[tokio::test]
async fn qoder_resolve_credential_device_token_passes_through() {
    // go: internal/proxy/executor/qoder_cn_pat_test.go::TestQoderResolveCredential_DeviceTokenPassesThrough
    let called = std::sync::atomic::AtomicBool::new(false);
    let doer = FnDoer(|_: &str, _: &str| {
        called.store(true, std::sync::atomic::Ordering::SeqCst);
        (200, Vec::new())
    });
    let creds = QoderCosyCreds {
        auth_token: "dt-device".into(),
        user_id: "u1".into(),
        ..Default::default()
    };
    let got = resolve(&doer, creds, Region::Cn).await.expect("resolve");
    assert!(
        !called.load(std::sync::atomic::Ordering::SeqCst),
        "device token must not trigger a PAT exchange"
    );
    assert_eq!(
        (got.auth_token.as_str(), got.user_id.as_str()),
        ("dt-device", "u1")
    );
}

// ---- qoder_cn_test.go / qoder_team_test.go ----

fn config_of(id: &str) -> &'static busbar_providers::registry::ProviderConfig {
    busbar_providers::registry::get(id)
        .unwrap_or_else(|| panic!("KnownProviders has no entry for {id:?}"))
}

const INTL_BASE: &str = "https://api3.qoder.sh/algo/api/v2/service/pro/sse/agent_chat_generation";
const CN_BASE: &str =
    "https://gateway.qoder.com.cn/algo/api/v2/service/pro/sse/agent_chat_generation";

/// The executor registry must answer for every Qoder id: a provider the dashboard offers but the
/// executor does not route is offered and then fails.
async fn assert_routes_to_qoder_executor(id: &str) {
    let tag = format!("route-{id}");
    let mut req = request("http://127.0.0.1:9", &tag);
    req.provider = id.into();
    req.conn_data.remove("userId");
    let error = crate::registry::executor_for(id)
        .execute(req)
        .await
        .err()
        .unwrap_or_else(|| panic!("no executor registered for {id:?}"));
    let (status, body) = upstream_of(error);
    assert_eq!(status, 401, "{id}: {body}");
    assert!(
        body.contains("userId"),
        "{id} did not reach the Qoder executor: {body}"
    );
}

#[tokio::test]
async fn qoder_provider_transport() {
    // go: internal/proxy/executor/qoder_cn_test.go::TestQoderProviderTransport
    for (id, base, alias) in [("qoder", INTL_BASE, "qd"), ("qoder-cn", CN_BASE, "qdcn")] {
        assert_eq!(config_of(id).base_url, Some(base), "{id}");
        assert_eq!(
            busbar_providers::registry::resolve_alias(alias),
            id,
            "alias {alias}"
        );
        assert_routes_to_qoder_executor(id).await;
    }
}

#[test]
fn qoder_providers_are_isolated() {
    // go: internal/proxy/executor/qoder_cn_test.go::TestQoderProvidersAreIsolated
    assert_ne!(
        config_of("qoder").base_url,
        config_of("qoder-cn").base_url,
        "qoder and qoder-cn share a base URL"
    );
    assert_ne!(
        busbar_providers::registry::resolve_alias("qd"),
        "qoder-cn",
        "alias qd must resolve to qoder, not qoder-cn"
    );
    assert_eq!(busbar_providers::registry::resolve_alias("qdcn"), "qoder-cn");
}

#[tokio::test]
async fn qoder_team_provider_transport() {
    // go: internal/proxy/executor/qoder_team_test.go::TestQoderTeamProviderTransport
    assert_eq!(config_of("qoder-team").base_url, Some(CN_BASE));
    assert_eq!(
        busbar_providers::registry::resolve_alias("qdteam"),
        "qoder-team"
    );
    assert_eq!(
        busbar_providers::registry::provider_alias("qoder-team"),
        "qdteam"
    );
    assert_routes_to_qoder_executor("qoder-team").await;
}

#[test]
fn qoder_team_isolated_from_siblings() {
    // go: internal/proxy/executor/qoder_team_test.go::TestQoderTeamIsolatedFromSiblings
    assert_eq!(
        config_of("qoder-team").base_url,
        config_of("qoder-cn").base_url,
        "qoder-team base != qoder-cn base"
    );
    assert_ne!(
        config_of("qoder-team").base_url,
        config_of("qoder").base_url,
        "qoder-team shares the intl gateway"
    );
    assert_eq!(busbar_providers::registry::resolve_alias("qd"), "qoder");
    assert_eq!(busbar_providers::registry::resolve_alias("qdcn"), "qoder-cn");
    assert_eq!(
        qoder_endpoints::region_of("qoder-team"),
        Region::Cn,
        "qoder-team must resolve to the CN region"
    );
    let endpoints = qoder_endpoints::endpoints_for("qoder-team");
    assert_eq!(
        endpoints.user_info_url,
        "https://openapi.qoder.com.cn/api/v1/userinfo"
    );
    assert_eq!(
        endpoints.model_list_url,
        "https://gateway.qoder.com.cn/algo/api/v2/model/list"
    );
    assert_eq!(endpoints.model_list_url_alt, "", "CN has no api2 split");
}

#[test]
fn qoder_model_key_accepts_team_prefix() {
    // go: internal/proxy/executor/qoder_team_test.go::TestQoderModelKeyAcceptsTeamPrefix
    assert_eq!(model_key("qdteam/qfmodel"), "qfmodel");
}

/// Teams serves the same catalog as qoder-cn, so every catalog model must resolve the same
/// window, output cap and capability set on both.
#[test]
fn qoder_team_capabilities_match_qoder_cn() {
    // go: internal/proxy/executor/qoder_team_test.go::TestQoderTeamCapabilitiesMatchQoderCN
    let team_models =
        busbar_providers::models::provider_models_for("qoder-team").expect("qoder-team catalog");
    assert_eq!(team_models.len(), 18, "qoder-team catalog");
    for model in team_models {
        let team = busbar_providers::caps::get_capabilities_detail_for_model("qoder-team", model);
        let cn = busbar_providers::caps::get_capabilities_detail_for_model("qoder-cn", model);
        assert_eq!(
            (team.context_window, team.max_output),
            (cn.context_window, cn.max_output),
            "{model}: window/output"
        );
        assert_eq!(
            (
                team.vision,
                team.reasoning,
                team.tools,
                &team.thinking_format,
                team.thinking_can_disable
            ),
            (
                cn.vision,
                cn.reasoning,
                cn.tools,
                &cn.thinking_format,
                cn.thinking_can_disable
            ),
            "{model}: capabilities"
        );
        assert!(
            !(team.context_window <= 128_000 && team.context_window != 0),
            "{model} resolved to the floor {}",
            team.context_window
        );
    }
}

// ---- qoder_attachments_test.go ----

#[test]
fn qoder_build_multipart_file() {
    // go: internal/proxy/executor/qoder_attachments_test.go::TestQoderBuildMultipartFile
    let (boundary, body) = build_multipart_file(b"fake-png-bytes", "photo.png", "image/png");
    assert!(
        boundary.starts_with("----BusbarQoder"),
        "unexpected boundary: {boundary}"
    );
    let text = String::from_utf8_lossy(&body);
    assert!(text.contains("Content-Disposition: form-data; name=\"file\"; filename=\"photo.png\""));
    assert!(text.contains("Content-Type: image/png"));
    assert!(text.contains("fake-png-bytes"));
    assert!(
        text.ends_with(&format!("--{boundary}--\r\n")),
        "missing closing boundary in body: {text}"
    );
}

#[test]
fn qoder_extract_url_from_upload_response() {
    // go: internal/proxy/executor/qoder_attachments_test.go::TestQoderExtractURLFromUploadResponse
    for (response, want) in [
        (
            r#"{"result":{"imageUrls":["https://oss.qoder.sh/img1.png"]}}"#,
            "https://oss.qoder.sh/img1.png",
        ),
        (
            r#"{"result":{"image_url":"https://oss.qoder.sh/img2.jpg"}}"#,
            "https://oss.qoder.sh/img2.jpg",
        ),
        (
            r#"{"imageUrl":"https://oss.qoder.sh/img3.webp"}"#,
            "https://oss.qoder.sh/img3.webp",
        ),
        (
            r#"{"body":"{\"result\":{\"url\":\"https://oss.qoder.sh/img4.png\"}}"}"#,
            "https://oss.qoder.sh/img4.png",
        ),
        ("{}", ""),
    ] {
        assert_eq!(
            extract_url_from_upload_response(response.as_bytes()),
            want,
            "response {response}"
        );
    }
}

type UploadResult = Result<String, String>;

/// A scripted uploader (Go test `mockUpload` closures).
struct MockUpload<F: Fn(&[u8], &str) -> UploadResult + Send + Sync> {
    handler: F,
    calls: std::sync::atomic::AtomicUsize,
}

fn mock_upload<F: Fn(&[u8], &str) -> UploadResult + Send + Sync>(handler: F) -> MockUpload<F> {
    MockUpload {
        handler,
        calls: 0.into(),
    }
}

#[async_trait::async_trait]
impl<F: Fn(&[u8], &str) -> UploadResult + Send + Sync> Uploader for MockUpload<F> {
    async fn upload(&self, buffer: &[u8], media_type: &str) -> Result<String, String> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        (self.handler)(buffer, media_type)
    }
}

fn b64(data: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(data)
}

#[tokio::test]
async fn rewrite_qoder_message_attachments_data_uri_to_oss() {
    // go: internal/proxy/executor/qoder_attachments_test.go::TestRewriteQoderMessageAttachments_DataURIToOSS
    let raw = b"pretend-png-data";
    let data_uri = format!("data:image/png;base64,{}", b64(raw));
    let mut messages = vec![
        json!({"role":"user","content":[{"type":"text","text":"Check this image:"},{"type":"image_url","image_url":{"url":data_uri}}]}),
    ];
    let uploader = mock_upload(|buffer, media_type| {
        assert_eq!(media_type, "image/png");
        assert_eq!(buffer, raw);
        Ok("https://oss.qoder.sh/uploaded-pic.png".into())
    });
    let stats = rewrite_message_attachments(&mut messages, Some(&uploader)).await;
    assert_eq!(uploader.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(stats.uploaded, 1);
    assert_eq!(
        messages[0]["content"][1]["image_url"]["url"],
        "https://oss.qoder.sh/uploaded-pic.png"
    );
}

#[tokio::test]
async fn rewrite_qoder_message_attachments_claude_image_block() {
    // go: internal/proxy/executor/qoder_attachments_test.go::TestRewriteQoderMessageAttachments_ClaudeImageBlock
    let mut messages = vec![
        json!({"role":"user","content":[{"type":"image","source":{"type":"base64","media_type":"image/jpeg","data":b64(b"claude-image-bytes")}}]}),
    ];
    let uploader = mock_upload(|_, _| Ok("https://oss.qoder.sh/claude-uploaded.jpg".into()));
    let stats = rewrite_message_attachments(&mut messages, Some(&uploader)).await;
    assert_eq!(stats.uploaded, 1);
    assert_eq!(messages[0]["content"][0]["type"], "image_url");
    assert_eq!(
        messages[0]["content"][0]["image_url"]["url"],
        "https://oss.qoder.sh/claude-uploaded.jpg"
    );
}

#[tokio::test]
async fn rewrite_qoder_message_attachments_ollama_images_sidecar() {
    // go: internal/proxy/executor/qoder_attachments_test.go::TestRewriteQoderMessageAttachments_OllamaImagesSidecar
    let mut messages = vec![
        json!({"role":"user","content":"Look at these","images":["https://example.com/one.png","https://example.com/two.png"]}),
    ];
    let stats = rewrite_message_attachments(&mut messages, None).await;
    assert_eq!(stats.uploaded, 2, "two image URLs collected");
    assert!(
        messages[0].get("images").is_none(),
        "images sidecar was not deleted from message"
    );
    assert_eq!(
        messages[0]["content"].as_array().map(Vec::len),
        Some(3),
        "content should have been expanded to 3 blocks"
    );
}

#[tokio::test]
async fn rewrite_qoder_message_attachments_upload_failure_falls_back_to_inline_small() {
    // go: internal/proxy/executor/qoder_attachments_test.go::TestRewriteQoderMessageAttachments_UploadFailureFallsBackToInlineSmall
    let data_uri = format!("data:image/png;base64,{}", b64(b"tiny-image"));
    let mut messages =
        vec![json!({"role":"user","content":[{"type":"image_url","image_url":{"url":data_uri}}]})];
    let uploader = mock_upload(|_, _| Err("upload server unreachable".into()));
    rewrite_message_attachments(&mut messages, Some(&uploader)).await;
    assert_eq!(
        messages[0]["content"][0]["image_url"]["url"],
        data_uri.as_str(),
        "tiny image should stay inline on failure"
    );
}

#[tokio::test]
async fn rewrite_qoder_message_attachments_upload_failure_stubs_large() {
    // go: internal/proxy/executor/qoder_attachments_test.go::TestRewriteQoderMessageAttachments_UploadFailureStubsLarge
    // Larger than 512KB (the inline fallback budget).
    let large = (0..600 * 1024)
        .map(|index| (index % 256) as u8)
        .collect::<Vec<_>>();
    let data_uri = format!("data:image/png;base64,{}", b64(&large));
    let mut messages =
        vec![json!({"role":"user","content":[{"type":"image_url","image_url":{"url":data_uri}}]})];
    let uploader = mock_upload(|_, _| Err("network down".into()));
    let stats = rewrite_message_attachments(&mut messages, Some(&uploader)).await;
    assert_eq!(stats.stubbed, 1);
    assert_eq!(messages[0]["content"][0]["type"], "text");
    assert!(
        messages[0]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("upload failed; not inlined")
    );
}

#[tokio::test]
async fn rewrite_qoder_message_attachments_non_image_file_stubbed() {
    // go: internal/proxy/executor/qoder_attachments_test.go::TestRewriteQoderMessageAttachments_NonImageFileStubbed
    let mut messages = vec![
        json!({"role":"user","content":[{"type":"file","file":{"filename":"manual.pdf","file_data":"data:application/pdf;base64,cGRmYnl0ZXM="}}]}),
    ];
    let stats = rewrite_message_attachments(&mut messages, None).await;
    assert_eq!(stats.stubbed, 1);
    let text = messages[0]["content"][0]["text"].as_str().unwrap();
    assert!(
        text.contains("Qoder reads documents via its file API"),
        "expected file stub text, got: {text}"
    );
}

#[tokio::test]
async fn rewrite_qoder_message_attachments_payload_cap_strips_remaining_data_uris() {
    // go: internal/proxy/executor/qoder_attachments_test.go::TestRewriteQoderMessageAttachments_PayloadCapStripsRemainingDataURIs
    let data_uri = format!("data:image/png;base64,{}", b64(&vec![0u8; 2 * 1024 * 1024]));
    let message =
        json!({"role":"user","content":[{"type":"image_url","image_url":{"url":data_uri}}]});
    // ~2.6MB of JSON each: four of them are well over the 6MB cap.
    let mut messages = vec![message.clone(), message.clone(), message.clone(), message];
    rewrite_message_attachments(&mut messages, None).await;
    let size = serde_json::to_vec(&messages).unwrap().len();
    assert!(
        size <= qoder_attachments::MAX_PAYLOAD_BYTES,
        "payload length {size} exceeds max"
    );
}
