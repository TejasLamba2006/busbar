//! Go `log_omit_test.go`, `logfailure_abort_test.go`, `logged_message_test.go`,
//! `persona_analytics_test.go`.

use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use busbar_chat::token_saver::{SaverOutcome, SaverRequest, apply_token_savers};
use busbar_chat::usage_log::{LogContext, UsageLogInfo, extract_messages_for_logging};
use busbar_db::SqlExt;
use busbar_tokensaver::TokenSaverConfig;
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::common::{Fixture, Reply, fixture, spawn_mock};

const PROMPT: &str = "top-secret-prompt-2691";
const RESPONSE: &str = "upstream-says-hi-2691";
const ERROR_BODY: &str = "upstream-blew-up-secret-2691";
const MARKER: &str = "[omitted by request]";
const CONN: &str = "conn-omit-2691";

fn flush(f: &Fixture) {
    assert!(f.state.usage_writer.flush(Duration::from_secs(5)), "usage writer did not drain");
}

/// Stands in for the provider with one answer and registers it as the deepseek connection the
/// request resolves to.
async fn omit_fixture(status: u16, body: &str) -> Fixture {
    let upstream = spawn_mock({
        let body = body.to_owned();
        move |_, _| Reply::json(status, &body)
    })
    .await;
    let f = fixture();
    f.upstream_conn("deepseek", CONN, 0, &upstream.url);
    // The mock must outlive the request; leak the handle into the fixture's lifetime.
    std::mem::forget(upstream);
    f
}

fn success_body() -> String {
    json!({
        "id": "resp-omit",
        "choices": [{"message": {"content": RESPONSE}}],
        "usage": {"prompt_tokens": 10, "completion_tokens": 5},
    })
    .to_string()
}

async fn post_omit(f: &Fixture, headers: &[(&str, &str)]) -> u16 {
    let body = json!({
        "model": "deepseek/deepseek-chat",
        "messages": [{"role": "user", "content": PROMPT}],
        "stream": false,
    });
    let mut request = Request::builder()
        .method("POST")
        .uri("/chat/completions")
        .header("content-type", "application/json");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response: Router = f.app();
    response
        .oneshot(request.body(Body::from(body.to_string())).expect("request"))
        .await
        .expect("route")
        .status()
        .as_u16()
}

/// The detail row this test's request wrote, filtered by the mock connection: a failing request
/// can also write a row for another connection, and that row must never satisfy the assertion.
fn stored_detail(f: &Fixture, status: &'static str) -> String {
    flush(f);
    f.db
        .with(move |c| {
            c.query_row(
                "SELECT data FROM requestDetails WHERE status = ? AND connectionId = ?",
                [status, CONN],
                |row| row.get::<_, String>(0),
            )
            .db()
        })
        .unwrap_or_else(|e| panic!("read {status} detail row: {e}"))
}

fn assert_usage_recorded(f: &Fixture) {
    flush(f);
    let (prompt, completion): (i64, i64) = f
        .db
        .with(|c| {
            c.query_row(
                "SELECT promptTokens, completionTokens FROM usageHistory WHERE provider = 'deepseek' AND connectionId = ?",
                [CONN],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .db()
        })
        .expect("usageHistory row missing for an omitted request");
    assert_eq!((prompt, completion), (10, 5), "usage accounting changed for an omitted request");
}

// go: internal/handlers/chat/log_omit_test.go::TestOmitRequestHeaderKeepsUsageAndSkipsRequestBody
#[tokio::test]
async fn omit_request_keeps_usage_and_skips_the_request_body() {
    let f = omit_fixture(200, &success_body()).await;
    assert_eq!(post_omit(&f, &[("Helicone-Omit-Request", "true")]).await, 200);
    assert_usage_recorded(&f);
    let data = stored_detail(&f, "success");
    assert!(!data.contains(PROMPT), "the request body stayed in the stored detail: {data}");
    assert!(data.contains(MARKER), "the omitted request is not marked: {data}");
    assert!(data.contains(RESPONSE), "Omit-Request dropped the response body too: {data}");
}

// go: internal/handlers/chat/log_omit_test.go::TestOmitResponseHeaderKeepsUsageAndSkipsResponseBody
#[tokio::test]
async fn omit_response_keeps_usage_and_skips_the_response_body() {
    let f = omit_fixture(200, &success_body()).await;
    assert_eq!(post_omit(&f, &[("Helicone-Omit-Response", "true")]).await, 200);
    assert_usage_recorded(&f);
    let data = stored_detail(&f, "success");
    assert!(!data.contains(RESPONSE), "the response body stayed in the stored detail: {data}");
    assert!(data.contains(MARKER), "the omitted response is not marked: {data}");
    assert!(data.contains(PROMPT), "Omit-Response dropped the request body too: {data}");
}

// go: internal/handlers/chat/log_omit_test.go::TestOmitResponseHeaderOnFailureBlanksUpstreamErrorBody
#[tokio::test]
async fn omit_response_blanks_the_upstream_error_body_on_failure() {
    let f = omit_fixture(500, &json!({"error": {"message": ERROR_BODY}}).to_string()).await;
    post_omit(&f, &[("Helicone-Omit-Response", "true")]).await;
    let data = stored_detail(&f, "error");
    assert!(!data.contains(ERROR_BODY), "the upstream error body stayed in the stored detail: {data}");
    assert!(data.contains(MARKER), "the omitted failure response is not marked: {data}");
    assert!(data.contains(PROMPT), "Omit-Response dropped the request body too: {data}");
}

// go: internal/handlers/chat/log_omit_test.go::TestNoOmitHeadersLogNormally
#[tokio::test]
async fn without_omit_headers_both_bodies_are_logged() {
    let f = omit_fixture(200, &success_body()).await;
    assert_eq!(post_omit(&f, &[]).await, 200);
    let data = stored_detail(&f, "success");
    assert!(data.contains(PROMPT) && data.contains(RESPONSE), "{data}");
}

// go: internal/handlers/chat/log_omit_test.go::TestGarbageOmitHeaderValueLogsNormally
#[tokio::test]
async fn a_garbage_omit_value_fails_toward_logging() {
    let f = omit_fixture(200, &success_body()).await;
    let status = post_omit(
        &f,
        &[("Helicone-Omit-Request", "please"), ("Helicone-Omit-Response", "1.0")],
    )
    .await;
    assert_eq!(status, 200);
    let data = stored_detail(&f, "success");
    assert!(data.contains(PROMPT) && data.contains(RESPONSE), "{data}");
}

// go: internal/handlers/chat/log_omit_test.go::TestObservabilityOffWinsOverOmitHeaders
#[tokio::test]
async fn observability_off_wins_over_the_omit_headers() {
    let f = omit_fixture(200, &success_body()).await;
    f.repo
        .update_settings_raw(&serde_json::Map::from_iter([(
            "observabilityMode".to_owned(),
            json!("off"),
        )]))
        .expect("observabilityMode");
    let status = post_omit(
        &f,
        &[("Helicone-Omit-Request", "true"), ("Helicone-Omit-Response", "true")],
    )
    .await;
    assert_eq!(status, 200);
    flush(&f);
    let count: i64 = f
        .db
        .with(|c| c.query_row("SELECT COUNT(*) FROM requestDetails", [], |r| r.get(0)).db())
        .expect("count details");
    assert_eq!(count, 0, "observability off wrote {count} detail rows despite the headers");
    assert_usage_recorded(&f);
}

fn failure_info(provider: &str, model: &str, endpoint: &str) -> UsageLogInfo {
    UsageLogInfo {
        provider: provider.into(),
        model: model.into(),
        connection_id: "conn-1".into(),
        endpoint: endpoint.into(),
        ..UsageLogInfo::default()
    }
}

fn log_failure(f: &Fixture, canceled: bool, info: &UsageLogInfo, error: &busbar_core::Error) -> String {
    let body = format!(
        r#"{{"model":"{}","messages":[{{"role":"user","content":"hello"}}]}}"#,
        info.model
    );
    f.state.log_failure(
        &LogContext { client_canceled: canceled, ..LogContext::default() },
        info,
        &busbar_core::Usage { prompt_tokens: 7, ..busbar_core::Usage::default() },
        error,
        42,
        body.as_bytes(),
        "",
    );
    flush(f);
    f.db
        .with(|c| {
            c.query_row("SELECT data FROM requestDetails WHERE status = 'error'", [], |row| {
                row.get::<_, String>(0)
            })
            .db()
        })
        .expect("read detail")
}

// go: internal/handlers/chat/logfailure_abort_test.go::TestLogFailureRecordsClientAbortAs499
#[test]
fn a_client_abort_is_recorded_as_499() {
    let f = fixture();
    let data = log_failure(
        &f,
        true,
        &failure_info("openai", "gpt-test", "/v1/chat/completions"),
        &busbar_core::Error::Upstream {
            status: 502,
            body: r#"{"error":{"message":"upstream error: context canceled"}}"#.into(),
        },
    );
    assert!(data.contains(r#""status":499"#), "client abort recorded as {data}, want the 499 the response carries");
    assert!(!data.contains(r#""status":502"#), "client abort recorded as 502: {data}");
}

// go: internal/handlers/chat/logfailure_abort_test.go::TestLogFailureClientCancelUsesReadableMessage
#[test]
fn a_client_cancel_uses_a_readable_message() {
    let f = fixture();
    let data = log_failure(
        &f,
        true,
        &failure_info("antigravity", "gemini-4-hydrogen-medium", "/v1/messages"),
        &busbar_core::Error::Transport("context canceled".into()),
    );
    assert!(data.contains(r#""status":499"#), "client abort recorded as {data}, want 499");
    assert!(
        data.contains(r#""error":"client canceled request""#),
        "client abort error message = {data}, want client canceled request"
    );
}

// go: internal/handlers/chat/logfailure_abort_test.go::TestLogFailureKeepsUpstreamStatusOnLiveRequest
#[test]
fn a_live_request_keeps_its_upstream_status() {
    let f = fixture();
    let data = log_failure(
        &f,
        false,
        &failure_info("openai", "gpt-test", "/v1/chat/completions"),
        &busbar_core::Error::Upstream {
            status: 429,
            body: r#"{"error":{"message":"rate limited"}}"#.into(),
        },
    );
    assert!(data.contains(r#""status":429"#), "upstream failure recorded as {data}, want the 429");
}

// go: internal/handlers/chat/logged_message_test.go::TestLoggedMessagesKeepTheStoredShape
#[test]
fn logged_messages_keep_the_stored_shape() {
    let body = json!({"messages": [
        {"role": "user", "content": "hello"},
        {"role": "assistant", "content": "calling", "tool_calls": [{
            "id": "call_1",
            "function": {"name": "terminal", "arguments": "{\"command\":\"grep socketFile\"}"},
        }]},
        {"role": "tool", "content": "some output", "tool_call_id": "call_1"},
    ]});
    let got = serde_json::to_string(&extract_messages_for_logging(body.to_string().as_bytes()))
        .expect("marshal");
    let want = concat!(
        r#"[{"role":"user","content":"hello"},"#,
        r#"{"role":"assistant","content":"calling","tool_calls":"terminal#ddaf9be9"},"#,
        r#"{"role":"tool","content":"some output"}]"#
    );
    assert_eq!(got, want, "the stored messages changed shape");
}

// go: internal/handlers/chat/persona_analytics_test.go::TestRecordPersonaInjectionCoversTokenTotals
#[test]
fn a_persona_prompt_is_booked_into_the_token_totals() {
    // (name, orig, saved, before_len, after_len, want_orig, want_saved)
    for (name, orig, saved, before, after, want_orig, want_saved) in [
        ("injection adds tokens and costs the saving", 100, 40, 400, 800, 200, 0),
        ("a body that only grew is booked as growth", 0, 0, 0, 1200, 300, 0),
        ("a smaller body is not a persona injection", 100, 40, 800, 400, 100, 40),
        ("a sub-token change is not booked", 100, 40, 400, 403, 100, 40),
    ] {
        let mut outcome = SaverOutcome { orig_tokens: orig, saved_tokens: saved, ..Default::default() };
        outcome.persona(before, after);
        assert_eq!(outcome.orig_tokens, want_orig, "{name}: orig");
        assert_eq!(outcome.saved_tokens, want_saved, "{name}: saved");
    }
}

async fn persona_outcome(personas: &[&str]) -> (Value, SaverOutcome) {
    let config = TokenSaverConfig::new(false, false, false);
    for persona in personas {
        match *persona {
            "caveman" => config.set_caveman(true, None),
            "ponytail" => config.set_ponytail(true, None),
            _ => config.set_adhd(true, None),
        }
    }
    let mut body = json!({"messages": [{"role": "user", "content": "hello"}]});
    let outcome = apply_token_savers(&config, &mut body, SaverRequest::default()).await;
    (body, outcome)
}

// go: internal/handlers/chat/persona_analytics_test.go::TestApplyTokenSaversPersonaStackCountsEachPromptOnce
#[tokio::test]
async fn a_persona_stack_counts_each_prompt_once() {
    let original = json!({"messages": [{"role": "user", "content": "hello"}]}).to_string().len();
    let grew = |body: &Value| (body.to_string().len() - original) / 4;

    let (stacked_body, stacked) = persona_outcome(&["caveman", "ponytail", "adhd"]).await;
    assert!(stacked_body.to_string().len() > original, "expected the personas to add prompts");
    let want = grew(&stacked_body);
    assert!(
        stacked.orig_tokens == want || stacked.orig_tokens + 1 == want,
        "origTokens = {}, want {want}",
        stacked.orig_tokens
    );
    assert_eq!(stacked.saved_tokens, 0, "a persona prompt compresses nothing");

    let (single_body, single) = persona_outcome(&["caveman"]).await;
    let want = grew(&single_body);
    assert!(
        single.orig_tokens == want || single.orig_tokens + 1 == want,
        "single persona origTokens = {}, want {want}",
        single.orig_tokens
    );
    assert!(
        single.orig_tokens < stacked.orig_tokens,
        "single persona origTokens = {} did not come in under the stack ({}); the baseline is frozen",
        single.orig_tokens,
        stacked.orig_tokens
    );
}
