//! ACP credentials through the chat route: a bad `sourceConnection` is a 502 from the gateway,
//! raised before any agent process starts (Go `acpError`).

use serde_json::{Value, json};

use crate::common::{call, chat, fixture};

#[tokio::test]
async fn a_source_connection_of_the_wrong_provider_is_a_bad_gateway() {
    let f = fixture();
    f.insert_conn("openai", "acp-src", 1, r#"{"apiKey":"sk-x"}"#);
    let data = json!({"providerSpecificData":{"sourceConnection":"acp-src"}});
    f.insert_conn("agy-acp", "acp-1", 1, &data.to_string());
    let (status, _, text) = call(&f.app(), "/chat/completions", &chat("agy-acp/gemini-3-flash")).await;
    assert_eq!(status, 502, "{text}");
    let body: Value = serde_json::from_str(&text).expect("json error");
    let message = body["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("is provider \"openai\", want antigravity"), "{text}");
}

#[tokio::test]
async fn a_missing_source_connection_is_a_bad_gateway() {
    let f = fixture();
    f.insert_conn("agy-acp", "acp-2", 1, r#"{"sourceConnection":"nowhere"}"#);
    let (status, _, text) = call(&f.app(), "/chat/completions", &chat("agy-acp/gemini-3-flash")).await;
    assert_eq!(status, 502, "{text}");
    assert!(text.contains("referenced antigravity connection \\\"nowhere\\\" not found"), "{text}");
}

#[tokio::test]
async fn a_connection_without_any_token_is_a_bad_gateway() {
    let f = fixture();
    f.insert_conn("agy-acp", "acp-3", 1, r#"{"accessToken":"only-access"}"#);
    let (status, _, text) = call(&f.app(), "/chat/completions", &chat("agy-acp/gemini-3-flash")).await;
    assert_eq!(status, 502, "{text}");
    assert!(text.contains("carries no accessToken/refreshToken and no sourceConnection"), "{text}");
}
