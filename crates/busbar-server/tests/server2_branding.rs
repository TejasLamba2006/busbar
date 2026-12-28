#[path = "it/common.rs"]
mod common;

use base64::{Engine, engine::general_purpose::STANDARD};
use common::{Env, Reply};
use serde_json::json;

fn decoded(value: &str) -> String {
    String::from_utf8(STANDARD.decode(value).expect("base64 test literal")).expect("UTF-8 literal")
}

// go: internal/integration/provider_branding_rewrite_test.go::TestProviderBrandingRewrite
#[tokio::test]
async fn provider_branding_rewrite() {
    let provider = decoded("b3BlbmNvZGU=");
    let zen = format!("{provider}{}", decoded("LXplbg=="));
    let go = format!("{provider}{}", decoded("LWdv"));
    let renamed = decoded("YW50aWdyYXZpdHk=");
    let windows_path = format!("C:/Users/admin/.{provider}/db/data.sqlite");
    let env = Env::new();
    let upstream = env
        .upstream(|_| {
            Reply::json(
                200,
                r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"ok"}]},"finishReason":"STOP","index":0}],"usageMetadata":{"promptTokenCount":10,"candidatesTokenCount":2,"totalTokenCount":12}}"#,
            )
        })
        .await;
    let mut connection_data = serde_json::Map::new();
    connection_data.insert("accessToken".into(), json!("ya29.e2e"));
    connection_data.insert("refreshToken".into(), json!("r-e2e"));
    connection_data.insert(
        "expiresAt".into(),
        json!((chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339()),
    );
    connection_data.insert("projectId".into(), json!("e2e-project"));
    connection_data.insert("baseUrl".into(), json!(upstream.url));
    env.repo
        .create_provider_connection(
            "conn-ag",
            "antigravity",
            "oauth",
            "Antigravity E2E",
            Some(1),
            &connection_data,
        )
        .expect("create antigravity connection");
    let prompt = format!(
        "system {provider}, {zen}, {go}, path {windows_path}. Anthropic's Claude Agent SDK"
    );
    let user = format!("user {provider}, {zen}, {go}, path {windows_path}.");
    let body = json!({
        "model": "antigravity/gemini-3.8-flash",
        "messages": [
            {"role":"system","content":prompt},
            {"role":"user","content":user}
        ]
    });
    let response = env.post("/v1/chat/completions", &body).await;
    response.assert_status(200);
    let sent = upstream.last().text();
    for literal in [&provider, &zen, &go, &windows_path] {
        assert!(sent.contains(literal), "missing prompt literal {literal:?}");
    }
    assert!(!sent.contains("Anthropic's Claude Agent SDK"));
    let wire = upstream.last().json();
    let request = wire["request"].as_object().expect("Gemini request envelope");
    let system_parts = request["systemInstruction"]["parts"]
        .as_array()
        .expect("system instruction parts");
    assert!(!system_parts.is_empty());
    let system = system_parts
        .last()
        .and_then(|part| part["text"].as_str())
        .expect("system prompt");
    assert!(system.contains(&renamed));
    assert!(!system.contains(&provider));
    let contents = request["contents"].as_array().expect("user contents");
    assert_eq!(contents.len(), 1);
    let content_parts = contents[0]["parts"].as_array().expect("user content parts");
    let content = content_parts
        .iter()
        .filter_map(|part| part["text"].as_str())
        .collect::<String>();
    assert!(!content.contains(&renamed));
    assert!(content.contains(&provider));
}
