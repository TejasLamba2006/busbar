//! Providers with bespoke wires: AWS Bedrock event streams and the Gemini web site.
use base64::Engine;
use serde_json::{Value, json};

use crate::common::*;

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

fn string_header(name: &str, value: &str) -> Vec<u8> {
    let mut out = vec![name.len() as u8];
    out.extend_from_slice(name.as_bytes());
    out.push(7);
    out.extend_from_slice(&(value.len() as u16).to_be_bytes());
    out.extend_from_slice(value.as_bytes());
    out
}

/// One AWS event-stream frame: prelude, CRC, headers, payload, message CRC.
fn event_frame(headers: &[u8], payload: &[u8]) -> Vec<u8> {
    let total = 16 + headers.len() + payload.len();
    let mut out = vec![0; total];
    out[0..4].copy_from_slice(&(total as u32).to_be_bytes());
    out[4..8].copy_from_slice(&(headers.len() as u32).to_be_bytes());
    let prelude = crc32(&out[..8]);
    out[8..12].copy_from_slice(&prelude.to_be_bytes());
    out[12..12 + headers.len()].copy_from_slice(headers);
    out[12 + headers.len()..total - 4].copy_from_slice(payload);
    let message = crc32(&out[..total - 4]);
    out[total - 4..].copy_from_slice(&message.to_be_bytes());
    out
}

fn bedrock_event_stream(events: &[&str]) -> Vec<u8> {
    let mut body = Vec::new();
    for event in events {
        let payload = json!({"bytes": base64::engine::general_purpose::STANDARD.encode(event)}).to_string();
        let mut headers = string_header(":event-type", "chunk");
        headers.extend(string_header(":message-type", "event"));
        body.extend(event_frame(&headers, payload.as_bytes()));
    }
    body
}

fn add_bedrock_connection(env: &Env, up: &Upstream) {
    env.repo
        .create_provider_connection(
            "conn-bedrock",
            "bedrock",
            "apikey",
            "Bedrock Integration",
            None,
            json!({
                "apiKey": "wJalrXUtnFEMI-secret",
                "baseUrl": up.url,
                "providerSpecificData": {"accessKeyId": "AKIAIOSFODNN7EXAMPLE", "region": "us-east-1"},
            })
            .as_object()
            .expect("data"),
        )
        .expect("create bedrock connection");
    let stored = env
        .repo
        .get_provider_connection_by_id("conn-bedrock")
        .expect("read back")
        .expect("bedrock connection was not stored");
    assert!(
        stored.data.contains(&up.url),
        "bedrock connection stored {:?}, want the fake upstream URL",
        stored.data
    );
}

// go: internal/integration/bedrock_test.go::TestBedrockStreamingUnwrapsEventStreamIntoSSE
#[tokio::test]
async fn bedrock_streaming_unwraps_event_stream_into_sse() {
    let env = Env::new();
    let body = bedrock_event_stream(&[
        r#"{"type":"message_start","message":{"id":"msg_1","usage":{"input_tokens":11,"output_tokens":1}}}"#,
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hello from Bedrock"}}"#,
        r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":7}}"#,
        r#"{"type":"message_stop"}"#,
    ]);
    let up = env
        .upstream(move |_| Reply::new(200, "application/vnd.amazon.eventstream", body.clone()))
        .await;
    add_bedrock_connection(&env, &up);
    let res = env
        .post(
            "/v1/chat/completions",
            &chat_body("bedrock/us.anthropic.claude-sonnet-5", true),
        )
        .await;
    res.assert_status(200);
    assert!(res.header("content-type").contains("text/event-stream"), "Content-Type = {}", res.header("content-type"));
    assert!(res.text().contains("Hello from Bedrock"), "stream body missing the decoded text delta: {}", res.trunc());
    let payloads = sse_data_lines(&res.text());
    assert_eq!(payloads.last().map(String::as_str), Some("[DONE]"), "frames: {payloads:?}");

    let sent = up.last();
    assert!(
        sent.header("authorization")
            .starts_with("AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/"),
        "upstream Authorization = {:?}, want a SigV4 credential scope",
        sent.header("authorization")
    );
    assert!(!sent.header("x-amz-date").is_empty(), "upstream request carries no x-amz-date");
    let wire = sent.json();
    assert_eq!(wire["model"], Value::Null, "upstream body carries a model, which Bedrock rejects");
    assert_eq!(wire["anthropic_version"], "bedrock-2023-05-31");
    assert!(wire.get("stream").is_none(), "upstream body still carries stream, which Bedrock rejects");
    assert!(
        sent.path.contains("/model/us.anthropic.claude-sonnet-5/invoke-with-response-stream"),
        "upstream path = {:?}",
        sent.path
    );
}

// go: internal/integration/bedrock_test.go::TestBedrockNonStreamingInvokePassesThrough
#[tokio::test]
async fn bedrock_non_streaming_invoke_passes_through() {
    let env = Env::new();
    let up = env
        .upstream(|_| {
            Reply::json(
                200,
                r#"{"id":"msg_2","type":"message","role":"assistant","content":[{"type":"text","text":"non-streaming answer"}],"stop_reason":"end_turn","usage":{"input_tokens":5,"output_tokens":4}}"#,
            )
        })
        .await;
    add_bedrock_connection(&env, &up);
    let res = env
        .post(
            "/v1/chat/completions",
            &chat_body("bedrock/us.anthropic.claude-sonnet-5", false),
        )
        .await;
    res.assert_status(200);
    assert!(res.text().contains("non-streaming answer"), "response body missing the upstream text: {}", res.trunc());
    assert!(up.last().path.ends_with("/invoke"), "upstream path = {:?}", up.last().path);
}

fn gemini_web_registry_line(id: &str, category: &str, display_name: &str) -> String {
    let model = json!([
        id, category, "Fastest answers", [2, 140, 1], null, null, null, null, null, null, null,
        display_name, "Fastest answers"
    ]);
    let mut payload = vec![Value::Null; 19];
    payload[15] = json!([model]);
    payload[16] = json!([9, 38]);
    payload[17] = json!([2, 140, 115]);
    let encoded = Value::Array(payload).to_string();
    json!([["wrb.fr", "otAQ7b", encoded]]).to_string()
}

fn gemini_web_stream_body(answer: &str, model_id: &str) -> String {
    let mut out = String::from(")]}'\n\n");
    for i in 1..=answer.len() {
        let mut candidate = vec![Value::Null; 9];
        candidate[0] = json!("rc_test");
        candidate[1] = json!([&answer[..i]]);
        let mut payload = vec![Value::Null; 5];
        payload[1] = json!(["c_test", "r_test"]);
        payload[4] = json!([candidate]);
        payload.push(json!({"40": model_id, "26": "ctx-token"}));
        let encoded = Value::Array(payload).to_string();
        let envelope = json!([["wrb.fr", null, encoded]]).to_string();
        out.push_str(&format!("177\n{envelope}\n"));
    }
    out.push_str("[[\"e\",11,null,null,22118]]\n");
    out
}

fn gemini_web_site(model_id: &'static str, answer: &'static str) -> impl Fn(&UpReq) -> Reply + Send + Sync + 'static {
    move |req| {
        if req.path.ends_with("/batchexecute") {
            Reply::json(
                200,
                &format!(")]}}'\n\n{}\n", gemini_web_registry_line(model_id, "Flash-Lite", "3.5 Flash-Lite")),
            )
        } else if req.path.contains("StreamGenerate") {
            Reply::new(200, "text/plain; charset=utf-8", gemini_web_stream_body(answer, model_id))
        } else if req.path.ends_with("/app") {
            Reply::new(
                200,
                "text/html",
                r#"<html><script>window.WIZ_global_data = {"cfb2h":"boq_test-bl","FdrFJe":"1234567890","Ylro7b":"pctx"}}</script></html>"#,
            )
        } else {
            Reply::new(404, "text/plain", "404 page not found")
        }
    }
}

fn gemini_web_streamed_content(body: &str) -> String {
    sse_data_lines(body)
        .iter()
        .filter(|payload| payload.as_str() != "[DONE]")
        .filter_map(|payload| serde_json::from_str::<Value>(payload).ok())
        .flat_map(|chunk| chunk["choices"].as_array().cloned().unwrap_or_default())
        .filter_map(|choice| choice["delta"]["content"].as_str().map(str::to_owned))
        .collect()
}

// go: internal/integration/gemini_web_test.go::TestGeminiWebServesAChatClient
#[tokio::test]
async fn gemini_web_serves_a_chat_client() {
    let env = Env::new();
    let up = env.upstream(gemini_web_site("cf41b0e0dd7d53e5", "the site answered")).await;
    env.add_connection("conn-gemini-web", "gemini-web", "Gemini Web", &up, "").await;
    let res = env
        .post(
            "/v1/chat/completions",
            &json!({
                "model": "gemini-web/gemini-3.1-flash-lite",
                "stream": false,
                "messages": [{"role": "user", "content": "hello"}],
            }),
        )
        .await;
    res.assert_status(200);
    let completion = res.json();
    assert_eq!(completion["object"], "chat.completion", "{}", res.trunc());
    let choices = completion["choices"].as_array().cloned().unwrap_or_default();
    assert_eq!(choices.len(), 1, "choices: {}", res.trunc());
    assert!(
        choices[0]["message"]["content"].as_str().unwrap_or_default().contains("the site answered"),
        "want the site's answer: {}",
        res.trunc()
    );
    assert_ne!(completion["usage"]["prompt_tokens"].as_i64().unwrap_or(0), 0, "prompt_tokens = 0");
    assert_ne!(completion["usage"]["completion_tokens"].as_i64().unwrap_or(0), 0, "completion_tokens = 0");
}

// go: internal/integration/gemini_web_test.go::TestGeminiWebServesAStreamingChatClient
#[tokio::test]
async fn gemini_web_serves_a_streaming_chat_client() {
    let env = Env::new();
    let up = env.upstream(gemini_web_site("cf41b0e0dd7d53e5", "the site answered")).await;
    env.add_connection("conn-gemini-web", "gemini-web", "Gemini Web", &up, "").await;
    let res = env
        .post(
            "/v1/chat/completions",
            &json!({
                "model": "gemini-web/gemini-3.1-flash-lite",
                "stream": true,
                "messages": [{"role": "user", "content": "hello"}],
            }),
        )
        .await;
    res.assert_status(200);
    let body = res.text();
    assert!(body.contains("chat.completion.chunk"), "the stream carries no chat completion chunk:\n{}", res.trunc());
    assert_eq!(gemini_web_streamed_content(&body), "the site answered");
    assert!(body.contains("data: [DONE]"), "the stream carries no terminator:\n{}", res.trunc());
}
