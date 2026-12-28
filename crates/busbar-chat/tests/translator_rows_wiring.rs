//! Translator helpers that Go calls on the request path: each test goes through the public route.

mod common;

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use axum::{Router, body::Body, http::header};
use common::{Reply, call, fixture, spawn_mock};
use busbar_db::repo::JailbreakDoc;
use serde_json::{Value, json};

const GEMINI_OK: &str = r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"ok"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":1,"candidatesTokenCount":1,"totalTokenCount":2}}"#;

async fn gemini_request(safety: Option<bool>, request: Value) -> Value {
    let upstream = spawn_mock(|_, _| Reply::json(200, GEMINI_OK)).await;
    let f = fixture();
    // `gemini` itself is the OpenAI-compatible lane; the native Gemini wire is `gemini-cli`, whose
    // Cloud Code envelope needs a project id.
    f.insert_conn(
        "gemini-cli",
        "gemini-wiring",
        1,
        &json!({"accessToken":"tok","baseUrl":format!("{}/v1internal", upstream.url),"allowPrivateNetworking":true,
            "projectId":"proj","providerSpecificData":{"projectId":"proj"}})
        .to_string(),
    );
    if let Some(safety) = safety {
        f.repo
            .save_jailbreak_preset(&JailbreakDoc {
                id: "safety".into(),
                name: "safety".into(),
                prompt: "RULES".into(),
                gemini_safety: safety,
                ..Default::default()
            })
            .expect("save preset");
        f.repo
            .set_jailbreak_model_preset("gemini-cli/gemini-2.5-pro", "safety", true)
            .expect("arm preset");
    }
    let (status, _, text) = call(&f.app(), "/chat/completions", &request).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{text}");
    let bodies = upstream.bodies.lock();
    assert_eq!(bodies.len(), 1, "one upstream call");
    // The Gemini request rides inside the `{project, model, request}` envelope.
    bodies[0]["request"].clone()
}

// go: internal/proxy/gemini.go::ForwardGemini
#[tokio::test]
async fn gemini_safety_settings_follow_the_jailbreak_switch() {
    let request =
        json!({"model":"gemini-cli/gemini-2.5-pro","messages":[{"role":"user","content":"hi"}]});
    let armed = gemini_request(Some(true), request.clone()).await;
    let settings = armed["safetySettings"].as_array().expect("safetySettings sent");
    assert_eq!(settings.len(), 4);
    assert!(settings.iter().all(|entry| entry["threshold"] == "BLOCK_NONE"));
    for off in [Some(false), None] {
        let body = gemini_request(off, request.clone()).await;
        assert!(body.get("safetySettings").is_none(), "{off:?}: {body}");
    }
}

/// A one-image HTTP host on loopback; counts its hits.
async fn image_host() -> (String, Arc<AtomicUsize>) {
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let app = Router::new().fallback(move || {
        let counter = counter.clone();
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
            axum::response::Response::builder()
                .header(header::CONTENT_TYPE, "image/png")
                .body(Body::from(&b"\x89PNG\r\n\x1a\n"[..]))
                .expect("image response")
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(async move { axum::serve(listener, app).await.expect("image host") });
    (format!("http://{address}/a.png"), hits)
}

// go: internal/handlers/chat/image_prefetch_wiring.go::prefetchImagesForTarget
#[tokio::test]
async fn remote_images_are_inlined_only_for_targets_that_cannot_fetch_them() {
    busbar_chat::image_inline::trust_loopback_image_hosts();
    let (image_url, hits) = image_host().await;
    let request = |model: &str| {
        json!({"model":model,"messages":[{"role":"user","content":[
            {"type":"text","text":"what is this"},
            {"type":"image_url","image_url":{"url":image_url}}
        ]}]})
    };

    let body = gemini_request(None, request("gemini-cli/gemini-2.5-pro")).await;
    assert_eq!(hits.load(Ordering::SeqCst), 1, "the gateway fetched the image once");
    assert_eq!(
        body["contents"][0]["parts"][1]["inlineData"]["data"], "iVBORw0KGgo=",
        "{body}"
    );

    let upstream = spawn_mock(|_, _| Reply::ok("seen")).await;
    let f = fixture();
    f.upstream_conn("openai", "openai-image", 1, &upstream.url);
    let (status, _, text) = call(&f.app(), "/chat/completions", &request("openai/gpt-4o")).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{text}");
    assert_eq!(hits.load(Ordering::SeqCst), 1, "an OpenAI upstream fetches the URL itself");
    assert_eq!(
        upstream.bodies.lock()[0]["messages"][0]["content"][1]["image_url"]["url"],
        image_url
    );
}

// go: internal/translator/client_format.go::CustomToolNamesFrom
#[tokio::test]
async fn responses_client_gets_freeform_tool_calls_in_the_custom_shape() {
    let sse = [
        r#"{"id":"c1","object":"chat.completion.chunk","model":"gpt-4o","choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"exec","arguments":"{\"input\":\"ls -la\"}"}}]}}]}"#,
        r#"{"id":"c1","object":"chat.completion.chunk","model":"gpt-4o","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":1,"completion_tokens":1}}"#,
    ]
    .iter()
    .map(|chunk| format!("data: {chunk}\n\n"))
    .collect::<String>()
        + "data: [DONE]\n\n";
    let upstream = spawn_mock(move |_, _| {
        Reply::json(200, &sse).header("content-type", "text/event-stream")
    })
    .await;
    let f = fixture();
    f.upstream_conn("openai", "custom-tool", 1, &upstream.url);
    let request = json!({
        "model":"openai/gpt-4o","stream":true,"input":"run it",
        "tools":[{"type":"custom","name":"exec","description":"run a program"}]
    });
    let (status, _, text) = call(&f.app(), "/responses", &request).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{text}");
    assert!(text.contains("response.custom_tool_call_input.done"), "{text}");
    assert!(text.contains("ls -la"), "{text}");
    assert!(!text.contains("response.function_call_arguments.done"), "{text}");
}

// go: internal/handlers/chat/fallback_forward.go::FilterToOpenAIFormatJSON
#[tokio::test]
async fn chat_body_is_filtered_before_it_leaves_for_the_upstream() {
    let upstream = spawn_mock(|_, _| Reply::ok("fine")).await;
    let f = fixture();
    f.upstream_conn("openai", "filter-chat", 1, &upstream.url);
    let request = json!({"model":"openai/gpt-4o","messages":[
        {"role":"developer","content":"be terse"},
        {"role":"user","content":[{"type":"text","text":"hi"},{"type":"thinking","thinking":"x","signature":"s"}]}
    ]});
    let (status, _, text) = call(&f.app(), "/chat/completions", &request).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{text}");
    let sent = &upstream.bodies.lock()[0];
    assert_eq!(sent["messages"][0]["role"], "system", "{sent}");
    assert_eq!(sent["messages"][1]["content"], json!([{"type":"text","text":"hi"}]), "{sent}");
}

// go: internal/handlers/chat/fallback_forward.go::FilterToOpenAIFormatJSONMap
#[tokio::test]
async fn responses_client_history_is_filtered_after_conversion() {
    let upstream = spawn_mock(|_, _| Reply::ok("fine")).await;
    let f = fixture();
    f.upstream_conn("groq", "filter-responses", 1, &upstream.url);
    let request = json!({"model":"groq/llama-3.3-70b-versatile","input":[
        {"type":"message","role":"user","content":"go"},
        {"type":"reasoning","summary":[{"text":"think"}]},
        {"type":"function_call","call_id":"c","name":"f","arguments":"{}"},
        {"type":"function_call_output","call_id":"c","output":"done"}
    ],"tools":[{"type":"function","name":"f","parameters":{"type":"object"}}]});
    let (status, _, text) = call(&f.app(), "/responses", &request).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{text}");
    let sent = upstream.bodies.lock()[0].to_string();
    assert!(!sent.contains("reasoning_content"), "groq rejects replayed reasoning: {sent}");
}

// go: internal/handlers/chat/forward_response.go::handleJSONResponse
#[tokio::test]
async fn cline_envelope_is_unwrapped_and_ollama_counters_are_recorded() {
    let completion = json!({"id":"c","object":"chat.completion","model":"m","choices":[{"index":0,"message":{"role":"assistant","content":"unwrapped"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":4}});
    // Go's empty-completion probe (`EmptyUpstreamError`) refuses a body with no `choices`, so the
    // Ollama counters can only be read from a body that also carries an answer.
    let ollama = json!({"model":"m","choices":[{"index":0,"message":{"role":"assistant","content":"native"},"finish_reason":"stop"}],"done":true,"prompt_eval_count":5,"eval_count":7});
    for (reply, expect_text) in [
        (json!({"success":true,"data":completion}), "unwrapped"),
        (ollama, "native"),
    ] {
        let reply = reply.to_string();
        let upstream = spawn_mock(move |_, _| Reply::json(200, &reply)).await;
        let f = fixture();
        f.upstream_conn("openai", "json-shapes", 1, &upstream.url);
        let (status, _, text) =
            call(&f.app(), "/chat/completions", &json!({"model":"openai/gpt-4o","messages":[{"role":"user","content":"hi"}]})).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{text}");
        assert!(text.contains(expect_text), "{text}");
        assert!(
            f.state.usage_writer.flush(std::time::Duration::from_secs(5)),
            "usage writer did not drain"
        );
        let (prompt, completion): (i64, i64) = f
            .db
            .with(|c| {
                busbar_db::SqlExt::db(c.query_row(
                    "SELECT promptTokens, completionTokens FROM usageHistory",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                ))
            })
            .expect("usage row");
        let want = if expect_text == "native" { (5, 7) } else { (3, 4) };
        assert_eq!((prompt, completion), want, "{expect_text}");
    }
}
