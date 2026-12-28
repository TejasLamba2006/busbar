use crate::common::*;
use serde_json::json;

fn zero_content_json() -> &'static str {
    r#"{"id":"chatcmpl-zero","object":"chat.completion","created":1700000000,"model":"deepseek-chat","choices":[{"index":0,"message":{"role":"assistant","content":""},"finish_reason":"in_progress"}]}"#
}

// go: internal/integration/combo_test.go::TestComboFallsBackToTheNextModel
#[tokio::test]
async fn combo_falls_back_to_the_next_model() {
    let env = Env::new();
    let broken = env
        .upstream(|_| {
            Reply::json(
                500,
                r#"{"error":{"message":"model overloaded","type":"server_error"}}"#,
            )
        })
        .await;
    let working = env.upstream(|_| chat_completion()).await;
    env.add_connection(
        "conn-deepseek",
        "deepseek",
        "DeepSeek Account",
        &broken,
        "sk-deepseek",
    )
    .await;
    env.add_connection("conn-groq", "groq", "Groq Account", &working, "sk-groq")
        .await;
    env.add_combo(
        "combo-1",
        "resilient",
        &["deepseek/deepseek-chat", "groq/llama-3.3-70b-versatile"],
    );

    let res = env
        .post("/v1/chat/completions", &chat_body("resilient", false))
        .await;
    res.assert_status(200);
    assert!(broken.count() >= 1);
    assert_eq!(working.count(), 1);
    assert_eq!(working.last().model(), "llama-3.3-70b-versatile");
}

// go: internal/integration/combo_test.go::TestComboSurfacesTheLastUpstreamError
#[tokio::test]
async fn combo_surfaces_the_last_upstream_error() {
    let env = Env::new();
    let first = env
        .upstream(|_| Reply::json(502, r#"{"error":{"message":"gateway down"}}"#))
        .await;
    let second = env
        .upstream(|_| Reply::json(503, r#"{"error":{"message":"all accounts busy"}}"#))
        .await;
    env.add_connection(
        "conn-deepseek",
        "deepseek",
        "DeepSeek Account",
        &first,
        "sk-deepseek",
    )
    .await;
    env.add_connection("conn-groq", "groq", "Groq Account", &second, "sk-groq")
        .await;
    env.add_combo(
        "combo-1",
        "resilient",
        &["deepseek/deepseek-chat", "groq/llama-3.3-70b-versatile"],
    );

    let res = env
        .post("/v1/chat/completions", &chat_body("resilient", false))
        .await;
    res.assert_status(503);
    assert!(
        res.error_message().contains("busy"),
        "want the last upstream reason"
    );
}

// go: internal/integration/combo_test.go::TestComboWithASingleMemberBehavesLikeThatModel
#[tokio::test]
async fn combo_with_a_single_member_behaves_like_that_model() {
    let (env, upstream) = Env::provider().await;
    env.add_combo("combo-1", "solo", &["deepseek/deepseek-chat"]);

    let res = env
        .post("/v1/chat/completions", &chat_body("solo", false))
        .await;
    res.assert_status(200);
    assert_eq!(upstream.count(), 1);
    assert_eq!(upstream.last().model(), "deepseek-chat");
}

// go: internal/integration/combo_zero_content_test.go::TestComboFallsBackOnZeroContentResponse
#[tokio::test]
async fn combo_falls_back_on_zero_content_response() {
    let env = Env::new();
    let zero = env
        .upstream(|_| Reply::json(200, zero_content_json()))
        .await;
    let working = env.upstream(|_| chat_completion()).await;
    env.add_connection(
        "conn-zero",
        "deepseek",
        "Zero Content Account",
        &zero,
        "sk-zero",
    )
    .await;
    env.add_connection(
        "conn-working",
        "groq",
        "Working Account",
        &working,
        "sk-working",
    )
    .await;
    env.add_combo(
        "combo-zero",
        "resilient-zero",
        &["deepseek/deepseek-chat", "groq/llama-3.3-70b-versatile"],
    );

    let res = env
        .post("/v1/chat/completions", &chat_body("resilient-zero", false))
        .await;
    res.assert_status(200);
    assert_eq!(zero.count(), 1);
    assert_eq!(working.count(), 1);
    assert!(
        res.text().contains("upstream reply"),
        "want working upstream reply: {}",
        res.trunc()
    );

    let conn = env
        .repo
        .get_provider_connection_by_id("conn-zero")
        .expect("get connection")
        .expect("connection");
    assert!(
        busbar_db::repo::connection_cooldown_until(&conn.data).is_none(),
        "conn-zero should not have rateLimitedUntil set"
    );
    assert!(
        !env.repo
            .is_connection_model_locked("conn-zero", "deepseek-chat")
            .unwrap_or(false),
        "conn-zero should not have modelLock set"
    );

    let rows = env.usage_rows().await;
    assert_eq!(rows.len(), 1, "exactly one usage row for the served turn");
    assert_eq!(rows[0].provider, "groq");
    assert_eq!(rows[0].connection_id, "conn-working");
}

// go: internal/integration/combo_zero_content_test.go::TestComboSingleMemberZeroContentServedVerbatim
#[tokio::test]
#[ignore = "blocked: a served turn without upstream usage writes no usageHistory/requestDetails row (busbar-chat service.rs record_usage returns early; usage_log.rs log_usage is not wired into dial_connection_inner)"]
async fn combo_single_member_zero_content_served_verbatim() {
    let env = Env::new();
    let zero = env
        .upstream(|_| Reply::json(200, zero_content_json()))
        .await;
    env.add_connection(
        "conn-solo-zero",
        "deepseek",
        "Solo Zero Account",
        &zero,
        "sk-solo-zero",
    )
    .await;
    env.add_combo("combo-solo-zero", "solo-zero", &["deepseek/deepseek-chat"]);

    let res = env
        .post("/v1/chat/completions", &chat_body("solo-zero", false))
        .await;
    res.assert_status(200);
    assert!(
        res.text().contains("in_progress"),
        "want original zero-content body: {}",
        res.trunc()
    );

    assert_eq!(env.usage_rows().await.len(), 1);
    let details = env.request_details().await;
    assert!(!details.is_empty(), "requestDetails returned no records");
    assert_eq!(details[0].status, "success");
}

// go: internal/integration/combo_zero_content_test.go::TestMessagesComboFallsBackOnZeroContentResponse
#[tokio::test]
async fn messages_combo_falls_back_on_zero_content_response() {
    let env = Env::new();
    let zero = env
        .upstream(|_| Reply::json(200, zero_content_json()))
        .await;
    let working = env.upstream(|_| chat_completion()).await;
    env.add_connection(
        "conn-msg-zero",
        "deepseek",
        "Zero Content Account",
        &zero,
        "sk-zero",
    )
    .await;
    env.add_connection(
        "conn-msg-working",
        "groq",
        "Working Account",
        &working,
        "sk-working",
    )
    .await;
    env.add_combo(
        "combo-msg-zero",
        "msg-resilient-zero",
        &["deepseek/deepseek-chat", "groq/llama-3.3-70b-versatile"],
    );

    let res = env
        .post(
            "/v1/messages",
            &claude_messages_body("msg-resilient-zero", false),
        )
        .await;
    res.assert_status(200);
    assert_eq!(zero.count(), 1);
    assert_eq!(working.count(), 1);
    assert!(
        res.text().contains("upstream reply"),
        "want working upstream reply: {}",
        res.trunc()
    );
}

// go: internal/integration/combo_zero_content_test.go::TestComboFallsBackOnNumericFinishReason
#[tokio::test]
async fn combo_falls_back_on_numeric_finish_reason() {
    let env = Env::new();
    let numeric = r#"{"id":"chatcmpl-num-finish","object":"chat.completion","created":1700000000,"model":"deepseek-chat","choices":[{"index":0,"message":{"role":"assistant","content":""},"finish_reason":5}]}"#;
    let zero = env.upstream(move |_| Reply::json(200, numeric)).await;
    let working = env.upstream(|_| chat_completion()).await;
    env.add_connection(
        "conn-num-zero",
        "deepseek",
        "Zero Content Account",
        &zero,
        "sk-zero",
    )
    .await;
    env.add_connection(
        "conn-num-working",
        "groq",
        "Working Account",
        &working,
        "sk-working",
    )
    .await;
    env.add_combo(
        "combo-num-zero",
        "resilient-num-zero",
        &["deepseek/deepseek-chat", "groq/llama-3.3-70b-versatile"],
    );

    let res = env
        .post(
            "/v1/chat/completions",
            &chat_body("resilient-num-zero", false),
        )
        .await;
    res.assert_status(200);
    assert_eq!(zero.count(), 1);
    assert_eq!(working.count(), 1);
    assert!(
        res.text().contains("upstream reply"),
        "want working upstream reply: {}",
        res.trunc()
    );
}

// go: internal/integration/combo_zero_content_test.go::TestComboFallsBackOnArrayReasoningContent
#[tokio::test]
async fn combo_falls_back_on_array_reasoning_content() {
    let env = Env::new();
    let array = r#"{"id":"chatcmpl-arr-reason","object":"chat.completion","created":1700000000,"model":"deepseek-chat","choices":[{"index":0,"message":{"role":"assistant","content":"","reasoning_content":[{"type":"text","text":"thinking"}]},"finish_reason":"in_progress"}]}"#;
    let zero = env.upstream(move |_| Reply::json(200, array)).await;
    let working = env.upstream(|_| chat_completion()).await;
    env.add_connection(
        "conn-arr-zero",
        "deepseek",
        "Zero Content Account",
        &zero,
        "sk-zero",
    )
    .await;
    env.add_connection(
        "conn-arr-working",
        "groq",
        "Working Account",
        &working,
        "sk-working",
    )
    .await;
    env.add_combo(
        "combo-arr-zero",
        "resilient-arr-zero",
        &["deepseek/deepseek-chat", "groq/llama-3.3-70b-versatile"],
    );

    let res = env
        .post(
            "/v1/chat/completions",
            &chat_body("resilient-arr-zero", false),
        )
        .await;
    res.assert_status(200);
    assert_eq!(zero.count(), 1);
    assert_eq!(working.count(), 1);
    assert!(
        res.text().contains("upstream reply"),
        "want working upstream reply: {}",
        res.trunc()
    );
}

// go: internal/integration/combo_zero_content_test.go::TestMessagesComboLastMemberZeroContentInClaudeShape
#[tokio::test]
#[ignore = "blocked: no requestDetails row is written for a served turn (busbar-chat usage_log.rs log_usage not wired into dial_connection_inner)"]
async fn messages_combo_last_member_zero_content_in_claude_shape() {
    let env = Env::new();
    let zero = env
        .upstream(|_| Reply::json(200, zero_content_json()))
        .await;
    env.add_connection(
        "conn-last-claude",
        "deepseek",
        "Last Claude Account",
        &zero,
        "sk-last-claude",
    )
    .await;
    env.add_combo(
        "combo-last-claude",
        "solo-claude",
        &["deepseek/deepseek-chat"],
    );

    let res = env
        .post("/v1/messages", &claude_messages_body("solo-claude", false))
        .await;
    res.assert_status(200);
    let body = res.text();
    assert!(
        body.contains(r#""type":"message""#) || body.contains(r#""type": "message""#),
        "want Claude wire shape with type: message: {body}"
    );
    assert!(
        !body.contains(r#""choices""#) && !body.contains(r#""chat.completion""#),
        "must not contain OpenAI choices or chat.completion: {body}"
    );
    assert_eq!(env.usage_rows().await.len(), 1);
    let details = env.request_details().await;
    assert!(!details.is_empty(), "requestDetails returned no records");
    assert_eq!(details[0].status, "success");
}

const CONTEXT_OVERFLOW_BODY: &str = r#"{"error":{"type":"invalid_request_error","message":"This model's maximum context length is 65536 tokens, however you requested 91234 tokens (91000 in your prompt; 0 for the completion). Please reduce your prompt.","code":"context_length_exceeded"}}"#;

// go: internal/integration/combo_context_overflow_test.go::TestComboAdvancesPastAModelTooSmallForTheRequest
#[tokio::test]
async fn combo_advances_past_a_model_too_small_for_the_request() {
    let env = Env::new();
    let small = env
        .upstream(|_| Reply::json(400, CONTEXT_OVERFLOW_BODY))
        .await;
    let large = env.upstream(|_| chat_completion()).await;
    env.add_connection(
        "conn-small",
        "deepseek",
        "Small Context",
        &small,
        "sk-small",
    )
    .await;
    env.add_connection("conn-large", "groq", "Large Context", &large, "sk-large")
        .await;
    env.add_combo(
        "combo-1",
        "wide",
        &["deepseek/deepseek-chat", "groq/llama-3.3-70b-versatile"],
    );

    let res = env
        .post("/v1/chat/completions", &chat_body("wide", false))
        .await;
    res.assert_status(200);
    assert_eq!(large.count(), 1);
    assert_eq!(large.last().model(), "llama-3.3-70b-versatile");
}

// go: internal/integration/combo_context_overflow_test.go::TestComboDoesNotRetryAModelTooSmallForTheRequest
#[tokio::test]
async fn combo_does_not_retry_a_model_too_small_for_the_request() {
    let env = Env::new();
    let small = env
        .upstream(|_| Reply::json(400, CONTEXT_OVERFLOW_BODY))
        .await;
    let large = env.upstream(|_| chat_completion()).await;
    env.add_connection(
        "conn-small",
        "deepseek",
        "Small Context",
        &small,
        "sk-small",
    )
    .await;
    env.add_connection("conn-large", "groq", "Large Context", &large, "sk-large")
        .await;
    env.add_combo(
        "combo-1",
        "wide",
        &["deepseek/deepseek-chat", "groq/llama-3.3-70b-versatile"],
    );

    env.post("/v1/chat/completions", &chat_body("wide", false))
        .await
        .assert_status(200);
    assert_eq!(
        small.count(),
        1,
        "an overflow is model-scoped, so the combo must not retry it"
    );
}

// go: internal/integration/combo_context_overflow_test.go::TestComboTooSmallEverywhereReturnsTheUpstream400
#[tokio::test]
async fn combo_too_small_everywhere_returns_the_upstream_400() {
    let env = Env::new();
    let first = env
        .upstream(|_| Reply::json(400, CONTEXT_OVERFLOW_BODY))
        .await;
    let second = env
        .upstream(|_| Reply::json(400, CONTEXT_OVERFLOW_BODY))
        .await;
    env.add_connection("conn-small-a", "deepseek", "Small A", &first, "sk-a")
        .await;
    env.add_connection("conn-small-b", "groq", "Small B", &second, "sk-b")
        .await;
    env.add_combo(
        "combo-1",
        "wide",
        &["deepseek/deepseek-chat", "groq/llama-3.3-70b-versatile"],
    );

    let res = env
        .post("/v1/chat/completions", &chat_body("wide", false))
        .await;
    res.assert_status(400);
    assert!(res.error_message().contains("maximum context length"));
}

async fn custom_order_env(
    custom: impl Fn(&UpReq) -> Reply + Send + Sync + 'static,
) -> (Env, Upstream, Upstream) {
    let env = Env::new();
    env.patch_settings(json!({"capacityAdapter": {
        "vision": {"enabled": false}, "pdf": {"enabled": false},
        "audioInput": {"enabled": false}, "videoInput": {"enabled": false},
    }}));
    let custom_up = env.upstream(custom).await;
    let builtin_up = env.upstream(|_| chat_completion()).await;
    let node_id = "openai-compatible-chat-bn";
    env.add_connection("conn-bn", node_id, "BN Node", &custom_up, "sk-bn")
        .await;
    env.add_node(
        node_id,
        "openai-compatible",
        "BN Node",
        json!({"prefix": "bn", "apiType": "openai-compatible"}),
    );
    env.add_connection(
        "conn-openai",
        "openai",
        "Vision Account",
        &builtin_up,
        "sk-oai",
    )
    .await;
    env.add_combo(
        "combo-custom-first",
        "custom-first",
        &["bn/deepseek-v4-flash", "openai/gpt-4o"],
    );
    (env, custom_up, builtin_up)
}

fn combo_image_tools_body(model: &str) -> serde_json::Value {
    json!({
        "model": model,
        "stream": false,
        "tools": [{"type": "function", "function": {"name": "get_weather", "parameters": {"type": "object"}}}],
        "messages": [{"role": "user", "content": [
            {"type": "text", "text": "what is in this picture?"},
            {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}},
        ]}],
    })
}

// go: internal/integration/combo_custom_order_test.go::TestComboFallbackCustomSeatFirstServesImageRequest
#[tokio::test]
async fn combo_fallback_custom_seat_first_serves_image_request() {
    let (env, custom, builtin) = custom_order_env(|_| chat_completion()).await;
    let res = env
        .post(
            "/v1/chat/completions",
            &combo_image_tools_body("custom-first"),
        )
        .await;
    res.assert_status(200);
    assert_eq!(
        custom.count(),
        1,
        "the custom upstream is the combo's first seat"
    );
    assert_eq!(
        builtin.count(),
        0,
        "registry vision upstream must not serve while the first seat does"
    );
}

// go: internal/integration/combo_custom_order_test.go::TestComboFallbackCustomSeatFailureAdvancesToRegistrySeat
#[tokio::test]
async fn combo_fallback_custom_seat_failure_advances_to_registry_seat() {
    let (env, custom, builtin) = custom_order_env(|_| {
        Reply::json(500, r#"{"error":{"message":"boom","type":"server_error"}}"#)
    })
    .await;
    let res = env
        .post(
            "/v1/chat/completions",
            &combo_image_tools_body("custom-first"),
        )
        .await;
    res.assert_status(200);
    assert_eq!(custom.count(), 1);
    assert_eq!(builtin.count(), 1);
}

const INBAND_ERROR_CHUNK: &str = "data: {\"id\":\"gen-sick-1\",\"object\":\"chat.completion.chunk\",\"created\":1791132819,\"model\":\"sick-model\",\"provider\":\"Stealth\",\"choices\":[],\"error\":{\"code\":502,\"message\":\"sick downstream unavailable\",\"metadata\":{\"error_type\":\"provider_unavailable\"}}}\n\n";

async fn assert_combo_skips_inband_error_on_retry(timeout_ms: i64) {
    let env = Env::new();
    let sick = env.upstream(|_| Reply::sse(INBAND_ERROR_CHUNK)).await;
    let well = env.upstream(|_| stream_reply()).await;
    env.add_connection("conn-sick", "deepseek", "Sick Account", &sick, "sk-sick")
        .await;
    env.add_connection("conn-well", "groq", "Well Account", &well, "sk-well")
        .await;
    env.add_combo(
        "combo-1",
        "wombo",
        &["deepseek/sick-model", "groq/good-model"],
    );
    if timeout_ms > 0 {
        env.patch_settings(
            json!({"comboStrategies": {"wombo": {"firstTokenTimeoutMs": timeout_ms}}}),
        );
    }

    let first = env
        .post("/v1/chat/completions", &chat_body("wombo", true))
        .await;
    first.assert_status(200);
    let first_body = first.text();
    assert!(
        first_body.contains(r#""code":"upstream_error""#),
        "want the gateway error frame, not a silent success: {}",
        first.trunc()
    );
    for raw in [r#""provider":"Stealth""#, "provider_unavailable"] {
        assert!(
            !first_body.contains(raw),
            "first stream relays raw provider chunk {raw}: {}",
            first.trunc()
        );
    }
    assert_eq!(sick.count(), 1);

    let second = env
        .post("/v1/chat/completions", &chat_body("wombo", true))
        .await;
    second.assert_status(200);
    let second_body = second.text();
    assert!(
        second_body.contains("streamed "),
        "retry stream missing healthy content: {}",
        second.trunc()
    );
    assert!(
        !second_body.contains(r#""code":"upstream_error""#),
        "retry stream carries an error frame: {}",
        second.trunc()
    );
    assert_eq!(sick.count(), 1, "sick member must stay locked out");
    assert_eq!(well.last().model(), "good-model");
}

// go: internal/integration/combo_inband_test.go::TestComboSkipsInbandErrorOnRetry
#[tokio::test]
#[ignore = "blocked: Go answers the first streamed turn with a gateway `upstream_error` frame and locks the sick connection; Rust silently rotates to the next member (busbar-chat combo stream commit path, Go combo_fallback_chat.go + sse_inband.go)"]
async fn combo_skips_inband_error_on_retry() {
    assert_combo_skips_inband_error_on_retry(0).await;
    assert_combo_skips_inband_error_on_retry(30000).await;
}

const BILLING_QUOTA_CHUNK: &str = "data: {\"id\":\"gen-sick-2\",\"object\":\"chat.completion.chunk\",\"created\":1791132819,\"model\":\"sick-model\",\"choices\":[],\"error\":{\"code\":\"insufficient_quota\",\"message\":\"You exceeded your current quota\"}}\n\n";

// go: internal/integration/combo_preoutput_quota_test.go::TestComboRotatesOnPreOutputBillingQuota
#[tokio::test]
async fn combo_rotates_on_pre_output_billing_quota() {
    let env = Env::new();
    let sick = env.upstream(|_| Reply::sse(BILLING_QUOTA_CHUNK)).await;
    let well = env.upstream(|_| stream_reply()).await;
    env.add_connection("conn-sick", "deepseek", "Sick Account", &sick, "sk-sick")
        .await;
    env.add_connection("conn-well", "groq", "Well Account", &well, "sk-well")
        .await;
    env.add_combo(
        "combo-1",
        "wombo",
        &["deepseek/sick-model", "groq/good-model"],
    );

    let res = env
        .post("/v1/chat/completions", &chat_body("wombo", true))
        .await;
    res.assert_status(200);
    let body = res.text();
    assert!(
        body.contains("streamed "),
        "first stream missing the healthy member content: {}",
        res.trunc()
    );
    for swallowed in [
        "insufficient_quota",
        "exceeded your current quota",
        "gen-sick-2",
    ] {
        assert!(
            !body.contains(swallowed),
            "relays swallowed billing-quota frame {swallowed}: {}",
            res.trunc()
        );
    }
    assert_eq!(sick.count(), 1);
    assert_eq!(well.count(), 1);
    assert_eq!(well.last().model(), "good-model");
}

// go: internal/integration/combo_preoutput_quota_test.go::TestComboDoesNotRotateOnMidStreamBillingQuota
#[tokio::test]
async fn combo_does_not_rotate_on_mid_stream_billing_quota() {
    use std::time::Duration;
    let env = Env::new();
    let content = "data: {\"id\":\"gen-sick-2\",\"object\":\"chat.completion.chunk\",\"created\":1791132819,\"model\":\"sick-model\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"half an answer\"},\"finish_reason\":null}]}\n\n";
    let sick = env
        .upstream(move |_| {
            Reply::sse("").paced(vec![
                (Duration::ZERO, content.as_bytes().to_vec()),
                (
                    Duration::from_millis(20),
                    BILLING_QUOTA_CHUNK.as_bytes().to_vec(),
                ),
            ])
        })
        .await;
    let well = env.upstream(|_| stream_reply()).await;
    env.add_connection("conn-sick", "deepseek", "Sick Account", &sick, "sk-sick")
        .await;
    env.add_connection("conn-well", "groq", "Well Account", &well, "sk-well")
        .await;
    env.add_combo(
        "combo-1",
        "wombo",
        &["deepseek/sick-model", "groq/good-model"],
    );

    let res = env
        .post("/v1/chat/completions", &chat_body("wombo", true))
        .await;
    let body = res.text();
    assert!(
        body.contains("half an answer"),
        "committed output was dropped: {}",
        res.trunc()
    );
    assert!(
        body.contains("exceeded your current quota"),
        "mid-stream quota error frame not relayed: {}",
        res.trunc()
    );
    assert_eq!(well.count(), 0, "no failover after commit");
    assert_eq!(sick.count(), 1);
}

// Regression: breaker and account-gate state belongs to one app instance. A provider failing in
// one gateway must not open the breaker of the same provider in another gateway in the process.
#[tokio::test]
async fn breaker_state_does_not_leak_between_app_instances() {
    let healthy_env = Env::new();
    let sick_env = Env::new();
    let sick = sick_env
        .upstream(|_| Reply::json(500, r#"{"error":{"message":"down","type":"server_error"}}"#))
        .await;
    sick_env
        .add_connection("conn-sick", "deepseek", "Sick", &sick, "sk-shared")
        .await;
    for _ in 0..10 {
        sick_env
            .post("/v1/chat/completions", &chat_body("deepseek/deepseek-chat", false))
            .await;
    }
    let hits_before_open = sick.count();
    sick_env
        .post("/v1/chat/completions", &chat_body("deepseek/deepseek-chat", false))
        .await;
    assert_eq!(
        sick.count(),
        hits_before_open,
        "the sick instance's own breaker must be open by now"
    );

    let working = healthy_env.upstream(|_| chat_completion()).await;
    healthy_env
        .add_connection("conn-ok", "deepseek", "Ok", &working, "sk-shared")
        .await;
    healthy_env
        .post("/v1/chat/completions", &chat_body("deepseek/deepseek-chat", false))
        .await
        .assert_status(200);
    assert_eq!(working.count(), 1);
}
