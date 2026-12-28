mod common;

use axum::http::StatusCode;
use common::{Fixture, Reply, call, fixture, spawn_mock};
use busbar_providers::caps::get_capabilities_for_model;
use serde_json::{Value, json};

fn seed_antigravity(f: &Fixture, id: &str, base_url: &str) {
    f.insert_conn(
        "antigravity",
        id,
        1,
        &json!({
            "accessToken": "test-access-token",
            "baseUrl": base_url,
            "projectId": "test-project",
            "providerSpecificData": {"projectId": "test-project"}
        })
        .to_string(),
    );
}

async fn post_chat(f: &Fixture, body: Value) -> (StatusCode, String) {
    let (status, _, response) = call(&f.app(), "/chat/completions", &body).await;
    (status, response)
}

// go: internal/handlers/chat/gemini38_e2e_test.go::TestE2E_Gemini38_FlashHigh_NonStream_ToolCall
#[tokio::test]
async fn gemini38_flash_high_nonstream_tool_call() {
    let caps = get_capabilities_for_model("antigravity", "gemini-3.8-flash-high");
    assert!(
        caps.vision && caps.reasoning && caps.search && caps.tools,
        "capabilities: {caps:?}"
    );
    assert_eq!(
        busbar_translator::gemini::antigravity::normalize_antigravity_model("gemini-3.8-flash-high"),
        "gemini-3.8-flash-high"
    );
    assert_eq!(
        busbar_translator::gemini::antigravity::normalize_antigravity_model("gemini-3.8-flash"),
        "gemini-3.8-flash-medium"
    );

    let upstream = spawn_mock(|_, _| {
        Reply::json(200, &json!({"response": {
            "candidates": [{"content": {"parts": [{"thoughtSignature": "sig", "functionCall": {"name": "get_weather_ide", "args": {"location": "Jakarta"}}}]}, "finishReason": "STOP"}],
            "usageMetadata": {"promptTokenCount": 50, "candidatesTokenCount": 20, "cachedContentTokenCount": 5}
        }}).to_string())
    }).await;
    let f = fixture();
    seed_antigravity(&f, "ag-38", &upstream.url);

    let (status, response) = post_chat(&f, json!({
        "model": "antigravity/gemini-3.8-flash-high",
        "messages": [{"role": "user", "content": "Weather in Jakarta?"}],
        "tools": [{"type": "function", "function": {"name": "get_weather", "description": "Get weather", "parameters": {
            "type": "object", "properties": {"coords": {"type": "array", "prefixItems": [{"type": "number"}, {"type": "number"}]}}
        }}}],
        "reasoning_effort": "high"
    })).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let response: Value = serde_json::from_str(&response).expect("response JSON");
    assert_eq!(
        response["choices"][0]["message"]["tool_calls"][0]["function"]["name"],
        "get_weather"
    );
    assert_eq!(
        response["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"],
        "{\"location\":\"Jakarta\"}"
    );
    assert_eq!(response["usage"]["prompt_tokens"], 50);
    assert_eq!(response["usage"]["completion_tokens"], 20);
    assert_eq!(upstream.hits(), 1);
    let wire = upstream.bodies.lock();
    let envelope = wire.first().expect("upstream request body");
    assert_eq!(envelope["model"], "gemini-3.8-flash-high");
    let request = &envelope["request"];
    assert_eq!(
        request["tools"][0]["functionDeclarations"][0]["name"],
        "get_weather_ide"
    );
    assert!(
        request.to_string().find("prefixItems").is_none(),
        "request: {request}"
    );
}

// go: internal/handlers/chat/gemini38_e2e_test.go::TestE2E_Gemini38_FlashHigh_MultiTurn_ToolCall
#[tokio::test]
async fn gemini38_flash_high_multiturn_tool_call() {
    let upstream = spawn_mock(|_, _| Reply::json(200, r#"{"response":{"candidates":[{"content":{"parts":[{"text":"The weather in Jakarta is 32°C and sunny."}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":80,"candidatesTokenCount":15}}}"#)).await;
    let f = fixture();
    seed_antigravity(&f, "ag-38-multi", &upstream.url);
    let (status, response) = post_chat(&f, json!({
        "model": "antigravity/gemini-3.8-flash-high",
        "messages": [
            {"role": "user", "content": "Weather in Jakarta?"},
            {"role": "assistant", "content": null, "tool_calls": [{"id": "call_weather_123", "type": "function", "function": {"name": "get_weather", "arguments": "{\"location\":\"Jakarta\"}"}}]},
            {"role": "tool", "tool_call_id": "call_weather_123", "content": "{\"temp\":32,\"condition\":\"sunny\"}"},
            {"role": "user", "content": "Thanks, summarize."}
        ],
        "tools": [{"type": "function", "function": {"name": "get_weather", "parameters": {"type": "object", "properties": {"location": {"type": "string"}}}}}]
    })).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let response: Value = serde_json::from_str(&response).expect("response JSON");
    assert!(
        response["choices"][0]["message"]["content"]
            .as_str()
            .is_some_and(|text| text.contains("Jakarta") && text.contains("32")),
        "{response}"
    );
    assert_eq!(upstream.hits(), 1);
}

// go: internal/handlers/chat/gemini38_e2e_test.go::TestTranslator_Gemini38_ToolSchema_PrefixItems
#[test]
fn translator_gemini38_tool_schema_prefix_items() {
    let schema = json!({"type":"object","properties":{"coords":{"type":"array","prefixItems":[{"type":"number"},{"type":"number"}]}}});
    let cleaned = busbar_translator::shared::schema::clean_parameters_schema(&schema);
    assert_eq!(cleaned["properties"]["coords"]["items"]["type"], "number");
    assert!(cleaned.get("prefixItems").is_none());
}

// go: internal/handlers/chat/gemini38_e2e_test.go::TestE2E_Gemini38_FlashHigh_Stream_ToolCall
#[tokio::test]
async fn gemini38_flash_high_stream_tool_call() {
    let upstream = spawn_mock(|_, body| {
        assert_eq!(body["model"], "gemini-3.8-flash-high");
        Reply::json(200, &format!("data: {}\n\ndata: [DONE]\n\n", json!({"response":{"candidates":[{"content":{"parts":[{"thoughtSignature":"sig","functionCall":{"name":"get_weather_ide","args":{"location":"Jakarta"}}}]},"finishReason":"STOP"}]}}))).header("content-type", "text/event-stream")
    }).await;
    let f = fixture();
    seed_antigravity(&f, "ag-38-stream", &upstream.url);
    let (status, response) = post_chat(&f, json!({
        "model": "antigravity/gemini-3.8-flash-high",
        "messages": [{"role": "user", "content": "Weather in Jakarta?"}],
        "stream": true,
        "tools": [{"type": "function", "function": {"name": "get_weather", "parameters": {"type": "object", "properties": {"location": {"type": "string"}}}}}]
    })).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert!(
        response.contains("get_weather") && response.contains("tool_calls"),
        "{response}"
    );
    assert_eq!(upstream.hits(), 1);
}
