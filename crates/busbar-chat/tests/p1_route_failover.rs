mod common;

use common::{Reply, call, chat, fixture, spawn_mock};
use serde_json::json;

fn empty_sse() -> Reply {
    Reply::json(
        200,
        "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\ndata: [DONE]\n\n",
    )
    .header("content-type", "text/event-stream")
}

fn answer_sse(content: &str) -> Reply {
    Reply::json(
        200,
        &format!("data: {{\"choices\":[{{\"delta\":{{\"role\":\"assistant\",\"content\":\"{content}\"}}}}]}}\n\ndata: [DONE]\n\n"),
    )
    .header("content-type", "text/event-stream")
}

// go: internal/handlers/chat/empty_success_test.go::TestHandleChatCompletions_ComboMovesOnFromEmpty200
#[tokio::test]
async fn combo_moves_on_from_empty_200() {
    let empty = spawn_mock(|_, _| Reply::json(200, "")).await;
    let serving = spawn_mock(|_, _| Reply::ok("answered by the second model")).await;
    let f = fixture();
    f.upstream_conn("openai", "p1-empty", 0, &empty.url);
    f.upstream_conn("deepseek", "p1-serving", 1, &serving.url);
    f.combo(
        "p1-empty-200",
        &["openai/gpt-4o", "deepseek/deepseek-chat"],
        "fallback",
    );

    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("p1-empty-200")).await;
    assert_eq!(status.as_u16(), 200, "{body}");
    assert!(body.contains("answered by the second model"), "{body}");
    assert_eq!((empty.hits(), serving.hits()), (1, 1));
}

// go: internal/handlers/chat/empty_success_test.go::TestHandleChatCompletions_ComboMovesOnFromHTML200WhileStreaming
#[tokio::test]
async fn combo_streaming_moves_on_from_html_200() {
    let html = spawn_mock(|_, _| Reply::json(200, "<html>proxy error</html>")).await;
    let serving = spawn_mock(|_, _| answer_sse("healthy stream answer")).await;
    let f = fixture();
    f.upstream_conn("openai", "p1-html", 0, &html.url);
    f.upstream_conn("deepseek", "p1-stream", 1, &serving.url);
    f.combo(
        "p1-html-200",
        &["openai/gpt-4o", "deepseek/deepseek-chat"],
        "fallback",
    );

    let (status, _, body) = call(
        &f.app(),
        "/chat/completions",
        &json!({"model":"p1-html-200","stream":true,"messages":[{"role":"user","content":"hello"}]}),
    )
    .await;
    assert_eq!(status.as_u16(), 200, "{body}");
    assert!(body.contains("healthy stream answer"), "{body}");
    assert_eq!((html.hits(), serving.hits()), (1, 1));
}

// go: internal/handlers/chat/empty_success_test.go::TestHandleChatCompletions_ComboAllEmpty200Fails
#[tokio::test]
async fn combo_with_only_empty_200_answers_fails() {
    let first = spawn_mock(|_, _| Reply::json(200, "")).await;
    let second = spawn_mock(|_, _| Reply::json(200, " ")).await;
    let f = fixture();
    f.upstream_conn("openai", "p1-empty-a", 0, &first.url);
    f.upstream_conn("deepseek", "p1-empty-b", 1, &second.url);
    f.combo(
        "p1-all-empty",
        &["openai/gpt-4o", "deepseek/deepseek-chat"],
        "fallback",
    );

    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("p1-all-empty")).await;
    assert!(status.is_server_error(), "status={status}: {body}");
    assert_eq!((first.hits(), second.hits()), (1, 1));
}

// go: internal/handlers/chat/combo_stream_failover_test.go::TestHandleChatCompletions_ComboStreamingZeroContentFailover
#[tokio::test]
async fn combo_streaming_zero_content_fails_over() {
    let empty = spawn_mock(|_, _| empty_sse()).await;
    let serving = spawn_mock(|_, _| answer_sse("hello from model B")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "p1-zero", 0, &empty.url);
    f.upstream_conn("groq", "p1-content", 1, &serving.url);
    f.combo(
        "p1-stream-zero",
        &["deepseek/deepseek-chat", "groq/qwen3-32b"],
        "fallback",
    );

    let (status, _, body) = call(
        &f.app(),
        "/chat/completions",
        &json!({"model":"p1-stream-zero","stream":true,"messages":[{"role":"user","content":"hi"}]}),
    )
    .await;
    assert_eq!(status.as_u16(), 200, "{body}");
    assert!(body.contains("hello from model B"), "{body}");
    assert_eq!((empty.hits(), serving.hits()), (1, 1));
}

// go: internal/handlers/chat/fallback_test.go::TestHandleAccountFallback_503CapacityLocksCanonicalModel
#[tokio::test]
async fn account_fallback_503_capacity_locks_canonical_model() {
    let overloaded = spawn_mock(|_, _| Reply::json(503, r#"{"error":{"code":503,"message":"No capacity available for model gemini-3.7-flash-tiered on the server","status":"UNAVAILABLE","details":[{"reason":"MODEL_CAPACITY_EXHAUSTED"}]}}"#)).await;
    let f = fixture();
    f.upstream_conn("antigravity", "p1-overloaded", 0, &overloaded.url);
    let (status, _, body) = call(
        &f.app(),
        "/chat/completions",
        &chat("antigravity/gemini-3.7-flash-low"),
    )
    .await;
    assert_eq!(status.as_u16(), 503, "{body}");
    assert!(overloaded.hits() >= 1);
    assert!(
        f.repo
            .is_connection_model_locked("p1-overloaded", "gemini-3.7-flash-tiered")
            .expect("canonical lock check")
    );
}

// go: internal/handlers/chat/deprecation_failover_test.go::TestDeprecationFailoverWithSingleAccount
#[tokio::test]
async fn deprecated_model_error_is_returned_without_replaying_same_account() {
    let gone =
        spawn_mock(|_, _| Reply::json(404, r#"{"error":{"message":"model no longer available"}}"#))
            .await;
    let f = fixture();
    f.upstream_conn("openai", "p1-deprecated", 0, &gone.url);
    let (status, _, body) =
        call(&f.app(), "/chat/completions", &chat("openai/retired-model")).await;
    assert_eq!(status.as_u16(), 404, "{body}");
    assert_eq!(gone.hits(), 1);
}

// go: internal/handlers/chat/custom_json_test.go::TestCustomJSON_FailedAttemptIsNotReplayedOnAnotherAccount
#[tokio::test]
async fn custom_json_failed_operation_is_not_replayed() {
    let failed = spawn_mock(|_, _| Reply::json(502, r#"{"error":"business failure"}"#)).await;
    let spare = spawn_mock(|_, _| Reply::ok("must not be replayed")).await;
    let f = fixture();
    f.upstream_conn(
        "openai-compatible-custom-json-test",
        "p1-custom-a",
        0,
        &failed.url,
    );
    f.upstream_conn(
        "openai-compatible-custom-json-test",
        "p1-custom-b",
        1,
        &spare.url,
    );
    for id in ["p1-custom-a", "p1-custom-b"] {
        f.exec(
            "UPDATE providerConnections SET data = ? WHERE id = ?",
            vec![json!({"apiKey":format!("sk-{id}"),"providerSpecificData":{"apiType":"custom-json","baseUrl":failed.url,"prefix":"custom","customJson":{"responsePath":"answer"}}}).to_string(), id.into()],
        );
    }
    let (status, _, _) = call(
        &f.app(),
        "/chat/completions",
        &json!({"model":"openai-compatible-custom-json-test/custom-model","messages":[{"role":"user","content":"hi"}]}),
    )
    .await;
    assert_eq!(status.as_u16(), 502);
    assert_eq!(failed.hits(), 1);
    assert_eq!(spare.hits(), 0);
}

// go: internal/handlers/chat/responses_test.go::TestHandleResponses_ComboRotatesAndStaysInWireFormat
#[tokio::test]
async fn responses_combo_returns_response_wire_format() {
    let upstream = spawn_mock(|_, _| Reply::json(200, r#"{"id":"chatcmpl-1","object":"chat.completion","model":"gpt-4o","choices":[{"index":0,"message":{"role":"assistant","content":"responses fallback"},"finish_reason":"stop"}],"usage":{"prompt_tokens":2,"completion_tokens":1}}"#)).await;
    let f = fixture();
    f.upstream_conn("openai", "p1-responses", 0, &upstream.url);
    f.combo("p1-responses", &["openai/gpt-4o"], "fallback");

    let (status, _, body) = call(
        &f.app(),
        "/responses",
        &json!({"model":"p1-responses","input":"hello"}),
    )
    .await;
    assert_eq!(status.as_u16(), 200, "{body}");
    let response: serde_json::Value = serde_json::from_str(&body).expect("responses JSON");
    assert_eq!(response["object"], "response");
    assert_eq!(upstream.hits(), 1);
}
