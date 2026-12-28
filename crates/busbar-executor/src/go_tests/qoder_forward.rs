//! internal/proxy/executor/qoder_{body,nonstream,replay,queue}_test.go: `ForwardQoder` against
//! in-process mock upstreams.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::{
    qoder_support::*,
    support::{Reply, mock, raw_server, read_http_request},
};
use crate::{
    Executor,
    providers::{
        qoder::{QoderExecutor, forward, set_silent_timeout},
        qoder_catalog::cached_model_config,
        qoder_cosy::{QoderCosyCreds, build_cosy_headers, md5_of},
        qoder_encoding::decode_body,
        qoder_endpoints::{Region, chat_url},
        qoder_queue::{self, MAX_WAIT_OVERRIDE},
        qoder_request::build_chat_request,
    },
};

fn sse_reply(body: String) -> Reply {
    Reply::new(200, body).header("content-type", "text/event-stream")
}

fn decoded(body: &[u8]) -> Value {
    let plain = decode_body(body).expect("captured body is not Qoder-encoded");
    serde_json::from_slice(&plain).unwrap_or_else(|error| {
        panic!(
            "captured body is not JSON: {error}\ndecoded: {}",
            String::from_utf8_lossy(&plain)
        )
    })
}

fn is_inference(path: &str, method: &str) -> bool {
    method == "POST" && !path.contains("ask/finish")
}

// ---- qoder_body_test.go ----

/// Qoder rejects role:developer (400) and ignores top-level system on format=openai models,
/// reading system instructions from a leading role:system message. System + developer fold into
/// one combined string placed in both top-level system and messages[0].
#[tokio::test]
async fn forward_qoder_hoists_developer_into_system() {
    // go: internal/proxy/executor/qoder_body_test.go::TestForwardQoder_HoistsDeveloperIntoSystem
    let creds = fixture("hoist");
    let server = mock(|_, _| {
        sse_reply(qoder_sse(&[
            &chunk(r#"{"content":"ok"}"#, r#""stop""#),
            "[DONE]",
        ]))
    })
    .await;
    let body = json!({"model":"qd/qfmodel","messages":[{"role":"system","content":"SYS"},{"role":"developer","content":"DEV"},{"role":"user","content":"go"}],"stream":false,"max_tokens":10});
    QoderExecutor
        .execute(exec_request(&server.url, &creds, body, false))
        .await
        .expect("ForwardQoder");
    let payload = decoded(&server.requests()[0].body);
    let system = payload["system"].as_str().unwrap();
    assert!(
        system.contains("SYS") && system.contains("DEV"),
        "system = {system:?}, want both system and developer prompts"
    );
    let messages = payload["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2, "want leading combined system + user");
    assert_eq!(messages[0]["role"], "system");
    assert_eq!(messages[0]["content"], system);
    for (index, message) in messages.iter().enumerate() {
        assert_ne!(
            message["role"], "developer",
            "messages[{index}] still carries the developer role"
        );
        if index > 0 {
            assert_ne!(
                message["role"], "system",
                "messages[{index}] carries a duplicate system role"
            );
        }
    }
}

#[tokio::test]
async fn forward_qoder_sends_qoder_payload_not_openai_body() {
    // go: internal/proxy/executor/qoder_body_test.go::TestForwardQoder_SendsQoderPayloadNotOpenAIBody
    let creds = fixture("payload");
    let server = mock(|_, _| {
        sse_reply(qoder_sse(&[
            &chunk(r#"{"content":"pong"}"#, r#""stop""#),
            "[DONE]",
        ]))
    })
    .await;
    let body = json!({"model":"qd/qfmodel","messages":[{"role":"user","content":"say pong"}],"stream":false,"max_tokens":10});
    QoderExecutor
        .execute(exec_request(&server.url, &creds, body, false))
        .await
        .expect("ForwardQoder");
    let payload = decoded(&server.requests()[0].body);
    // The client's OpenAI shape must not survive: these are the fields that made Qoder route to agent_router.
    for absent in ["messages_unknown", "role"] {
        assert!(
            payload.get(absent).is_none(),
            "payload still carries the client's {absent:?} field"
        );
    }
    for (key, want) in [
        ("chat_task", json!("FREE_INPUT")),
        ("session_type", json!("qodercli")),
        ("agent_id", json!("agent_common")),
        ("task_id", json!("common")),
        ("source", json!(1)),
        ("version", json!("3")),
        ("is_reply", json!(true)),
        ("is_retry", json!(false)),
        // Qoder only ever streams upstream; the non-streaming case is folded back afterwards.
        ("stream", json!(true)),
    ] {
        assert_eq!(payload[key], want, "payload[{key:?}]");
    }
    for key in [
        "request_id",
        "request_set_id",
        "chat_record_id",
        "session_id",
        "system",
        "messages",
        "tools",
        "parameters",
        "chat_context",
        "model_config",
        "business",
    ] {
        assert!(
            payload.get(key).is_some(),
            "payload is missing {key:?}, which Qoder's router requires"
        );
    }
    assert_eq!(
        payload["model_config"]["key"], "qfmodel",
        "model_config must be the catalogue entry, not a guess"
    );
    assert_eq!(
        payload["parameters"]["max_tokens"], 10,
        "the client asked for 10"
    );
}

/// Qoder routes the chat by model_config.source: the catalog's "system" puts the request in the
/// managed lane, which answers 10605 (queued, p3) whenever that lane is busy. The echoed entry
/// carries everything EXCEPT source, while X-Model-Source keeps reporting the catalog value.
#[tokio::test]
async fn forward_qoder_strips_source_from_chat_model_config() {
    // go: internal/proxy/executor/qoder_body_test.go::TestForwardQoder_StripsSourceFromChatModelConfig
    let creds = creds_for("strip-source");
    seed_catalog(
        &creds,
        Region::Intl,
        json!({"dfmodel": {"key": "dfmodel", "source": "system", "display_name": "DeepSeek-Flash", "is_free": true, "max_input_tokens": 1000000.0, "is_reasoning": true}}),
    );
    let server = mock(|_, _| {
        sse_reply(qoder_sse(&[
            &chunk(r#"{"content":"ok"}"#, r#""stop""#),
            "[DONE]",
        ]))
    })
    .await;
    let body = json!({"model":"qd/dfmodel","messages":[{"role":"user","content":"say ok"}]});
    QoderExecutor
        .execute(exec_request(&server.url, &creds, body, false))
        .await
        .expect("ForwardQoder");
    let seen = &server.requests()[0];
    let payload = decoded(&seen.body);
    let model_config = &payload["model_config"];
    assert!(
        model_config.get("source").is_none(),
        r#"model_config still carries "source": Qoder routes source:"system" into the managed queue lane"#
    );
    assert!(
        model_config["key"] == "dfmodel"
            && model_config["is_free"] == true
            && model_config["max_input_tokens"].as_f64() == Some(1_000_000.0),
        "model_config lost catalog fields: {model_config}"
    );
    assert_eq!(
        seen.header("X-Model-Source"),
        "system",
        "want the catalog's source"
    );
}

/// The identities must be derived, not random: session_id and chat_record_id are what let Qoder
/// recognise the same conversation across requests.
#[tokio::test]
async fn forward_qoder_derives_stable_identities() {
    // go: internal/proxy/executor/qoder_body_test.go::TestForwardQoder_DerivesStableIdentities
    let creds = fixture("identities");
    let build = |body: Value| {
        let creds = creds.clone();
        async move {
            let config = cached_model_config(&creds, Region::Intl, "qfmodel")
                .expect("test fixture did not seed model_config for qfmodel");
            build_chat_request(
                &body,
                Some(&config),
                &creds,
                1_700_000_000_000,
                Region::Intl,
                None,
            )
            .await
            .expect("buildQoderChatRequest")
        }
    };
    let body = json!({"model":"qoder/qfmodel","messages":[{"role":"user","content":"say pong"}]});
    let first = build(body.clone()).await;
    let second = build(body).await;
    assert_eq!(
        first.payload_string("session_id"),
        second.payload_string("session_id"),
        "session_id is not stable"
    );
    assert_eq!(
        first.payload_string("chat_record_id"),
        second.payload_string("chat_record_id"),
        "chat_record_id is not stable"
    );
    assert_ne!(
        first.payload_string("request_id"),
        second.payload_string("request_id"),
        "request_id must be fresh per request, otherwise Qoder replays the id"
    );
    // A different conversation must not reuse the record id.
    let other = build(
        json!({"model":"qoder/qfmodel","messages":[{"role":"user","content":"something else"}]}),
    )
    .await;
    assert_ne!(
        other.payload_string("chat_record_id"),
        first.payload_string("chat_record_id"),
        "chat_record_id must change with the conversation"
    );
    // A different system prompt on the same user turn must not reuse the record id.
    let with_a = build(json!({"model":"qoder/qfmodel","messages":[{"role":"system","content":"persona A"},{"role":"user","content":"say pong"}]})).await;
    let with_b = build(json!({"model":"qoder/qfmodel","messages":[{"role":"system","content":"persona B"},{"role":"user","content":"say pong"}]})).await;
    assert_ne!(
        with_a.payload_string("chat_record_id"),
        with_b.payload_string("chat_record_id"),
        "chat_record_id must change with the system prompt"
    );
    // The wire prefix is not part of the key: qoder/x and x are one model.
    assert_eq!(
        first.qoder_key, "qfmodel",
        "the qoder/ prefix must be stripped"
    );
}

/// The query string, header set, and sign-over-encoded-bytes order are what separate a request
/// Qoder decodes from one it rejects with a signature error.
#[tokio::test]
async fn forward_qoder_sends_encode_flag_and_required_headers() {
    // go: internal/proxy/executor/qoder_body_test.go::TestForwardQoder_SendsEncodeFlagAndRequiredHeaders
    let creds = fixture("headers");
    let server = mock(|_, _| {
        sse_reply(qoder_sse(&[
            &chunk(r#"{"content":"hi"}"#, r#""stop""#),
            "[DONE]",
        ]))
    })
    .await;
    let mut request = exec_request(
        &server.url,
        &creds,
        json!({"model":"qd/qfmodel","messages":[{"role":"user","content":"hi"}]}),
        false,
    );
    request.conn_data.remove("machineId");
    QoderExecutor.execute(request).await.expect("ForwardQoder");
    let seen = &server.requests()[0];
    assert!(
        seen.query.contains("Encode=1"),
        "query = {:?}, want it to carry Encode=1 or the server cannot decode the body",
        seen.query
    );
    for (header, want) in [
        ("Accept", "text/event-stream"),
        ("Cache-Control", "no-cache"),
        ("X-Model-Key", "qfmodel"),
        ("X-Model-Source", "system"),
        ("Accept-Encoding", "identity"),
        ("Content-Type", "application/json"),
    ] {
        assert_eq!(seen.header(header), want, "header {header}");
    }
    // The signature must cover the encoded bytes actually sent, not the plaintext.
    assert_eq!(
        seen.header("Cosy-Bodyhash"),
        md5_of(&seen.body),
        "the hash of the encoded bytes sent"
    );
    assert_eq!(seen.header("Cosy-Bodylength"), seen.body.len().to_string());
    // The signature is bound to the path the request actually goes to, query string and all.
    let target = chat_url(Region::Intl, &creds.auth_token, Some(&server.url));
    assert_eq!(
        seen.header("Cosy-Sigpath"),
        crate::providers::qoder_cosy::cosy_sig_path(&target)
    );
    // The plaintext is recoverable only through the inverse transform.
    decoded(&seen.body);
}

/// A model the account's catalogue does not publish must fail with a message naming the model,
/// not reach Qoder as a payload the router cannot match.
#[tokio::test]
async fn forward_qoder_unknown_model_names_the_model() {
    // go: internal/proxy/executor/qoder_body_test.go::TestForwardQoder_UnknownModelNamesTheModel
    let creds = fixture("unknown-model");
    let server = mock(|_, seen| {
        if seen.method != "GET" || seen.path != "/algo/api/v2/model/list" {
            return Reply::new(400, "");
        }
        Reply::new(200, r#"{"chat":[{"key":"qfmodel"}]}"#)
    })
    .await;
    let request = exec_request(
        &server.url,
        &creds,
        json!({"model":"qd/not-a-real-model","messages":[{"role":"user","content":"hi"}]}),
        false,
    );
    let error = QoderExecutor
        .execute(request)
        .await
        .err()
        .expect("expected an error for a model the catalogue does not publish");
    assert!(
        error.to_string().contains("not-a-real-model"),
        "error {error} must name the model so the caller can see which one failed"
    );
    assert!(
        server
            .requests()
            .iter()
            .all(|seen| seen.method == "GET" && seen.path == "/algo/api/v2/model/list"),
        "expected only a catalogue GET"
    );
}

/// A connection that never stored a user id cannot sign, and used to surface as an opaque 500.
#[tokio::test]
async fn forward_qoder_missing_user_id_is_a_401_naming_the_fix() {
    // go: internal/proxy/executor/qoder_body_test.go::TestForwardQoder_MissingUserIDIsA401NamingTheFix
    let server = mock(|_, _| sse_reply(qoder_sse(&["[DONE]"]))).await;
    let mut request = request(&server.url, "no-user");
    request.conn_data.remove("userId");
    let error = QoderExecutor
        .execute(request)
        .await
        .err()
        .expect("expected an error when the connection has no user id");
    let (status, body) = upstream_of(error);
    assert_eq!(status, 401);
    assert!(
        body.contains("userId"),
        "error {body:?} must say the userId is missing"
    );
}

/// Issue #1423: /algo/api/v2/image/upload signs over the ASCII decimal multipart byte length
/// while Cosy-Bodyhash/Bodylength still describe the binary body.
#[test]
fn build_qoder_cosy_headers_signature_body_keeps_body_integrity_headers() {
    // go: internal/proxy/executor/qoder_body_test.go::TestBuildQoderCosyHeaders_SignatureBodyKeepsBodyIntegrityHeaders
    let body = b"binary multipart body";
    let signature_body = body.len().to_string();
    let creds = QoderCosyCreds {
        user_id: "user-1".into(),
        auth_token: "jt-abc".into(),
        ..Default::default()
    };
    let url = "https://api2.qoder.sh/algo/api/v2/image/upload?request_id=abc";
    let base = build_cosy_headers(body, url, &creds, None).unwrap();
    let signed = build_cosy_headers(body, url, &creds, Some(signature_body.as_bytes())).unwrap();
    assert_eq!(signed["Cosy-Bodyhash"], base["Cosy-Bodyhash"]);
    assert_eq!(signed["Cosy-Bodylength"], base["Cosy-Bodylength"]);
    assert_eq!(signed["Cosy-Bodyhash"], md5_of(body));
    assert_eq!(signed["Cosy-Bodylength"], body.len().to_string());
    // The signature is computed over the signature body, not the body.
    let authorization = signed["Authorization"].as_str();
    let parts = authorization.split('.').collect::<Vec<_>>();
    assert_eq!(
        parts.len(),
        3,
        "malformed Authorization header: {authorization}"
    );
    let sign = |over: &str| {
        md5_of(
            format!(
                "{}\n{}\n{}\n{}\n{}",
                parts[1], signed["Cosy-Key"], signed["Cosy-Date"], over, signed["Cosy-Sigpath"]
            )
            .as_bytes(),
        )
    };
    assert_eq!(
        parts[2],
        sign(&signature_body),
        "signature over signatureBody"
    );
    assert_ne!(
        parts[2],
        sign(&String::from_utf8_lossy(body)),
        "signature should differ from signature over body"
    );
}

// ---- qoder_nonstream_test.go ----

#[tokio::test]
async fn forward_qoder_non_stream_folds_sse_into_json() {
    // go: internal/proxy/executor/qoder_nonstream_test.go::TestForwardQoder_NonStreamFoldsSSEIntoJSON
    let sse = qoder_sse(&[
        &chunk(r#"{"content":"Hey"}"#, "null"),
        &chunk(r#"{"content":" there"}"#, "null"),
        &chunk("{}", r#""stop""#),
        "[DONE]",
    ]);
    let server = mock(move |_, _| sse_reply(sse.clone())).await;
    let response = QoderExecutor
        .execute(request(&server.url, "fold"))
        .await
        .expect("ForwardQoder");
    assert!(
        matches!(response.body, crate::ExecBody::Buffered(_)),
        "a stream:false answer is one JSON body"
    );
    let text = body_of(response).await;
    let out: Value = serde_json::from_str(&text).unwrap_or_else(|error| {
        panic!("body is not JSON, so a client JSON.parse fails: {error}\nbody: {text}")
    });
    assert_eq!(out["object"], "chat.completion");
    assert_eq!(out["choices"].as_array().map(Vec::len), Some(1));
    assert_eq!(out["choices"][0]["message"]["content"], "Hey there");
}

/// Qoder reports failures inside the event stream as a non-200 envelope. Folding alone would
/// turn a real upstream error into a successful empty completion.
#[tokio::test]
async fn forward_qoder_non_stream_surfaces_hidden_upstream_error() {
    // go: internal/proxy/executor/qoder_nonstream_test.go::TestForwardQoder_NonStreamSurfacesHiddenUpstreamError
    let inner = r#"{"code":"400","message":"[FAIL]node:agent_router flow nodes not found"}"#;
    let server = mock(move |_, _| sse_reply(envelope_error(400, inner))).await;
    let error = QoderExecutor
        .execute(request(&server.url, "hidden-error"))
        .await
        .err()
        .expect("expected an error, got a 200");
    let (status, body) = upstream_of(error);
    assert_eq!(status, 400);
    assert!(
        body.contains("flow nodes not found"),
        "upstream message not readable by the client: {body}"
    );
    assert!(
        !body.contains("data:"),
        "SSE text must never reach the client: {body}"
    );
}

// ---- qoder_replay_test.go ----

/// A queued model announces itself with a 10605 envelope; the executor waits it out and replays
/// the same request instead of failing it as billing.
#[tokio::test]
async fn forward_qoder_replays_queued_model() {
    // go: internal/proxy/executor/qoder_replay_test.go::TestForwardQoder_ReplaysQueuedModel
    let (inference, status, finish) = (
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicUsize::new(0)),
    );
    let counters = (inference.clone(), status.clone(), finish.clone());
    let server = mock(move |_, seen| {
        if seen.path.contains("ask/finish") {
            counters.2.fetch_add(1, Ordering::SeqCst);
            return Reply::new(200, "");
        }
        if seen.method == "GET" {
            // The queue-status endpoint reports ready, so the replay is immediate.
            counters.1.fetch_add(1, Ordering::SeqCst);
            return Reply::new(
                200,
                r#"{"isQueued":false,"queueCount":0,"retryAfterSeconds":2}"#,
            );
        }
        if counters.0.fetch_add(1, Ordering::SeqCst) == 0 {
            return sse_reply(envelope_error(500, QUEUED_INNER));
        }
        sse_reply(qoder_sse(&[
            &chunk(r#"{"content":"ok"}"#, "null"),
            &chunk("{}", "stop"),
        ]))
    })
    .await;
    let response = QoderExecutor
        .execute(request(&server.url, "replay"))
        .await
        .expect("ForwardQoder");
    assert_eq!(
        inference.load(Ordering::SeqCst),
        2,
        "want the original plus one replay"
    );
    assert_eq!(status.load(Ordering::SeqCst), 1, "status polls");
    assert!(finish.load(Ordering::SeqCst) >= 1, "ask/finish POSTs");
    let finish_request = server
        .requests()
        .into_iter()
        .find(|seen| seen.path.contains("ask/finish"))
        .expect("finish request");
    let plain = decode_body(&finish_request.body).expect("finish body");
    assert!(
        String::from_utf8_lossy(&plain).contains("request_set_id"),
        "finish payload missing request_set_id"
    );
    let body = body_of(response).await;
    assert!(body.contains("ok"), "replayed completion lost: {body}");
    assert!(
        !body.contains("qoder_billing_block"),
        "queue signal surfaced as billing: {body}"
    );
}

fn queued_server() -> impl Future<Output = super::support::Mock> {
    mock(|_, seen| {
        if seen.method == "GET" {
            return Reply::new(404, "");
        }
        if seen.path.contains("ask/finish") {
            return Reply::new(200, "");
        }
        sse_reply(envelope_error(500, QUEUED_INNER))
    })
}

/// When the queue never drains inside the budget the request fails with a retryable error, not
/// a billing block.
#[tokio::test]
async fn forward_qoder_queue_budget_exceeded() {
    // go: internal/proxy/executor/qoder_replay_test.go::TestForwardQoder_QueueBudgetExceeded
    MAX_WAIT_OVERRIDE.with(|cell| cell.set(Some(1)));
    // Outpace the 1ms budget so the first queue response already trips it.
    let server = mock(|_, seen| {
        if seen.method == "GET" {
            return Reply::new(404, "");
        }
        sse_reply(envelope_error(500, QUEUED_INNER)).delayed(Duration::from_millis(5))
    })
    .await;
    let result = forward(request(&server.url, "budget"), None).await;
    MAX_WAIT_OVERRIDE.with(|cell| cell.set(None));
    let (status, body) = upstream_of(result.err().expect("expected UpstreamError"));
    assert_eq!(status, 503);
    assert!(body.contains("still queued"), "body = {body}");
}

/// A caller with a shorter budget than the queue wait still learns why its request stopped,
/// not a bare "context canceled" that reads like a client hangup.
#[tokio::test]
async fn forward_qoder_caller_deadline_reports_queue() {
    // go: internal/proxy/executor/qoder_replay_test.go::TestForwardQoder_CallerDeadlineReportsQueue
    let server = queued_server().await;
    // Shorter than the 30s window; 3s rather than Go's 50ms because a debug build spends longer
    // than that signing the first attempt.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let error = forward(request(&server.url, "deadline"), Some(deadline))
        .await
        .err()
        .expect("expected UpstreamError");
    let (status, body) = upstream_of(error);
    assert_eq!(
        status, 503,
        "a queued model is retryable, not a client hangup"
    );
    assert!(
        body.contains("still queued"),
        "body = {body}, want the queue state named"
    );
    assert!(
        !body.contains("context canceled"),
        "body = {body}, must not report the caller's deadline as an upstream cancel"
    );
}

/// A queue window longer than the caller's remaining budget is refused at once, not slept through.
#[tokio::test]
async fn forward_qoder_queue_window_beyond_budget_fails_fast() {
    // go: internal/proxy/executor/qoder_replay_test.go::TestForwardQoder_QueueWindowBeyondBudgetFailsFast
    let server = queued_server().await;
    // A 5s budget cannot absorb a 30s window.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let started = Instant::now();
    let error = forward(request(&server.url, "beyond"), Some(deadline))
        .await
        .err()
        .expect("expected UpstreamError");
    let elapsed = started.elapsed();
    let (status, body) = upstream_of(error);
    assert_eq!(status, 503);
    assert!(body.contains("still queued"), "body = {body}");
    assert!(
        elapsed < Duration::from_secs(2),
        "elapsed = {elapsed:?}, want an immediate refusal"
    );
    let inference = server
        .requests()
        .iter()
        .filter(|seen| is_inference(&seen.path, &seen.method))
        .count();
    assert_eq!(inference, 1, "inference calls");
}

/// A machine id derived from the user id is sent instead of a fresh uuid, so a connection
/// without a stored machine id keeps its queue position.
#[test]
fn build_qoder_cosy_headers_stable_machine_id() {
    // go: internal/proxy/executor/qoder_replay_test.go::TestBuildQoderCosyHeaders_StableMachineID
    let build = || {
        let creds = QoderCosyCreds {
            user_id: "user-1".into(),
            auth_token: "tok".into(),
            ..Default::default()
        };
        build_cosy_headers(b"body", "https://api3.qoder.sh/algo/x", &creds, None).unwrap()
    };
    let first = build()["Cosy-Machineid"].clone();
    assert!(
        !first.is_empty() && first == build()["Cosy-Machineid"],
        "machine id not stable across calls: {first:?}"
    );
    assert_eq!(
        first,
        qoder_queue::derive_machine_id("user-1"),
        "machine id is not the derived one"
    );
}

/// A billing refusal on the first frame is the upstream answer, not stream content: it reaches
/// the caller as the 403 upstream means so the failover loop can try another account.
#[tokio::test]
async fn forward_qoder_first_frame_billing_refusal_is_403() {
    // go: internal/proxy/executor/qoder_replay_test.go::TestForwardQoder_FirstFrameBillingRefusalIs403
    for stream in [false, true] {
        let server = mock(|_, seen| {
            if seen.method == "GET" {
                return Reply::new(404, "");
            }
            // The envelope rides a 500 to prove the billing verdict sets the status.
            let inner = r#"{"code":"112","message":"daily limit exceeded","pricingUrl":"https://qoder.com/pricing"}"#;
            sse_reply(envelope_error(500, inner))
        })
        .await;
        let mut request = request(
            &server.url,
            if stream {
                "billing-stream"
            } else {
                "billing-nonstream"
            },
        );
        request.stream = stream;
        let (status, body) = upstream_of(
            QoderExecutor
                .execute(request)
                .await
                .err()
                .expect("expected UpstreamError"),
        );
        assert_eq!(status, 403, "stream={stream}");
        assert!(
            body.contains("pricingUrl"),
            "body = {body}, want the refusal text"
        );
        let inference = server
            .requests()
            .iter()
            .filter(|seen| is_inference(&seen.path, &seen.method))
            .count();
        assert_eq!(inference, 1, "a refusal is not replayed (stream={stream})");
    }
}

/// A non-billing first-frame failure keeps the envelope's status when it is a 4xx/5xx and falls
/// back to 502 otherwise, matching upstream wrapQoderSSE.
#[tokio::test]
async fn forward_qoder_first_frame_error_status_mapping() {
    // go: internal/proxy/executor/qoder_replay_test.go::TestForwardQoder_FirstFrameErrorStatusMapping
    for (label, status, want) in [
        ("upstream 500 keeps its status", 500, 500),
        ("status outside 4xx/5xx maps to 502", 999, 502),
    ] {
        let server = mock(move |_, _| {
            sse_reply(envelope_error(status, r#"{"code":"500","message":"boom"}"#))
        })
        .await;
        let mut request = request(&server.url, &format!("mapping-{status}"));
        request.stream = true;
        let (got, _) = upstream_of(
            QoderExecutor
                .execute(request)
                .await
                .err()
                .expect("expected UpstreamError"),
        );
        assert_eq!(got, want, "{label}");
    }
}

/// A status endpoint reporting isQueued:false but serviceAvailable:false is NOT ready: the
/// executor keeps waiting, not replaying prematurely.
#[tokio::test]
async fn forward_qoder_status_not_ready_waits() {
    // go: internal/proxy/executor/qoder_replay_test.go::TestForwardQoder_StatusNotReadyWaits
    let server = mock(|_, seen| {
        if seen.path.contains("ask/finish") {
            return Reply::new(200, "");
        }
        if seen.method == "GET" {
            return Reply::new(
                200,
                r#"{"isQueued":false,"serviceAvailable":false,"retryAfterSeconds":1}"#,
            );
        }
        sse_reply(envelope_error(500, QUEUED_INNER))
    })
    .await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let error = forward(request(&server.url, "not-ready"), Some(deadline))
        .await
        .err()
        .expect("expected UpstreamError");
    let (_, body) = upstream_of(error);
    assert!(
        body.contains("still queued"),
        "body = {body}, want still queued (no premature replay)"
    );
    let inference = server
        .requests()
        .iter()
        .filter(|seen| is_inference(&seen.path, &seen.method))
        .count();
    assert_eq!(inference, 1, "no premature replay");
}

// ---- qoder_queue_test.go: silent watchdog ----

#[tokio::test]
async fn qoder_silent_watchdog_headers_hang() {
    // go: internal/proxy/executor/qoder_queue_test.go::TestQoderSilentWatchdogHeadersHang
    let _guard = set_silent_timeout(Duration::from_millis(50));
    // Drain the request, then hang before any response header.
    let server = raw_server(|_, mut stream| async move {
        read_http_request(&mut stream).await;
        std::future::pending::<()>().await;
    })
    .await;
    let error = QoderExecutor
        .execute(request(&server.url, "hang-headers"))
        .await
        .err()
        .expect("want a timeout error, got nil");
    assert_eq!(upstream_of(error).0, 504);
}

#[tokio::test]
async fn qoder_silent_watchdog_silent_body_closes() {
    // go: internal/proxy/executor/qoder_queue_test.go::TestQoderSilentWatchdogSilentBodyCloses
    let _guard = set_silent_timeout(Duration::from_millis(50));
    // 200 headers, then block until the client hangs up: only the watchdog can end the call.
    let closed = Arc::new(AtomicBool::new(false));
    let flag = closed.clone();
    let server = raw_server(move |_, mut stream| {
        let flag = flag.clone();
        async move {
            read_http_request(&mut stream).await;
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n").await;
            let mut scratch = [0u8; 64];
            loop {
                match stream.read(&mut scratch).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
            flag.store(true, Ordering::SeqCst);
        }
    })
    .await;
    let started = Instant::now();
    let error = QoderExecutor
        .execute(request(&server.url, "hang-body"))
        .await
        .err()
        .expect("want a timeout error, got nil");
    assert_eq!(upstream_of(error).0, 504);
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "watchdog took {:?}, want <500ms",
        started.elapsed()
    );
    let deadline = Instant::now() + Duration::from_millis(500);
    while !closed.load(Ordering::SeqCst) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        closed.load(Ordering::SeqCst),
        "watchdog did not close the silent response body"
    );
}

/// A progressive stream that pauses longer than the watchdog window after its first frame must
/// survive: the first frame disarms the watchdog, so the pause must not surface as a cancel.
#[tokio::test]
async fn qoder_silent_watchdog_progressive_stream() {
    // go: internal/proxy/executor/qoder_queue_test.go::TestQoderSilentWatchdogProgressiveStream
    let _guard = set_silent_timeout(Duration::from_millis(100));
    let first = qoder_sse(&[&chunk(r#"{"content":"hi"}"#, "null")]);
    let second = qoder_sse(&[&chunk(r#"{"content":" there"}"#, r#""stop""#)]);
    let server = raw_server(move |_, mut stream| {
        let (first, second) = (first.clone(), second.clone());
        async move {
            read_http_request(&mut stream).await;
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n").await;
            let _ = stream.write_all(format!("{:x}\r\n{first}\r\n", first.len()).as_bytes()).await;
            // Longer than the shortened watchdog window.
            tokio::time::sleep(Duration::from_millis(180)).await;
            let _ = stream.write_all(format!("{:x}\r\n{second}\r\n0\r\n\r\n", second.len()).as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    })
    .await;
    let response = QoderExecutor
        .execute(request(&server.url, "progressive"))
        .await
        .expect("ForwardQoder");
    assert_eq!(response.status, 200);
    let body = body_of(response).await;
    assert!(
        body.contains(" there"),
        "progressive stream lost its second frame: {body}"
    );
}
