//! internal/proxy/gemini_transient_test.go, antigravity429_guard_test.go, gemini_continuation_test.go,
//! gemini_debug_dump_test.go, gemini_model_path_test.go.

use std::{path::Path, time::Duration};

use bytes::Bytes;
use busbar_translator::gemini::stores::GeminiStores;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use super::support::{Reply, mock, mock_fixed};
use crate::{
    antigravity429 as guard,
    gemini_lane::{
        GeminiCall, LaneError, UpstreamFailure, forward_gemini, forward_gemini_continuation,
        inject_continuation_token, is_transient_transport_error,
    },
    gemini_stores::GEMINI_STORES,
};

/// The refusal guard, the thought-signature store and /tmp are process-wide: these tests take turns.
static SERIAL: Mutex<()> = Mutex::const_new(());

const BARE_429: &str =
    r#"{"error":{"code":429,"message":"Resource exhausted","status":"RESOURCE_EXHAUSTED"}}"#;
const QUOTA_429: &str = r#"{"error":{"code":429,"message":"Quota exhausted","status":"RESOURCE_EXHAUSTED","details":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo","reason":"QUOTA_EXHAUSTED"}]}}"#;
const OK_BODY: &str = r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"ok"}]},"finishReason":"STOP"}]}"#;

fn call<'a>(base_url: &'a str, project_id: &'a str, model: &'a str) -> GeminiCall<'a> {
    GeminiCall {
        base_url,
        cli: false,
        api_key: "ya29.fake",
        stream: false,
        project_id,
        model,
        api_key_id: "",
        session_id: "",
        connection_id: "",
        header_overrides: &[],
        max_429_attempts: 2,
        header_timeout: Duration::from_secs(30),
        safety: false,
    }
}

fn hello(system: &str) -> Value {
    json!({"model":"gemini-3-flash","messages":[{"role":"system","content":system},{"role":"user","content":"hello"}]})
}

async fn forward(call: &GeminiCall<'_>, body: &Value) -> Result<reqwest::Response, LaneError> {
    forward_gemini(&crate::relay::EgressClient::direct(reqwest::Client::new()), call, body)
        .await
        .map(|(response, _)| response)
}

fn upstream(error: LaneError) -> UpstreamFailure {
    match error {
        LaneError::Upstream(failure) => failure,
        other => panic!("want an upstream failure, got {other:?}"),
    }
}

fn expect_upstream(result: Result<reqwest::Response, LaneError>) -> UpstreamFailure {
    match result {
        Ok(response) => panic!("want an upstream failure, got {}", response.status()),
        Err(error) => upstream(error),
    }
}

#[test]
fn forward_gemini_transport_timeout_is_retryable() {
    // go: internal/proxy/gemini_transient_test.go::TestForwardGemini_TransportTimeout_IsRetryable
    for (index, (message, timed_out, want)) in [
        ("Post \"https://daily-cloudcode-pa.googleapis.com/v1internal:generateContent\": http2: timeout awaiting response headers", false, true),
        ("timeout awaiting response headers", false, true),
        ("context deadline exceeded", true, true),
        ("Post \"https://x\": timeout", false, false),
        ("EOF", false, true),
        ("connection reset by peer", false, true),
        ("dial tcp: connection refused", false, true),
        ("unknown error", false, false),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(is_transient_transport_error(message, timed_out), want, "case {index}: {message}");
    }
}

#[tokio::test]
async fn forward_gemini_header_timeout_returns_retryable_502() {
    // go: internal/proxy/gemini_transient_test.go::TestForwardGemini_HeaderTimeout_ReturnsRetryable502
    let server = mock(|_, _| Reply::new(200, "{}").delayed(Duration::from_secs(2))).await;
    let mut lane = call(&server.url, "proj-1", "gemini-3.8-flash-medium");
    lane.header_timeout = Duration::from_millis(50);
    let body =
        json!({"model":"gemini-3.8-flash-medium","messages":[{"role":"user","content":"hi"}]});
    match forward(&lane, &body).await {
        Err(LaneError::Transient(message)) => assert!(
            message.contains("ForwardGemini antigravity transport"),
            "{message}"
        ),
        other => panic!("want a retryable transport failure, got {other:?}"),
    }
}

#[tokio::test]
async fn forward_gemini_bare_429_retries_with_moved_system_instruction() {
    // go: internal/proxy/gemini_transient_test.go::TestForwardGemini_Bare429RetriesWithMovedSystemInstruction
    let _serial = SERIAL.lock().await;
    guard::reset();
    let server = mock(|n, _| {
        if n == 1 {
            Reply::new(429, BARE_429)
        } else {
            Reply::new(200, OK_BODY)
        }
    })
    .await;
    let lane = call(&server.url, "proj-1", "gemini-3-flash");
    let response = forward(&lane, &hello("You are a helpful assistant."))
        .await
        .expect("retry succeeds");
    assert_eq!(response.status(), 200);
    assert_eq!(server.hits(), 2, "original + retry");

    let retry = server.requests()[1].json();
    let request = retry.get("request").expect("Antigravity envelope");
    if let Some(Value::Object(system)) = request.get("system_instruction") {
        assert!(
            system.is_empty(),
            "retry body still has system_instruction: {system:?}"
        );
    }
    let first = &request["contents"][0];
    assert_eq!(first["role"], "user");
    let text = first["parts"][0]["text"]
        .as_str()
        .expect("contents[0].parts[0].text");
    assert!(
        text.contains("helpful assistant"),
        "retry text {text:?} lacks the system prompt"
    );
}

#[tokio::test]
async fn forward_gemini_explicit_quota_429_does_not_retry() {
    // go: internal/proxy/gemini_transient_test.go::TestForwardGemini_ExplicitQuota429DoesNotRetry
    let _serial = SERIAL.lock().await;
    guard::reset();
    let server = mock_fixed(429, QUOTA_429).await;
    let failure = expect_upstream(
        forward(
            &call(&server.url, "proj-1", "gemini-3-flash"),
            &hello("sys"),
        )
        .await,
    );
    assert_eq!(failure.status, 429);
    assert_eq!(server.hits(), 1, "no retry for explicit quota");
}

#[tokio::test]
async fn forward_gemini_bare_429_retry_carries_api_key_id() {
    // go: internal/proxy/gemini_transient_test.go::TestForwardGemini_Bare429RetryCarriesAPIKeyID
    let _serial = SERIAL.lock().await;
    guard::reset();
    let (api_key_id, tool_call_id, signature) = (
        "proxy-test-key-bare429",
        "call_bare429_proxy_test",
        "c2lnLWZyb20tdGhlLXN0b3Jl",
    );
    GEMINI_STORES.store_thought_signature(
        tool_call_id,
        signature,
        "",
        "gemini-3-flash",
        api_key_id,
    );

    let server = mock(|n, _| {
        if n == 1 {
            Reply::new(429, BARE_429)
        } else {
            Reply::new(200, OK_BODY)
        }
    })
    .await;
    let mut lane = call(&server.url, "proj-1", "gemini-3-flash");
    lane.api_key_id = api_key_id;
    let body = json!({"model":"gemini-3-flash","messages":[
        {"role":"system","content":"You are a helpful assistant."},
        {"role":"user","content":"list files"},
        {"role":"assistant","content":"","tool_calls":[{"id":tool_call_id,"type":"function","function":{"name":"bash","arguments":"{}"}}]},
        {"role":"tool","tool_call_id":tool_call_id,"content":"a.txt"}]});
    forward(&lane, &body).await.expect("retry succeeds");
    assert_eq!(server.hits(), 2, "original + retry");

    // The signature rides on the PART, beside functionCall, not inside it.
    let retry = server.requests()[1].json();
    let got = retry["request"]["contents"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|content| content["parts"].as_array().into_iter().flatten())
        .filter(|part| part.get("functionCall").is_some())
        .filter_map(|part| part["thoughtSignature"].as_str())
        .next_back()
        .unwrap_or_default();
    assert_eq!(
        got, signature,
        "the apiKeyID was not threaded into the retry"
    );
}

#[tokio::test]
async fn forward_gemini_bare_429_retry_fails_returns_original_429() {
    // go: internal/proxy/gemini_transient_test.go::TestForwardGemini_Bare429RetryFails_ReturnsOriginal429
    let _serial = SERIAL.lock().await;
    guard::reset();
    let server = mock_fixed(429, BARE_429).await;
    let failure = expect_upstream(
        forward(
            &call(&server.url, "proj-1", "gemini-3-flash"),
            &hello("sys"),
        )
        .await,
    );
    assert_eq!(failure.status, 429, "original 429");
    assert_eq!(server.hits(), 2, "original + retry");
}

#[tokio::test]
async fn forward_gemini_gemini_cli_does_not_trigger_antigravity_429_retry() {
    // go: internal/proxy/gemini_transient_test.go::TestForwardGemini_GeminiCLIDoesNotTriggerAntigravity429Retry
    let _serial = SERIAL.lock().await;
    guard::reset();
    let server = mock_fixed(429, BARE_429).await;
    let base = format!("{}/v1internal", server.url);
    let mut lane = call(&base, "proj-1", "gemini-3-flash");
    lane.cli = true;
    let failure = expect_upstream(forward(&lane, &hello("sys")).await);
    assert_eq!(failure.status, 429);
    assert_eq!(server.hits(), 1, "no retry for gemini-cli");
    assert_eq!(server.requests()[0].path, "/v1internal:generateContent");
}

// ---- antigravity429_guard_test.go ----

fn envelope(
    project: &str,
    model: &str,
    request_id: &str,
    session_id: &str,
    contents: &str,
) -> Vec<u8> {
    format!(
        r#"{{"project":{},"model":{},"requestId":{},"request":{{"sessionId":{},"contents":{contents}}}}}"#,
        serde_json::to_string(project).unwrap(),
        serde_json::to_string(model).unwrap(),
        serde_json::to_string(request_id).unwrap(),
        serde_json::to_string(session_id).unwrap(),
    )
    .into_bytes()
}

#[tokio::test]
async fn antigravity_fingerprint_content_scoped_per_account() {
    // go: internal/proxy/antigravity429_guard_test.go::TestAntigravityFingerprint_ContentScopedPerAccount
    let contents = r#"[{"role":"user","parts":[{"text":"hi"}]}]"#;
    let key = |account: &str,
               project: &str,
               model: &str,
               request_id: &str,
               session_id: &str,
               contents: &str| {
        guard::fingerprint(
            account,
            &envelope(project, model, request_id, session_id, contents),
        )
    };
    let base = key(
        "conn-1",
        "proj-1",
        "gemini-3-flash",
        "agent/a/1/b/2",
        "-1",
        contents,
    )
    .expect("fingerprint of a valid envelope");
    assert_eq!(
        key(
            "conn-1",
            "proj-1",
            "gemini-3-flash",
            "agent/a/99/c/9",
            "-777",
            contents
        ),
        Some(base.clone()),
        "per-call ids changed the key"
    );
    assert_eq!(
        key(
            "conn-1",
            "proj-2",
            "gemini-3-flash",
            "agent/a/1/b/2",
            "-1",
            contents
        ),
        Some(base.clone()),
        "project changed the key"
    );
    assert_ne!(
        key(
            "conn-2",
            "proj-1",
            "gemini-3-flash",
            "agent/a/1/b/2",
            "-1",
            contents
        ),
        Some(base.clone()),
        "a different account must not share the key"
    );
    assert_ne!(
        key(
            "conn-1",
            "proj-1",
            "gemini-3-pro",
            "agent/a/1/b/2",
            "-1",
            contents
        ),
        Some(base.clone()),
        "a different model must not share the key"
    );
    assert_ne!(
        key(
            "conn-1",
            "proj-1",
            "gemini-3-flash",
            "agent/a/1/b/2",
            "-1",
            r#"[{"role":"user","parts":[{"text":"other"}]}]"#
        ),
        Some(base),
        "different contents must not share the key"
    );
    assert_eq!(guard::fingerprint("conn-1", b"not json"), None);
}

#[tokio::test]
async fn antigravity_refusal_escalating_block_and_replay() {
    // go: internal/proxy/antigravity429_guard_test.go::TestAntigravityRefusal_EscalatingBlockAndReplay
    let _serial = SERIAL.lock().await;
    guard::reset();

    guard::remember_refusal("k", 0);
    let first =
        guard::active_refusal("k").expect("refusal not active right after it was remembered");
    assert_eq!(first.strikes, 1);
    assert!(
        (100_000..=120_000).contains(&first.remaining_ms),
        "remaining = {}ms, want ~120000ms (2 min base)",
        first.remaining_ms
    );

    guard::remember_refusal("k", 0);
    let second = guard::active_refusal("k").expect("second strike active");
    assert_eq!(second.strikes, 2);
    assert!(
        (220_000..=240_000).contains(&second.remaining_ms),
        "remaining = {}ms, want ~240000ms (doubled block)",
        second.remaining_ms
    );

    guard::remember_refusal("hint", 5_000);
    let hinted = guard::active_refusal("hint").expect("hinted refusal active");
    assert!(
        (4_000..=5_000).contains(&hinted.remaining_ms),
        "hinted remaining = {}ms",
        hinted.remaining_ms
    );
    guard::remember_refusal("capped", 31 * 60 * 1000);
    let capped = guard::active_refusal("capped").expect("capped refusal active");
    assert!(
        capped.remaining_ms <= 30 * 60 * 1000,
        "capped remaining = {}ms",
        capped.remaining_ms
    );

    let body = guard::replay_body(first);
    assert!(
        String::from_utf8_lossy(&body).contains(guard::REPLAY_MARKER),
        "replay body lacks the marker"
    );
    let envelope: Value =
        serde_json::from_slice(&body).expect("replay body is the Google error shape");
    assert_eq!(envelope["error"]["code"], 429);
    assert_eq!(envelope["error"]["status"], "RESOURCE_EXHAUSTED");
    assert!(
        envelope["error"]["message"]
            .as_str()
            .unwrap()
            .contains("for another"),
        "replay message must state the remaining block"
    );
}

#[test]
fn antigravity_retry_after_hint() {
    // go: internal/proxy/antigravity429_guard_test.go::TestAntigravityRetryAfterHint
    let mut headers = http::HeaderMap::new();
    assert_eq!(
        guard::retry_after_hint_ms(&headers),
        0,
        "absent Retry-After"
    );
    headers.insert("retry-after", "30".parse().unwrap());
    assert_eq!(guard::retry_after_hint_ms(&headers), 30_000);
    headers.insert(
        "retry-after",
        "Wed, 21 Oct 2015 07:28:00 GMT".parse().unwrap(),
    );
    assert_eq!(
        guard::retry_after_hint_ms(&headers),
        0,
        "HTTP-date Retry-After is not a hint"
    );
}

#[test]
fn antigravity_429_attempt_budget_env_clamp() {
    // go: internal/proxy/antigravity429_guard_test.go::TestAntigravity429AttemptBudget_EnvClamp
    for (raw, want) in [
        ("", 2),
        ("0", 2),
        ("abc", 2),
        ("1", 1),
        ("5", 5),
        ("99", 12),
    ] {
        assert_eq!(
            guard::parse_attempt_budget(raw),
            want,
            "ANTIGRAVITY_MAX_429_ATTEMPTS={raw:?}"
        );
    }
}

#[test]
fn antigravity_429_budget_spend() {
    // go: internal/proxy/antigravity429_guard_test.go::TestAntigravity429Budget_Spend
    let mut budget = guard::Budget::new(2);
    assert!(budget.spend(), "first 429 must allow the one retry");
    assert!(!budget.spend(), "second 429 must exhaust the budget");
    assert!(
        !guard::Budget::new(1).spend(),
        "max 1 must forbid any retry"
    );
}

#[tokio::test]
async fn forward_gemini_identical_resend_after_bare_429_answered_locally() {
    // go: internal/proxy/antigravity429_guard_test.go::TestForwardGemini_IdenticalResendAfterBare429AnsweredLocally
    let _serial = SERIAL.lock().await;
    guard::reset();
    let server = mock(|_, _| Reply::new(429, BARE_429).header("retry-after", "120")).await;
    let mut lane = call(&server.url, "proj-1", "gemini-3-flash");
    lane.connection_id = "conn-replay";
    let body = hello("You are a helpful assistant.");

    let failure = expect_upstream(forward(&lane, &body).await);
    assert_eq!(failure.status, 429);
    assert_eq!(server.hits(), 2, "the call plus one re-send");

    let replay = expect_upstream(forward(&lane, &body).await);
    assert!(
        replay.local,
        "no account was exercised, so none may be cooled"
    );
    assert_eq!(
        replay.status, 400,
        "request-scoped verdict, like upstream parseError"
    );
    assert!(String::from_utf8_lossy(&replay.body).contains(guard::REPLAY_MARKER));
    assert_eq!(server.hits(), 2, "zero new upstream calls for the re-send");
}

#[tokio::test]
async fn forward_gemini_bare_429_budget_cap_stops_retry() {
    // go: internal/proxy/antigravity429_guard_test.go::TestForwardGemini_Bare429BudgetCapStopsRetry
    let _serial = SERIAL.lock().await;
    guard::reset();
    let server = mock_fixed(429, BARE_429).await;
    let mut lane = call(&server.url, "proj-1", "gemini-3-flash");
    lane.connection_id = "conn-budget";
    lane.max_429_attempts = guard::parse_attempt_budget("1");
    let failure = expect_upstream(forward(&lane, &hello("sys")).await);
    assert_eq!(failure.status, 429);
    assert_eq!(server.hits(), 1, "budget exhausted by the first 429");
}

#[tokio::test]
async fn forward_gemini_explicit_quota_429_leaves_no_refusal() {
    // go: internal/proxy/antigravity429_guard_test.go::TestForwardGemini_ExplicitQuota429LeavesNoRefusal
    let _serial = SERIAL.lock().await;
    guard::reset();
    let server = mock_fixed(429, QUOTA_429).await;
    let mut lane = call(&server.url, "proj-1", "gemini-3-flash");
    lane.connection_id = "conn-quota";
    for attempt in 1..=2 {
        let failure = expect_upstream(forward(&lane, &hello("sys")).await);
        assert_eq!(failure.status, 429, "call {attempt}");
        assert!(
            !failure.local,
            "call {attempt} must not be served from a local refusal"
        );
    }
    assert_eq!(
        server.hits(),
        2,
        "no refusal block for an explicit quota 429"
    );
}

#[tokio::test]
async fn forward_gemini_gemini_cli_unaffected_by_refusal_replay() {
    // go: internal/proxy/antigravity429_guard_test.go::TestForwardGemini_GeminiCLIUnaffectedByRefusalReplay
    let _serial = SERIAL.lock().await;
    guard::reset();
    let server = mock(|_, _| Reply::new(429, BARE_429).header("retry-after", "120")).await;
    let base = format!("{}/v1internal", server.url);
    let mut lane = call(&base, "proj-1", "gemini-3-flash");
    lane.cli = true;
    lane.connection_id = "conn-cli";
    for attempt in 1..=2 {
        let failure = expect_upstream(
            forward(
                &lane,
                &json!({"model":"gemini-3-flash","messages":[{"role":"user","content":"hello"}]}),
            )
            .await,
        );
        assert!(
            failure.status == 429 && !failure.local,
            "call {attempt}: want a plain upstream 429"
        );
    }
    assert_eq!(server.hits(), 2, "gemini-cli is outside the guard");
}

#[tokio::test]
async fn antigravity_refusal_memory_cap() {
    // go: internal/proxy/antigravity429_guard_test.go::TestAntigravityRefusal_MemoryCap
    let _serial = SERIAL.lock().await;
    guard::reset();
    for index in 0..guard::MAX_ENTRIES + 20 {
        guard::remember_refusal(&format!("key-{index}"), 60_000);
    }
    assert!(
        guard::size() <= guard::MAX_ENTRIES,
        "refusal map size = {}",
        guard::size()
    );
}

// ---- gemini_continuation_test.go ----

#[test]
fn inject_gemini_continuation_token() {
    // go: internal/proxy/gemini_continuation_test.go::TestInjectGeminiContinuationToken
    let envelope = br#"{"project":"proj","model":"gemini-4-hydrogen-high","request":{"contents":[{"role":"user","parts":[{"text":"prove it"}]}],"generationConfig":{"maxOutputTokens":262144},"thoughtSignature":{"z":1,"a":2}}}"#;
    let got = String::from_utf8(inject_continuation_token(envelope, "tok1")).unwrap();
    for want in [
        r#""project":"proj""#,
        r#""thoughtSignature":{"z":1,"a":2}"#,
        r#""continuationToken":"tok1""#,
    ] {
        assert!(
            got.contains(want),
            "hop body = {got}, want it to contain {want}"
        );
    }
    let parsed: Value = serde_json::from_str(&got).unwrap();
    assert_eq!(parsed["request"]["continuationToken"], "tok1");
    assert_eq!(
        parsed["request"]["contents"].as_array().map(Vec::len),
        Some(1)
    );

    // A plain Gemini body (no envelope) takes the token at the top level.
    let plain = br#"{"contents":[{"role":"user","parts":[{"text":"prove it"}]}]}"#;
    let got = String::from_utf8(inject_continuation_token(plain, "tok2")).unwrap();
    assert!(
        got.contains(r#""continuationToken":"tok2""#),
        "plain hop body = {got}"
    );

    // No token and an unparseable body leave the request untouched.
    assert_eq!(inject_continuation_token(envelope, ""), envelope);
    assert_eq!(inject_continuation_token(b"not json", "tok1"), b"not json");
}

#[tokio::test]
async fn forward_gemini_continuation_sends_the_token() {
    // go: internal/proxy/gemini_continuation_test.go::TestForwardGeminiContinuationSendsTheToken
    let server = mock(|_, _| {
        Reply::new(200, "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"next\"}]}}]}\n\n")
            .header("content-type", "text/event-stream")
    })
    .await;
    let mut lane = call(&server.url, "proj", "gemini-4-hydrogen-high");
    lane.api_key = "key";
    lane.stream = true;
    let body = json!({"model":"gemini-4-hydrogen-high","messages":[{"role":"user","content":"prove it"}],"max_tokens":262144});
    let (response, _) = forward_gemini_continuation(&crate::relay::EgressClient::direct(reqwest::Client::new()), &lane, &body, "tok1")
        .await
        .expect("ForwardGeminiContinuation");
    let sent = &server.requests()[0];
    assert_eq!(sent.json()["request"]["continuationToken"], "tok1");
    assert!(
        sent.path.contains("streamGenerateContent"),
        "hop URL = {}",
        sent.path
    );
    let relayed: Bytes = response.bytes().await.unwrap();
    assert!(
        String::from_utf8_lossy(&relayed).contains("next"),
        "hop response body = {relayed:?}"
    );
}

// ---- gemini_debug_dump_test.go ----

const TMP_DUMP_PATHS: [&str; 2] = ["/tmp/busbar-gemini-400.json", "/tmp/busbar-ag-debug.json"];
const INVALID_ARGUMENT_400: &str =
    r#"{"error":{"status":"INVALID_ARGUMENT","message":"items.items: missing field."}}"#;

/// Never clear shared paths. Even a dangling link can belong to someone else.
fn require_no_tmp_dump(phase: &str) {
    for path in TMP_DUMP_PATHS {
        assert!(
            std::fs::symlink_metadata(path).is_err(),
            "{path} must be absent {phase} a 400"
        );
    }
}

async fn require_gemini_400(error_body: &'static str) {
    let server = mock_fixed(400, error_body).await;
    let body =
        json!({"model":"gemini-3.8-flash-medium","messages":[{"role":"user","content":"hi"}]});
    let failure = expect_upstream(
        forward(
            &call(&server.url, "proj-1", "gemini-3.8-flash-medium"),
            &body,
        )
        .await,
    );
    assert_eq!(failure.status, 400);
}

#[tokio::test]
async fn forward_gemini_400_writes_no_tmp_file() {
    // go: internal/proxy/gemini_debug_dump_test.go::TestForwardGemini400WritesNoTmpFile
    let _serial = SERIAL.lock().await;
    for error_body in [
        INVALID_ARGUMENT_400,
        r#"{"error":{"status":"INVALID_ARGUMENT","message":"thought signature is missing"}}"#,
    ] {
        require_no_tmp_dump("before");
        require_gemini_400(error_body).await;
        require_no_tmp_dump("after");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn forward_gemini_400_symlink_target_untouched() {
    // go: internal/proxy/gemini_debug_dump_test.go::TestForwardGemini400SymlinkTargetUntouched
    let _serial = SERIAL.lock().await;
    require_no_tmp_dump("before");
    let scratch_dir = tempfile::tempdir().unwrap();
    let scratch = scratch_dir.path().join("victim");
    std::fs::write(&scratch, "original").unwrap();
    let victim = Path::new(TMP_DUMP_PATHS[0]);
    std::os::unix::fs::symlink(&scratch, victim).expect("symlink in /tmp");
    let cleanup = scopeguard_remove(victim);

    require_gemini_400(INVALID_ARGUMENT_400).await;
    assert_eq!(
        std::fs::read_to_string(&scratch).unwrap(),
        "original",
        "symlink target was overwritten by the 400 path"
    );
    drop(cleanup);
}

struct RemoveOnDrop<'a>(&'a Path);

impl Drop for RemoveOnDrop<'_> {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.0);
    }
}

fn scopeguard_remove(path: &Path) -> RemoveOnDrop<'_> {
    RemoveOnDrop(path)
}

// ---- gemini_model_path_test.go ----

#[tokio::test]
async fn forward_gemini_model_stays_one_segment() {
    // go: internal/proxy/gemini_model_path_test.go::TestForwardGeminiModelStaysOneSegment
    let server = mock_fixed(
        200,
        r#"{"candidates":[{"content":{"parts":[{"text":"ok"}]}}]}"#,
    )
    .await;
    let mut lane = call(&server.url, "", "synthetic/model-v1");
    lane.api_key = "fake-key";
    let body = json!({"model":"synthetic/model-v1","messages":[{"role":"user","content":"hi"}]});
    forward(&lane, &body).await.expect("ForwardGemini");
    assert_eq!(server.hits(), 1);
    let sent = &server.requests()[0];
    assert_eq!(
        sent.path,
        "/v1beta/models/synthetic%2Fmodel-v1:generateContent"
    );
    assert_eq!(sent.query, "");
}

#[tokio::test]
async fn forward_gemini_refuses_dot_model() {
    // go: internal/proxy/gemini_model_path_test.go::TestForwardGeminiRefusesDotModel
    let server = mock_fixed(200, "{}").await;
    for model in ["", ".", ".."] {
        let lane = call(&server.url, "", model);
        let body = json!({"model":model,"messages":[{"role":"user","content":"hi"}]});
        let failure = expect_upstream(forward(&lane, &body).await);
        assert_eq!(failure.status, 422, "model {model:?}");
        assert!(
            String::from_utf8_lossy(&failure.body).contains("model must not be empty"),
            "model {model:?}: {:?}",
            failure.body
        );
    }
    assert_eq!(server.hits(), 0, "refused before dialing");
}

/// An Antigravity id that names a tier keeps it, and the effort sent with it does not contradict it.
#[test]
fn a_tiered_antigravity_model_keeps_the_promoted_effort() {
    for (model, effort, wire, level) in [
        ("gemini-4-hydrogen-xhigh", "xhigh", "gemini-4-hydrogen-xhigh", Some("XHIGH")),
        ("gemini-4-hydrogen-xhigh", "max", "gemini-4-hydrogen-xhigh", Some("XHIGH")),
        ("gemini-4-hydrogen-xhigh", "low", "gemini-4-hydrogen-xhigh", Some("LOW")),
        ("gemini-4-hydrogen-high", "xhigh", "gemini-4-hydrogen-high", Some("HIGH")),
        ("gemini-4-hydrogen", "xhigh", "gemini-4-hydrogen-xhigh", Some("XHIGH")),
        ("gemini-4-hydrogen", "high", "gemini-4-hydrogen-high", Some("HIGH")),
        ("gemini-4-argon", "xhigh", "gemini-4-argon-high", Some("HIGH")),
        ("gemini-4-neon-xhigh", "xhigh", "gemini-4-neon-xhigh", None),
        ("claude-opus-5-5-max", "max", "claude-opus-5-5-max", None),
    ] {
        let mut request = hello("s");
        request["model"] = json!(model);
        request["reasoning_effort"] = json!(effort);
        let (sent, _) = crate::gemini_lane::native_request_body(&call("http://x", "proj", model), &request).unwrap();
        let sent: Value = serde_json::from_slice(&sent).unwrap();
        assert_eq!(sent["model"], wire, "{model} {effort}");
        if let Some(level) = level {
            assert_eq!(sent.pointer("/request/generationConfig/thinkingConfig/thinkingLevel"), Some(&json!(level)), "{model} {effort}");
        }
    }
}
