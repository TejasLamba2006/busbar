//! Batch of ported Go tests.

use super::super::{exec::exec, support::{Reply, install_web_search, mock, mock_fixed}};
use crate::{ExecBody, Executor, providers::trae::TraeExecutor};
use busbar_core::{ClientFormat, sse::SseEvent};
use busbar_providers::registry::ProviderFormat;
use busbar_translator::StreamTranslator;
use std::collections::BTreeMap;

use serde_json::{Value, json};

const SUBQ_HISTORY: &str = r#"{
    "model":"oc/subq-savant-1.4-free",
    "stream":false,
    "messages":[
        {"role":"system","content":"You are a coding assistant."},
        {"role":"user","content":"cari tau siapa koko seto jozjiz di internet"},
        {"role":"assistant","content":"","tool_calls":[
            {"id":"call_a1","type":"function","function":{"name":"websearch","arguments":"{\"query\":\"koko seto jozjiz\"}"}},
            {"id":"call_a2","type":"function","function":{"name":"websearch","arguments":"{\"query\":\"koko seto jozjiz instagram\"}"}}
        ]},
        {"role":"tool","tool_call_id":"call_a1","content":"Tool websearch not found"},
        {"role":"tool","tool_call_id":"call_a2","content":"Tool websearch not found"}
    ]
}"#;

fn subq_request(provider: &str, url: &str, body: Value, client: ClientFormat, stream: bool) -> crate::ExecRequest {
    let mut request = exec(provider, "subq-savant-1.4-free", url, ProviderFormat::OpenAi, client, body, stream);
    request.credential.clear();
    request
}

fn assert_subq_responses_body(body: &Value) {
    assert!(body.get("messages").is_none(), "chat messages leaked to Responses lane: {body}");
    assert_eq!(body["model"], "subq-savant-1.4-free");
    let input = body["input"].as_array().expect("Responses input array");
    assert!(!input.is_empty(), "Responses input must not be empty");
    for id in ["call_a1", "call_a2"] {
        assert!(input.iter().any(|item| item["type"] == "function_call" && item["call_id"] == id), "missing function_call {id}: {body}");
        assert!(input.iter().any(|item| item["type"] == "function_call_output" && item["call_id"] == id && item["output"] == "Tool websearch not found"), "missing tool result {id}: {body}");
    }
}

fn responses_text_stream(text: &str) -> String {
    format!("event: response.output_text.delta\ndata: {}\n\nevent: response.completed\ndata: {{\"type\":\"response.completed\"}}\n\n", json!({"type":"response.output_text.delta","delta":text}))
}

fn responses_websearch_call_stream() -> String {
    let arguments = r#"{"query":"koko seto jozjiz"}"#;
    let call = json!({"id":"fc_1","type":"function_call","name":"websearch","call_id":"call_web_1","arguments":arguments});
    [
        format!("event: response.output_item.added\ndata: {}\n\n", json!({"type":"response.output_item.added","output_index":0,"item":{"id":"fc_1","type":"function_call","name":"websearch","call_id":"call_web_1","arguments":""}})),
        format!("event: response.function_call_arguments.delta\ndata: {}\n\n", json!({"type":"response.function_call_arguments.delta","output_index":0,"call_id":"call_web_1","delta":arguments})),
        format!("event: response.function_call_arguments.done\ndata: {}\n\n", json!({"type":"response.function_call_arguments.done","output_index":0,"call_id":"call_web_1","name":"websearch","arguments":arguments})),
        format!("event: response.output_item.done\ndata: {}\n\n", json!({"type":"response.output_item.done","output_index":0,"item":call.clone()})),
        format!("event: response.completed\ndata: {}\n\n", json!({"type":"response.completed","response":{"status":"completed","output":[call],"usage":{"input_tokens":10,"output_tokens":5}}})),
    ].concat()
}

fn chat_websearch_stream() -> String {
    format!("data: {}\n\ndata: [DONE]\n\n", json!({"id":"c1","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[{"id":"call_web_1","type":"function","index":0,"function":{"name":"websearch","arguments":r#"{"query":"koko seto jozjiz"}"#}}]},"finish_reason":"tool_calls"}]}))
}

fn chat_answer_stream(text: &str) -> String {
    format!("data: {}\n\ndata: [DONE]\n\n", json!({"id":"c2","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"delta":{"role":"assistant","content":text},"finish_reason":"stop"}]}))
}

fn assert_responses_web_result(body: &Value) {
    let input = body["input"].as_array().expect("Responses input array");
    assert!(input.iter().any(|item| item["type"] == "message" && item["role"] == "user" && item["content"].as_array().is_some_and(|parts| parts.iter().any(|part| part["text"].as_str().is_some_and(|text| text.contains("Koko Seto hasil pencarian"))))), "search result missing from second Responses request: {body}");
}

fn assert_chat_web_result(body: &Value) {
    assert!(body["messages"].as_array().is_some_and(|messages| messages.iter().any(|message| message["role"] == "user" && message["content"].as_str().is_some_and(|text| text.contains("Koko Seto hasil pencarian")))), "search result missing from second Chat request: {body}");
}

// go: internal/proxy/executor/subq_savant_lane_test.go::TestForwardOpencode_SubqSavantToolHistoryUsesResponses
#[tokio::test]
async fn subq_savant_tool_history_uses_responses() {
    let upstream = mock(|_, _| sse_reply(responses_text_stream("done"))).await;
    let body = serde_json::from_str(SUBQ_HISTORY).expect("valid Subq Savant history");
    let response = crate::providers::opencode::OpenCodeExecutor.execute(subq_request("opencode", &format!("{}/chat/completions", upstream.url), body, ClientFormat::Chat, false)).await.expect("ForwardOpencode");
    assert_eq!(response.status, 200);
    let requests = upstream.requests();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].path.ends_with("/responses"), "request must use Responses lane: {}", requests[0].path);
    assert!(!requests[0].path.contains("/chat/completions"), "request used Chat lane: {}", requests[0].path);
    assert_subq_responses_body(&requests[0].json());
}

// go: internal/proxy/executor/subq_savant_lane_test.go::TestForwardOpencodeGoFree_SubqSavantUsesResponses
#[tokio::test]
async fn go_free_subq_savant_uses_responses() {
    let upstream = mock(|_, _| sse_reply(responses_text_stream("done"))).await;
    let body = SUBQ_HISTORY.replacen("oc/subq-savant-1.4-free", "ocg/subq-savant-1.4-free", 1);
    let response = crate::providers::opencode::OpenCodeExecutor.execute(subq_request("opencode-go", &format!("{}/zen/go/v1/chat/completions", upstream.url), serde_json::from_str(&body).unwrap(), ClientFormat::Chat, false)).await.expect("ForwardOpencodeGo");
    assert_eq!(response.status, 200);
    let requests = upstream.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].path, "/inference/openai/v1/responses");
    assert!(!requests[0].json()["input"].as_array().expect("Responses input").is_empty());
}

// go: internal/proxy/executor/subq_savant_lane_test.go::TestForwardOpencode_SubqSavantBuiltinWebSearchIsExecuted
#[tokio::test]
async fn subq_savant_executes_builtin_websearch() {
    let web = install_web_search("Koko Seto hasil pencarian").await;
    let upstream = mock(|round, _| if round == 1 { sse_reply(responses_websearch_call_stream()) } else { sse_reply(responses_text_stream("Koko Seto adalah penari")) }).await;
    let response = crate::providers::opencode::OpenCodeExecutor.execute(subq_request("opencode", &format!("{}/chat/completions", upstream.url), json!({"model":"oc/subq-savant-1.4-free","stream":false,"messages":[{"role":"user","content":"cari di internet siapa koko seto jozjiz"}]}), ClientFormat::Chat, false)).await.expect("ForwardOpencode");
    assert_eq!(response.status, 200);
    assert_eq!(*web.searches.lock().unwrap(), ["koko seto jozjiz"]);
    let requests = upstream.requests();
    assert_eq!(requests.len(), 2);
    assert_responses_web_result(&requests[1].json());
    let (served, failed) = super::super::exec::drain(response).await;
    assert!(!failed);
    assert!(served.contains("Koko Seto adalah penari"), "final response missing: {served}");
    assert!(!served.contains(r#""name":"websearch""#), "builtin search call leaked: {served}");
}

fn responses_client_tool_stream() -> String {
    let arguments = r#"{"x":2}"#;
    let call = json!({"id":"fc_client","type":"function_call","name":"calculator","call_id":"call_client_1","arguments":arguments});
    [
        format!("event: response.output_item.added\ndata: {}\n\n", json!({"type":"response.output_item.added","output_index":0,"item":{"id":"fc_client","type":"function_call","name":"calculator","call_id":"call_client_1","arguments":""}})),
        format!("event: response.function_call_arguments.done\ndata: {}\n\n", json!({"type":"response.function_call_arguments.done","output_index":0,"call_id":"call_client_1","name":"calculator","arguments":arguments})),
        format!("event: response.output_item.done\ndata: {}\n\n", json!({"type":"response.output_item.done","output_index":0,"item":call.clone()})),
        format!("event: response.completed\ndata: {}\n\n", json!({"type":"response.completed","response":{"status":"completed","output":[call],"usage":{"input_tokens":10,"output_tokens":5}}})),
    ].concat()
}

// go: internal/proxy/executor/subq_savant_lane_test.go::TestForwardOpencode_SubqSavantClientToolCallPassesThrough
#[tokio::test]
async fn subq_savant_passes_client_tool_calls_through() {
    let web = install_web_search("must not run").await;
    let upstream = mock(|_, _| sse_reply(responses_client_tool_stream())).await;
    let response = crate::providers::opencode::OpenCodeExecutor.execute(subq_request("opencode", &format!("{}/chat/completions", upstream.url), json!({"model":"oc/subq-savant-1.4-free","stream":false,"messages":[{"role":"user","content":"hitung"},{"role":"assistant","tool_calls":[{"id":"x","type":"function","function":{"name":"calculator","arguments":r#"{"x":2}"#}}]}],"tools":[{"type":"function","function":{"name":"calculator","description":"calc","parameters":{"type":"object","properties":{"x":{"type":"number"}}}}}]}), ClientFormat::Chat, false)).await.expect("ForwardOpencode");
    assert!(web.searches.lock().unwrap().is_empty(), "caller-owned calculator tool must not invoke hosted search");
    let (served, failed) = super::super::exec::drain(response).await;
    assert!(!failed);
    assert!(served.contains(r#""name":"calculator""#), "client tool call disappeared: {served}");
}

// go: internal/proxy/executor/subq_savant_lane_test.go::TestForwardOpencode_NativeResponsesClientIsNotBuffered
#[tokio::test]
async fn native_responses_client_stream_is_not_buffered() {
    let web = install_web_search("must not run").await;
    let upstream = mock(|_, _| sse_reply(responses_websearch_call_stream())).await;
    let response = crate::providers::opencode::OpenCodeExecutor.execute(subq_request("opencode", &format!("{}/chat/completions", upstream.url), json!({"model":"oc/subq-savant-1.4-free","stream":true,"input":"hi"}), ClientFormat::Responses, true)).await.expect("ForwardOpencode");
    assert!(matches!(&response.body, ExecBody::Stream(_)), "native Responses stream was buffered");
    let (served, failed) = super::super::exec::drain(response).await;
    assert!(!failed);
    assert!(served.contains(r#""name":"websearch""#), "native function call was altered: {served}");
    assert!(web.searches.lock().unwrap().is_empty(), "native Responses function call must not run through hosted search");
}

// go: internal/proxy/executor/subq_savant_lane_test.go::TestForwardOpencode_DynamicResponsesOnlyModelUsesResponsesLane
#[tokio::test]
async fn dynamic_responses_only_model_uses_responses_lane() {
    const MODEL: &str = "brand-new-responses-only-free-c10";
    struct ClearDynamicFormats;
    impl Drop for ClearDynamicFormats {
        fn drop(&mut self) {
            busbar_providers::models::clear_dynamic_model_formats("opencode");
        }
    }
    let _clear = ClearDynamicFormats;
    busbar_providers::models::set_dynamic_model_formats("opencode", BTreeMap::from([(
        MODEL.to_owned(), busbar_providers::models::ModelFormats {
            target_format: busbar_providers::models::WireFormat::OpenAiResponses,
            supported_formats: vec![busbar_providers::models::WireFormat::OpenAiResponses],
        },
    )]));
    let upstream = mock(|_, _| sse_reply(responses_text_stream("done"))).await;
    let response = crate::providers::opencode::OpenCodeExecutor.execute(subq_request("opencode", &format!("{}/chat/completions", upstream.url), json!({"model":format!("oc/{MODEL}"),"stream":false,"messages":[{"role":"user","content":"hi"}]}), ClientFormat::Chat, false)).await.expect("ForwardOpencode");
    assert_eq!(response.status, 200);
    let seen = upstream.requests();
    assert_eq!(seen.len(), 1);
    assert!(seen[0].path.ends_with("/responses"), "dynamic Responses-only model used wrong lane: {}", seen[0].path);
}

// go: internal/proxy/executor/subq_savant_lane_test.go::TestForwardOpencode_FreeChatBuiltinWebSearchIsExecuted
#[tokio::test]
async fn free_chat_executes_builtin_websearch() {
    let web = install_web_search("Koko Seto hasil pencarian").await;
    let upstream = mock(|round, _| if round == 1 { sse_reply(chat_websearch_stream()) } else { sse_reply(chat_answer_stream("Koko Seto adalah penari")) }).await;
    let response = crate::providers::opencode::OpenCodeExecutor.execute(subq_request("opencode", &format!("{}/chat/completions", upstream.url), json!({"model":"oc/deepseek-v4-flash-free","stream":false,"messages":[{"role":"user","content":"cari di internet siapa koko seto jozjiz"}]}), ClientFormat::Chat, false)).await.expect("ForwardOpencode");
    assert_eq!(response.status, 200);
    assert_eq!(*web.searches.lock().unwrap(), ["koko seto jozjiz"]);
    let requests = upstream.requests();
    assert_eq!(requests.len(), 2);
    assert_chat_web_result(&requests[1].json());
    let (served, failed) = super::super::exec::drain(response).await;
    assert!(!failed);
    assert!(served.contains("Koko Seto adalah penari"), "final response missing: {served}");
    assert!(!served.contains(r#""name":"websearch""#), "builtin search call leaked: {served}");
}

// go: internal/proxy/executor/subq_savant_lane_test.go::TestForwardOpencode_FreeChatClientDeclaredWebsearchPassesThrough
#[tokio::test]
async fn free_chat_passes_client_declared_websearch_through() {
    let web = install_web_search("must not run").await;
    let upstream = mock(|_, _| sse_reply(chat_websearch_stream())).await;
    let response = crate::providers::opencode::OpenCodeExecutor.execute(subq_request("opencode", &format!("{}/chat/completions", upstream.url), json!({"model":"oc/deepseek-v4-flash-free","stream":false,"messages":[{"role":"user","content":"cari"}],"tools":[{"type":"function","function":{"name":"websearch","description":"caller web","parameters":{"type":"object","properties":{"query":{"type":"string"}}}}}]}), ClientFormat::Chat, false)).await.expect("ForwardOpencode");
    assert!(web.searches.lock().unwrap().is_empty(), "caller-declared websearch was intercepted");
    let (served, failed) = super::super::exec::drain(response).await;
    assert!(!failed);
    assert!(served.contains(r#""name":"websearch""#), "caller websearch call disappeared: {served}");
}

// go: internal/proxy/executor/sse_body_test.go::TestJSONResponse_LeavesPlainJSONUntouched
#[tokio::test]
async fn openai_json_completion_preserves_plain_json_bytes() {
    let upstream = mock_fixed(200, r#"{"id":"chatcmpl-7","object":"chat.completion","created":9,"choices":[{"index":0,"message":{"role":"assistant","content":"plain"},"finish_reason":"stop"}]}"#).await;
    let request = exec("openai", "m", &upstream.url, ProviderFormat::OpenAi, ClientFormat::Chat, json!({"model":"m","messages":[{"role":"user","content":"hi"}]}), false);
    let response = crate::OpenAiExecutor.execute(request).await.unwrap();
    let ExecBody::Buffered(bytes) = response.body else { panic!("expected JSON body") };
    assert_eq!(bytes.as_ref(), br#"{"id":"chatcmpl-7","object":"chat.completion","created":9,"choices":[{"index":0,"message":{"role":"assistant","content":"plain"},"finish_reason":"stop"}]}"#);
    assert_eq!(response.headers.get("content-type").and_then(|v| v.to_str().ok()), Some("application/json"));
}

// go: internal/proxy/executor/sse_body_test.go::TestJSONResponse_ErrorEnvelopeBehindA200FailsOver
#[tokio::test]
async fn error_envelope_behind_a_200_fails_over_as_a_502() {
    let upstream = mock_fixed(200, r#"{"error":{"message":"model not found","type":"invalid_request_error","code":404}}"#).await;
    let request = exec("openai", "m", &upstream.url, ProviderFormat::OpenAi, ClientFormat::Chat, json!({"model":"m","messages":[{"role":"user","content":"hi"}]}), false);
    match crate::OpenAiExecutor.execute(request).await {
        Err(busbar_core::Error::Upstream { status, .. }) => assert_eq!(status, 502),
        Err(other) => panic!("want a 502 upstream error, got {other:?}"),
        Ok(_) => panic!("an error envelope was served as a completion"),
    }
}

// go: internal/proxy/executor/sse_body_test.go::TestJSONResponse_BlankBodyFailsOver
#[tokio::test]
async fn blank_body_behind_a_200_fails_over_as_a_502() {
    let upstream = mock_fixed(200, "").await;
    let request = exec("openai", "m", &upstream.url, ProviderFormat::OpenAi, ClientFormat::Chat, json!({"model":"m","messages":[{"role":"user","content":"hi"}]}), false);
    match crate::OpenAiExecutor.execute(request).await {
        Err(busbar_core::Error::Upstream { status, .. }) => assert_eq!(status, 502),
        Err(other) => panic!("want a 502 upstream error, got {other:?}"),
        Ok(_) => panic!("an empty body was served as a completion"),
    }
}

// go: internal/proxy/executor/stream_usage_test.go::TestCodexUsageMap
#[test]
fn codex_usage_map_preserves_counts_cache_and_reasoning() {
    for (usage, expected) in [
        (r#"{"input_tokens":120,"output_tokens":34,"total_tokens":154}"#, json!({"prompt_tokens":120,"completion_tokens":34,"total_tokens":154})),
        (r#"{"input_tokens":100,"output_tokens":40,"total_tokens":140,"output_tokens_details":{"reasoning_tokens":32}}"#, json!({"prompt_tokens":100,"completion_tokens":40,"total_tokens":140,"completion_tokens_details":{"reasoning_tokens":32}})),
        (r#"{"input_tokens":25421,"output_tokens":120,"total_tokens":25541,"input_tokens_details":{"cached_tokens":24320},"output_tokens_details":{"reasoning_tokens":65}}"#, json!({"prompt_tokens":25421,"completion_tokens":120,"total_tokens":25541,"prompt_tokens_details":{"cached_tokens":24320},"completion_tokens_details":{"reasoning_tokens":65}})),
        ("{}", json!({})),
    ] {
        let event = format!(r#"{{"type":"response.completed","response":{{"usage":{usage}}}}}"#);
        let mut stream = crate::providers::codex_stream::CodexStream::default();
        let output = stream.feed(busbar_core::sse::SseEvent::data(event));
        assert_eq!(output.len(), 2);
        let chunk: Value = serde_json::from_str(&output[0].data).unwrap();
        assert_eq!(chunk.get("usage").cloned().unwrap_or_else(|| json!({})), expected);
    }
}

// go: internal/proxy/executor/stream_usage_test.go::TestSSEToOpenAIJSONPreservesCodexUsage
#[test]
fn sse_to_openai_json_preserves_codex_usage() {
    let completed = r#"{"type":"response.completed","response":{"usage":{"input_tokens":25421,"output_tokens":120,"total_tokens":25541,"input_tokens_details":{"cached_tokens":24320},"output_tokens_details":{"reasoning_tokens":65}}}}"#;
    let translated = crate::providers::codex_stream::CodexStream::default().feed(busbar_core::sse::SseEvent::data(completed));
    assert_eq!(translated.len(), 2, "expected the completion chunk and the terminator");
    let usage = serde_json::from_str::<Value>(&translated[0].data).unwrap()["usage"].clone();
    let chunk = json!({"id":"chatcmpl-x","object":"chat.completion.chunk","created":1,"model":"gpt-x","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":usage});
    let raw = format!("data: {chunk}\n\ndata: [DONE]\n\n");
    let output = crate::providers::codebuddy::sse_to_openai_json(raw.as_bytes()).expect("SSE completion");
    assert_eq!(output["usage"]["prompt_tokens"], 25421);
    assert_eq!(output["usage"]["completion_tokens"], 120);
    assert_eq!(output["usage"]["prompt_tokens_details"]["cached_tokens"], 24320);
    assert_eq!(output["usage"]["completion_tokens_details"]["reasoning_tokens"], 65);
}

// go: internal/proxy/executor/stream_test.go::TestParseCommandCodeError
#[test]
fn parse_commandcode_error_maps_status_and_message() {
    use crate::providers::commandcode::parse_commandcode_error;
    // explicit 503 error event
    let (status, message) = parse_commandcode_error(&json!({"type":"error","error":{"type":"server_error","message":"Service temporarily unavailable. Please try again shortly.","statusCode":503}}));
    assert_eq!(status, 503);
    assert!(message.contains("Service temporarily unavailable"), "unexpected message: {message}");
    // rate limit message is a 429
    let (status, _) = parse_commandcode_error(&json!({"type":"error","error":{"message":"Rate limit reached for model"}}));
    assert_eq!(status, 429);
    // unauthorized message is a 401
    let (status, _) = parse_commandcode_error(&json!({"type":"error","error":{"message":"Invalid API key provided"}}));
    assert_eq!(status, 401);
}

#[tokio::test]
async fn commandcode_error_event_reaches_the_client_as_an_error_frame() {
    for (event, _status, text, _error_type, _error_code) in [
        (json!({"type":"error","error":{"type":"server_error","message":"Service temporarily unavailable. Please try again shortly.","statusCode":503}}), 503, "Service temporarily unavailable", "server_error", "upstream_error"),
        (json!({"type":"error","error":{"message":"Rate limit reached for model"}}), 429, "Rate limit", "invalid_request_error", ""),
        (json!({"type":"error","error":{"message":"Invalid API key provided"}}), 401, "Invalid API key", "invalid_request_error", ""),
    ] {
        let body = format!("data: {}\n\n", event);
        let upstream = mock(move |_, _| Reply::new(200, body.clone()).header("content-type", "text/event-stream")).await;
        let response = crate::providers::commandcode::CommandCodeExecutor.execute(exec("commandcode", "m", &upstream.url, ProviderFormat::OpenAi, ClientFormat::Chat, json!({"model":"m","messages":[]}), true)).await.unwrap();
        let (stream_body, failed) = super::super::exec::drain(response).await;
        assert!(!failed);
        let data = stream_body.lines().find_map(|line| line.strip_prefix("data: ")).unwrap();
        let output: Value = serde_json::from_str(data).unwrap();
        assert!(output["error"]["message"].as_str().is_some_and(|message| message.contains(text)), "{output}");
        assert!(output["error"]["type"].is_string(), "{output}");
    }
}



// go: internal/proxy/executor/ttft_stream_test.go::TestHandleCommandcodeStream_SetsTTFT
#[tokio::test]
async fn commandcode_stream_records_first_token_time() {
    let upstream = mock_fixed(200, "data: {\"type\":\"text-delta\",\"text\":\"Hello\"}\n\ndata: {\"type\":\"finish\",\"finishReason\":\"stop\"}\n\n").await;
    let response = crate::providers::commandcode::CommandCodeExecutor.execute(exec("commandcode", "deepseek-v4", &upstream.url, ProviderFormat::OpenAi, ClientFormat::Chat, json!({"model":"deepseek-v4","messages":[]}), true)).await.unwrap();
    let metrics = response.metrics.clone();
    let (body, failed) = super::super::exec::drain(response).await;
    assert!(!failed);
    assert!(metrics.ttft_ms() > 0);
    assert!(body.contains("Hello"));
}

// go: internal/proxy/executor/ttft_stream_test.go::TestGeminiStream_SetsTTFT
#[tokio::test]
async fn gemini_stream_sets_ttft_from_upstream_content() {
    let upstream = mock_fixed(200, "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Hello\"}],\"role\":\"model\"},\"finishReason\":\"STOP\",\"index\":0}]}\n\n").await;
    let response = crate::GeminiExecutor.execute(exec("gemini", "gemini-2.5-flash", &upstream.url, ProviderFormat::GeminiNative, ClientFormat::Chat, json!({"model":"gemini-2.5-flash","messages":[{"role":"user","content":"hi"}]}), true)).await.unwrap();
    let metrics = response.metrics.clone();
    let (body, failed) = super::super::exec::drain(response).await;
    assert!(!failed);
    assert!(metrics.ttft_ms() > 0);
    assert!(body.contains("Hello"));
}


// go: internal/proxy/executor/ttft_stream_test.go::TestMarkTTFT_StampsOnce
#[test]
fn ttft_metrics_stamp_once() {
    let metrics = crate::ExecMetrics::default();
    let started = std::time::Instant::now() - std::time::Duration::from_millis(500);
    metrics.mark_ttft(started);
    let first = metrics.ttft_ms();
    assert!(first >= 400, "TTFT = {first}ms");
    metrics.mark_ttft(std::time::Instant::now());
    assert_eq!(metrics.ttft_ms(), first);
}

// ---- stream_recovery_test.go ----

fn chat_sse_frames(frames: &[&str]) -> String {
    frames.iter().map(|frame| format!("data: {frame}\n\n")).collect()
}

fn chat_delta(content: &str) -> String {
    format!(r#"{{"choices":[{{"index":0,"delta":{{"content":"{content}"}}}}]}}"#)
}

fn chat_finish(reason: &str) -> String {
    format!(r#"{{"choices":[{{"index":0,"delta":{{}},"finish_reason":"{reason}"}}]}}"#)
}

fn chat_usage(prompt: u32, completion: u32) -> String {
    format!(r#"{{"choices":[],"usage":{{"prompt_tokens":{prompt},"completion_tokens":{completion},"total_tokens":{}}}}}"#, prompt + completion)
}

fn sse_reply(body: String) -> Reply {
    Reply::new(200, body).header("content-type", "text/event-stream")
}

const RECOVERY_BODY: &str = r#"{"model":"m","messages":[{"role":"user","content":"hi"}],"stream":true}"#;

/// A streaming Chat-passthrough request with the stream-recovery switches given.
fn recovery_request(url: &str, body: &str, recovery: bool, continuation: bool) -> crate::ExecRequest {
    let mut request = exec("openai", "m", url, ProviderFormat::OpenAi, ClientFormat::Chat, serde_json::from_str(body).unwrap(), true);
    request.stream_recovery_enabled = recovery;
    request.stream_length_continuation_enabled = continuation;
    request
}

// go: internal/proxy/executor/stream_recovery_test.go::TestForwardOpenAI_StreamRecoveryRetriesTruncationBeforeFirstByte
#[tokio::test]
async fn truncation_before_the_first_byte_is_retried_invisibly() {
    let upstream = mock(|n, _| {
        if n == 1 {
            // Truncation: one partial frame, then the connection closes with no finish_reason and no [DONE].
            return sse_reply(chat_sse_frames(&[&chat_delta("par")]));
        }
        sse_reply(chat_sse_frames(&[&chat_delta("partial but recovered"), &chat_finish("stop"), "[DONE]"]))
    })
    .await;
    let response = crate::OpenAiExecutor.execute(recovery_request(&upstream.url, RECOVERY_BODY, true, false)).await.unwrap();
    let (body, _) = super::super::exec::drain(response).await;
    assert_eq!(upstream.hits(), 2, "one invisible retry before commit");
    assert!(body.contains("recovered"), "second attempt's text missing from relay:\n{body}");
    assert!(!body.contains(r#""content":"par""#), "first attempt's held bytes leaked to the client:\n{body}");
    assert!(!body.contains("network_error"), "a retried truncation surfaced as a network_error terminal:\n{body}");
    assert_eq!(body.matches("data: [DONE]").count(), 1, "want exactly one [DONE], got:\n{body}");
}

// go: internal/proxy/executor/stream_recovery_test.go::TestForwardOpenAI_StreamRecoveryNeverRetriesAfterCommit
#[tokio::test]
async fn truncation_after_the_holdback_committed_is_never_retried() {
    let filler = "x".repeat(70 * 1024);
    let upstream = mock(move |_, _| sse_reply(chat_sse_frames(&[&chat_delta(&filler)]))).await;
    let response = crate::OpenAiExecutor.execute(recovery_request(&upstream.url, RECOVERY_BODY, true, false)).await.unwrap();
    let (body, failed) = super::super::exec::drain(response).await;
    assert!(failed, "a cut stream must not count as served");
    assert_eq!(upstream.hits(), 1, "post-commit truncation is never retried");
    assert!(body.contains(crate::sse_copy::CUT_STREAM_MESSAGE), "a post-commit truncation must close with an error:\n{}", &body[..body.len().min(400)]);
}

// go: internal/proxy/executor/stream_recovery_test.go::TestForwardOpenAI_LengthContinuationExtendsLengthStop
#[tokio::test]
async fn length_stop_is_extended_with_one_bounded_continuation() {
    let upstream = mock(|n, _| {
        if n == 1 {
            return sse_reply(chat_sse_frames(&[&chat_delta("The quick brown fox"), &chat_finish("length"), &chat_usage(10, 3), "[DONE]"]));
        }
        // The continuation echoes the delivered tail (overlap >= the seam minimum) and then continues.
        sse_reply(chat_sse_frames(&[&chat_delta("quick brown fox jumps"), &chat_finish("stop"), &chat_usage(10, 7), "[DONE]"]))
    })
    .await;
    let response = crate::OpenAiExecutor.execute(recovery_request(&upstream.url, RECOVERY_BODY, false, true)).await.unwrap();
    let (body, _) = super::super::exec::drain(response).await;
    assert_eq!(upstream.hits(), 2, "original + one bounded continuation");
    let continuation = upstream.requests()[1].json();
    let last = continuation["messages"].as_array().and_then(|messages| messages.last()).cloned().unwrap_or(Value::Null);
    assert_eq!(last["role"], "assistant", "continuation request missing the assistant prefill: {continuation}");
    assert_eq!(last["content"], "The quick brown fox", "continuation request missing the assistant prefill: {continuation}");
    assert_eq!(continuation["max_tokens"], 2048, "continuation request missing the bounded extra-token cap: {continuation}");
    assert!(body.contains("jumps"), "continuation suffix missing from the relay:\n{body}");
    assert_eq!(body.matches("data: [DONE]").count(), 1, "want exactly one [DONE], got:\n{body}");
    assert_eq!(body.matches(r#""finish_reason""#).count(), 1, "want exactly one terminal, got:\n{body}");
    assert!(!body.contains(r#""finish_reason":"length""#), "the held length terminal leaked to the client:\n{body}");
    assert!(body.contains(r#""completion_tokens":10"#) && body.contains(r#""prompt_tokens":20"#), "usage must sum both runs, got:\n{body}");
}

// go: internal/proxy/executor/stream_recovery_test.go::TestForwardOpenAI_LengthContinuationSkipsWhenClientLimitSpent
#[tokio::test]
async fn length_stop_is_not_extended_when_the_client_limit_is_spent() {
    let upstream = mock(|_, _| sse_reply(chat_sse_frames(&[&chat_delta("short"), &chat_finish("length"), &chat_usage(10, 3), "[DONE]"]))).await;
    let body = r#"{"model":"m","messages":[{"role":"user","content":"hi"}],"stream":true,"max_tokens":3}"#;
    let response = crate::OpenAiExecutor.execute(recovery_request(&upstream.url, body, false, true)).await.unwrap();
    let (out, _) = super::super::exec::drain(response).await;
    assert_eq!(upstream.hits(), 1, "client limit spent: no extension");
    assert!(out.contains(r#""finish_reason":"length""#), "the original frames must go out unchanged:\n{out}");
}

// go: internal/proxy/executor/stream_recovery_test.go::TestForwardOpenAI_LengthContinuationFallsBackOnToolCall
#[tokio::test]
async fn length_stop_after_a_tool_call_is_never_continued() {
    let upstream = mock(|_, _| {
        sse_reply(chat_sse_frames(&[
            &chat_delta("calling"),
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"f","arguments":"{}"}}]}}]}"#,
            &chat_finish("length"),
            &chat_usage(10, 3),
            "[DONE]",
        ]))
    })
    .await;
    let response = crate::OpenAiExecutor.execute(recovery_request(&upstream.url, RECOVERY_BODY, false, true)).await.unwrap();
    let (out, _) = super::super::exec::drain(response).await;
    assert_eq!(upstream.hits(), 1, "tool use is never continued");
    assert!(out.contains(r#""finish_reason":"length""#) && out.contains("tool_calls"), "the original frames must go out unchanged:\n{out}");
}

// ---- responses_sse_usage_test.go ----

/// An SSE upstream that delivers each `(pause_ms, chunk)` as its own HTTP chunk after the pause (separate reads
/// for the client). With `hold_open` the connection then stays open instead of ending the body.
async fn sse_paced(parts: Vec<(u64, String)>, hold_open: bool) -> super::super::support::RawServer {
    use tokio::io::AsyncWriteExt;
    super::super::support::raw_server(move |_, mut stream| {
        let parts = parts.clone();
        async move {
            super::super::support::read_http_request(&mut stream).await;
            let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n";
            let _ = stream.write_all(head.as_bytes()).await;
            let _ = stream.flush().await;
            for (pause_ms, chunk) in &parts {
                tokio::time::sleep(std::time::Duration::from_millis(*pause_ms)).await;
                let _ = stream.write_all(format!("{:x}\r\n{chunk}\r\n", chunk.len()).as_bytes()).await;
                let _ = stream.flush().await;
            }
            if hold_open {
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            }
            let _ = stream.write_all(b"0\r\n\r\n").await;
            let _ = stream.flush().await;
        }
    })
    .await
}

async fn sse_in_chunks(chunks: Vec<String>) -> super::super::support::RawServer {
    sse_paced(chunks.into_iter().map(|chunk| (30, chunk)).collect(), false).await
}

fn responses_request(url: &str, body: Value) -> crate::ExecRequest {
    exec("openai", "gpt-5", url, ProviderFormat::OpenAiResponses, ClientFormat::Responses, body, true)
}

// go: internal/proxy/executor/responses_sse_usage_test.go::TestPassthroughResponses_CapturesUsageWhenResponseCompletedSplitsAcrossReads
#[tokio::test]
async fn responses_passthrough_captures_usage_when_completed_splits_across_reads() {
    let full_event = format!(
        "event: response.completed\ndata: {{\"type\":\"response.completed\",\"response\":{{\"id\":\"resp_split\",\"status\":\"completed\",\"output\":[{{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{{\"type\":\"output_text\",\"text\":\"{}\"}}]}}],\"usage\":{{\"input_tokens\":129157,\"output_tokens\":312,\"total_tokens\":129469,\"input_tokens_details\":{{\"cached_tokens\":124800}},\"output_tokens_details\":{{\"reasoning_tokens\":88}}}}}}}}\n\n",
        "x".repeat(2048)
    );
    // Split right inside the JSON payload before the "usage" block: a multi-read response.completed frame.
    let split_at = full_event.find("\"usage\":").unwrap() + 4;
    let upstream = sse_in_chunks(vec![full_event[..split_at].to_owned(), full_event[split_at..].to_owned()]).await;
    let response = crate::ResponsesExecutor.execute(responses_request(&upstream.url, json!({"model":"gpt-5","input":"hi"}))).await.unwrap();
    let metrics = response.metrics.clone();
    let (_, failed) = super::super::exec::drain(response).await;
    assert!(!failed);
    let usage = metrics.usage().expect("expected usage to be captured across split reads, got none");
    assert_eq!(usage.prompt_tokens, 129157);
    assert_eq!(usage.completion_tokens, 312);
    assert_eq!(usage.cached_tokens, 124800);
    assert_eq!(usage.reasoning_tokens, 88);
}

// go: internal/proxy/executor/responses_sse_usage_test.go::TestPassthroughResponses_CapturesUsageWithToolNameMap
#[tokio::test]
async fn responses_passthrough_captures_usage_when_tool_names_were_aliased() {
    let upstream = mock(|_, _| {
        Reply::new(
            200,
            "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_tools\",\"status\":\"completed\",\"output\":[],\"usage\":{\"input_tokens\":85000,\"output_tokens\":210,\"total_tokens\":85210,\"input_tokens_details\":{\"cached_tokens\":82000}}}}\n\n",
        )
        .header("content-type", "text/event-stream")
    })
    .await;
    // A tool name over the 64-character limit is aliased on the way out: the request now carries a tool-name map.
    let long_name = "very_long_mcp_tool_name_".repeat(4);
    let body = json!({"model":"gpt-5","input":"hi","tools":[{"type":"function","name":long_name,"parameters":{"type":"object","properties":{}}}]});
    let response = crate::ResponsesExecutor.execute(responses_request(&upstream.url, body)).await.unwrap();
    let metrics = response.metrics.clone();
    let (out, failed) = super::super::exec::drain(response).await;
    assert!(!failed);
    let usage = metrics.usage().expect("expected usage to be captured when tool names are aliased, got none");
    assert_eq!(usage.prompt_tokens, 85000);
    assert_eq!(usage.completion_tokens, 210);
    assert_eq!(usage.cached_tokens, 82000);
    assert!(!out.contains(r#""type":"error""#), "unexpected synthetic stream error on completed Responses stream:\n{out}");
}

// ---- responses_bridge_watchdog_test.go ----

const CONTENT_FRAME: &str = "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Hello\"}}]}\n\n";
const FINISH_FRAME: &str = "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n";
/// The trailer a healthy upstream sends after finish_reason.
const USAGE_FRAME: &str = "data: {\"id\":\"c1\",\"choices\":[],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":4}}\n\n";

/// Two `response.completed` events at a client that wanted one is a contract violation.
fn count_completed(body: &str) -> usize {
    body.matches(r#""type":"response.completed""#).count()
}

/// Shrinks the watchdog window on this test thread so the test drives the bound instead of sleeping through it.
struct FlushWindow;

impl FlushWindow {
    fn set(window: std::time::Duration) -> Self {
        crate::executors::PENDING_COMPLETION_FLUSH_OVERRIDE.with(|cell| cell.set(Some(window)));
        Self
    }
}

impl Drop for FlushWindow {
    fn drop(&mut self) {
        crate::executors::PENDING_COMPLETION_FLUSH_OVERRIDE.with(|cell| cell.set(None));
    }
}

/// A Chat upstream behind a Responses client: the bridge translates Chat frames to Responses events.
async fn bridge_body(url: &str) -> String {
    let request = exec("openai", "gpt-x", url, ProviderFormat::OpenAi, ClientFormat::Responses, json!({"model":"gpt-x","input":"hi"}), true);
    let response = crate::OpenAiExecutor.execute(request).await.unwrap();
    let drained = tokio::time::timeout(std::time::Duration::from_secs(10), super::super::exec::drain(response)).await;
    drained.expect("the stalled upstream was never released; the client would wait forever").0
}

// go: internal/proxy/executor/responses_bridge_watchdog_test.go::TestStreamChatToResponses_WatchdogFlushesStalledCompletion
#[tokio::test]
async fn watchdog_flushes_a_stalled_completion_exactly_once() {
    let _window = FlushWindow::set(std::time::Duration::from_millis(50));
    // The answer and its finish_reason, then the connection stays open: the usage trailer never comes.
    let upstream = sse_paced(vec![(0, CONTENT_FRAME.into()), (0, FINISH_FRAME.into())], true).await;
    let body = bridge_body(&upstream.url).await;
    assert_eq!(count_completed(&body), 1, "response.completed count:\n{body}");
    assert!(body.contains(r#""status":"completed""#), "the flushed event must report the completed status:\n{body}");
    assert!(!body.contains(r#""usage""#), "no usage was ever reported, so the flushed event must not invent one:\n{body}");
    assert!(body.contains(r#""text":"Hello""#), "the flushed event must carry the answer that already streamed:\n{body}");
}

// go: internal/proxy/executor/responses_bridge_watchdog_test.go::TestStreamChatToResponses_WatchdogDoesNotDoubleComplete
#[tokio::test]
async fn watchdog_does_not_add_a_second_completion_when_the_usage_trailer_arrives() {
    let _window = FlushWindow::set(std::time::Duration::from_millis(50));
    let upstream = sse_paced(vec![(0, CONTENT_FRAME.into()), (0, FINISH_FRAME.into()), (0, USAGE_FRAME.into())], false).await;
    let body = bridge_body(&upstream.url).await;
    // Well past the watchdog window: anything it might still emit shows up here.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(count_completed(&body), 1, "response.completed count:\n{body}");
    assert!(body.contains(r#""input_tokens":12"#) && body.contains(r#""output_tokens":4"#), "the usage trailer must reach the terminal event:\n{body}");
}

// go: internal/proxy/executor/responses_bridge_watchdog_test.go::TestStreamChatToResponses_WatchdogDoesNotCutOffAQuietUpstream
#[tokio::test]
async fn watchdog_does_not_cut_off_an_upstream_that_is_quiet_before_its_first_token() {
    let _window = FlushWindow::set(std::time::Duration::from_millis(30));
    // The upstream stays silent well past the window, then finally answers.
    let upstream = sse_paced(vec![(100, CONTENT_FRAME.into()), (0, format!("{FINISH_FRAME}{USAGE_FRAME}"))], false).await;
    let body = bridge_body(&upstream.url).await;
    assert!(body.contains(r#""text":"Hello""#), "a slow upstream must not be cut off before its answer:\n{body}");
    assert_eq!(count_completed(&body), 1, "response.completed count:\n{body}");
}

// go: internal/handlers/chat/forward_test.go::TestHandleStreamResponse_ActivePauseExceedsCompletionBound
#[tokio::test]
async fn an_active_pause_longer_than_the_completion_bound_still_delivers_the_rest() {
    let _window = FlushWindow::set(std::time::Duration::from_millis(40));
    let first = "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"chunk1\"}}]}\n\n";
    let second = "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"chunk2\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    // The pause between the chunks is 2.5 times the window and the upstream is mid-answer (no finish yet).
    let upstream = sse_paced(vec![(0, first.into()), (100, second.into())], false).await;
    let body = bridge_body(&upstream.url).await;
    assert!(body.contains("chunk1") && body.contains("chunk2"), "missing streamed chunks in response:\n{body}");
    assert!(body.contains("event: response.completed"), "expected response.completed in response:\n{body}");
    assert_eq!(count_completed(&body), 1, "response.completed count:\n{body}");
}

fn bridge_events(events: &[SseEvent]) -> usize {
    events.iter().filter(|event| event.data.contains(r#""type":"response.completed""#)).count()
}

// go: internal/proxy/executor/responses_bridge_watchdog_test.go::TestResponsesBridgeWatchdogCancelsWhenTheProducerCloses
#[test]
fn producer_close_completes_the_stream_once_and_leaves_nothing_armed() {
    let mut bridge = busbar_translator::responses::ResponsesTranslator::new("gpt-x", true);
    let mut emitted = bridge.feed(SseEvent::data(r#"{"id":"c1","choices":[{"index":0,"delta":{"content":"hi"}}]}"#));
    emitted.extend(bridge.feed(SseEvent::data(r#"{"id":"c1","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#)));
    assert!(bridge.completion_pending(), "a deferred completion must be reported as pending");
    // The producer reaches the end of the stream on its own: its close wins and nothing stays held behind it.
    emitted.extend(bridge.finish());
    assert!(!bridge.completion_pending());
    emitted.extend(bridge.finish());
    assert_eq!(bridge_events(&emitted), 1, "response.completed count after the stream ended: {emitted:?}");
}

// go: internal/proxy/executor/responses_bridge_watchdog_test.go::TestParityWatchdogWaitsForPending
#[test]
fn completion_is_flushed_only_once_the_answer_is_closed() {
    let mut bridge = busbar_translator::responses::ResponsesTranslator::new("fixture-model", true);
    let mut emitted = bridge.feed(SseEvent::data(r#"{"choices":[{"index":0,"delta":{"content":"hi"}}]}"#));
    assert!(!bridge.completion_pending(), "an active stream is not owed a completion yet");
    assert_eq!(bridge_events(&emitted), 0, "active stream completed early");
    emitted.extend(bridge.feed(SseEvent::data(r#"{"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#)));
    assert!(bridge.completion_pending(), "pending completion was not reported");
    emitted.extend(bridge.finish());
    emitted.extend(bridge.finish());
    assert_eq!(bridge_events(&emitted), 1, "duplicate completion");
}

// ---- trae_test.go ----

// go: internal/proxy/executor/trae_test.go::TestForwardTrae_StreamsAccumulatedThought
#[tokio::test]
async fn trae_streams_the_accumulated_thought_as_deltas() {
    let upstream = mock(|_, request| {
        if request.method == "POST" && request.path.ends_with("/chat_sessions") {
            return Reply::new(200, json!({"code":0,"data":{"chat_session_id":"sess-1","message_id":"msg-1"}}).to_string()).header("content-type", "application/json");
        }
        if request.method == "GET" && request.path.contains("/events") {
            let frames = [
                "event: plan_item\ndata: {\"id\":\"p1\",\"thought\":\"Hel\"}\n\n",
                "event: plan_item\ndata: {\"id\":\"p1\",\"thought\":\"Hello\"}\n\n",
                "event: plan_item\ndata: {\"id\":\"p2\",\"thought\":\" world\"}\n\n",
                "event: token_usage\ndata: {\"prompt_tokens\":5,\"completion_tokens\":11,\"total_tokens\":16}\n\n",
                "event: done\ndata: {}\n\n",
            ];
            return Reply::new(200, frames.concat()).header("content-type", "text/event-stream");
        }
        Reply::new(404, "not found")
    })
    .await;
    let mut request = exec("trae", "work", &upstream.url, ProviderFormat::OpenAi, ClientFormat::Chat, json!({"model":"work","stream":true,"messages":[{"role":"user","content":"hi"}]}), true);
    request.credential = "jwt-token".into();
    request.auth_type = "apikey".into();
    let response = TraeExecutor.execute(request).await.unwrap();
    let (got, failed) = super::super::exec::drain(response).await;
    assert!(!failed);

    let seen = upstream.requests();
    let create = seen.iter().find(|request| request.method == "POST" && request.path.ends_with("/chat_sessions")).expect("expected create session call");
    assert_eq!(create.header("authorization"), "Cloud-IDE-JWT jwt-token");
    let create_body = create.json();
    assert_eq!(create_body["mode"], "work");
    assert!(
        create_body["initial_message"]["common_params"].as_str().unwrap_or_default().contains(r#""solo_chat_mode":"work""#),
        "expected solo_chat_mode work in common_params, got {create_body}"
    );
    let events = seen.iter().find(|request| request.method == "GET" && request.path.contains("/events")).expect("events call");
    assert!(events.query.split('&').any(|pair| pair == "reply_to_message_id=msg-1"), "expected reply_to_message_id=msg-1, got {:?}", events.query);

    for want in [r#""content":"Hel""#, r#""content":"lo""#, r#""content":" world""#, r#""finish_reason":"stop""#, r#""total_tokens":16"#, "data: [DONE]"] {
        assert!(got.contains(want), "missing {want:?} in output:\n{got}");
    }
}

// go: internal/proxy/executor/ttft_stream_test.go::TestHandleKiroStream_SetsTTFT
#[tokio::test]
async fn kiro_stream_records_first_token_time() {
    let frame = crate::providers::kiro::test_event("assistantResponseEvent", r#"{"content":"Hi"}"#);
    let upstream = mock(move |_, _| Reply::new(200, frame.clone()).header("content-type", "application/vnd.amazon.eventstream")).await;
    let mut request = exec("kiro", "claude-sonnet-4.5", &upstream.url, ProviderFormat::OpenAi, ClientFormat::Chat, json!({"model":"claude-sonnet-4.5","messages":[{"role":"user","content":"hi"}]}), true);
    request.credential = "token".into();
    request.conn_data.insert("baseUrl".into(), json!(upstream.url));
    request.conn_data.insert("region".into(), json!("us-east-1"));
    let response = crate::providers::kiro::KiroExecutor.execute(request).await.unwrap();
    let metrics = response.metrics.clone();
    let (body, _) = super::super::exec::drain(response).await;
    assert!(metrics.ttft_ms() > 0, "TTFT must be recorded for a kiro stream");
    assert!(body.contains("Hi"), "the relayed stream must carry the content: {body}");
}

// ---- stream_test.go: Codex stream handling ----

fn codex_request(url: &str, client_format: ClientFormat, stream: bool) -> crate::ExecRequest {
    exec("codex", "gpt-5", url, ProviderFormat::OpenAiResponses, client_format, json!({"model":"gpt-5","input":"hi"}), stream)
}

// go: internal/proxy/executor/stream_test.go::TestHandleCodexStream_SplitPackets
#[tokio::test]
async fn codex_stream_survives_events_split_across_tiny_reads() {
    let raw = "event: response.output_item.added\n\
        data: {\"type\":\"response.output_item.added\",\"item\":{\"id\":\"item_1\",\"type\":\"message\",\"role\":\"assistant\"}}\n\n\
        event: response.output_text.delta\n\
        data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hello, \"}\n\n\
        event: response.output_text.delta\n\
        data: {\"type\":\"response.output_text.delta\",\"delta\":\"world!\"}\n\n\
        event: response.completed\n\
        data: {\"type\":\"response.completed\"}\n\n\
        data: [DONE]\n\n";
    // Raw SSE fed in tiny 10-byte chunks to stress packet boundary splitting.
    let parts: Vec<(u64, String)> = raw.as_bytes().chunks(10).map(|part| (0, String::from_utf8(part.to_vec()).unwrap())).collect();
    let upstream = sse_paced(parts, false).await;
    let response = crate::providers::codex::CodexExecutor.execute(codex_request(&upstream.url, ClientFormat::Responses, true)).await.unwrap();
    let (body, failed) = super::super::exec::drain(response).await;
    assert!(!failed, "handleCodexStream failed:\n{body}");
    assert!(body.contains("Hello, ") && body.contains("world!"), "expected both deltas, got body: {body}");
    assert!(body.contains("[DONE]"), "expected [DONE], got body: {body}");
}

#[tokio::test]
async fn gemini_gets_the_signature_of_a_tool_call_back_from_a_messages_client() {
    let call = json!({"index":0,"id":"call_1","type":"function","function":{"name":"Write","arguments":"{}"},"extra_content":{"google":{"thought_signature":"SIG"}}});
    let complete = json!({"id":"c","choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","tool_calls":[call]}}]}).to_string();
    let chunk = json!({"id":"c","choices":[{"index":0,"finish_reason":"tool_calls","delta":{"role":"assistant","tool_calls":[call]}}]});
    let streamed = format!("data: {chunk}\n\ndata: [DONE]\n\n");
    for (stream, answer) in [(false, complete), (true, streamed)] {
        let upstream = mock(move |_, _| Reply::new(200, answer.clone())).await;
        let send = |messages: Value| {
            let mut request = exec("gemini", "gemini-3.8-flash", &upstream.url, ProviderFormat::GeminiOpenAi, ClientFormat::Claude, json!({"model":"gemini-3.8-flash","max_tokens":100,"messages":messages}), stream);
            request.session_id = format!("signature-round-trip-{stream}");
            async move { super::super::exec::drain(crate::GeminiExecutor.execute(request).await.unwrap()).await }
        };
        send(json!([{"role":"user","content":"go"}])).await;
        send(json!([
            {"role":"user","content":"go"},
            {"role":"assistant","content":[{"type":"tool_use","id":"call_1","name":"Write","input":{}}]},
            {"role":"user","content":[{"type":"tool_result","tool_use_id":"call_1","content":"ok"}]},
            {"role":"assistant","content":[{"type":"tool_use","id":"call_forgotten","name":"Write","input":{}}]},
            {"role":"user","content":[{"type":"tool_result","tool_use_id":"call_forgotten","content":"ok"}]}
        ])).await;
        let body = upstream.requests()[1].json();
        let signatures: Vec<_> = body["messages"].as_array().unwrap().iter()
            .filter_map(|message| message["tool_calls"][0].pointer("/extra_content/google/thought_signature").cloned())
            .collect();
        assert_eq!(signatures, ["SIG", "skip_thought_signature_validator"], "stream {stream}: {body}");
    }
}

// go: internal/proxy/executor/stream_test.go::TestHandleCodexStream_UpstreamErrorFailsLoud
#[tokio::test]
async fn codex_free_tier_error_surfaces_as_a_403_instead_of_an_empty_success() {
    // Upstream FreeTierError must surface as an error, never a 200 with empty content.
    let upstream = mock_fixed(200, "data: {\"type\":\"error\",\"error\":{\"type\":\"FreeTierError\",\"message\":\"Error from provider (Console): OpenCode's free tier can only be used from within OpenCode\"}}\n\ndata: [DONE]\n\n").await;
    match crate::providers::codex::CodexExecutor.execute(codex_request(&upstream.url, ClientFormat::Responses, false)).await {
        Err(busbar_core::Error::Upstream { status, body }) => {
            assert_eq!(status, 403, "expected 403 for FreeTierError");
            assert!(body.contains("free tier"), "expected upstream message preserved, got {body}");
        }
        Err(other) => panic!("expected an upstream error, got {other:?}"),
        Ok(response) => panic!("expected upstream error, got a response with status {}", response.status),
    }
}
