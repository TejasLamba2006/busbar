//! Go media extras, Fish TTS and Gemini image tests ported through engine routes.

use std::sync::{Arc, Mutex};

use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    http::{HeaderMap, Request, StatusCode, Uri},
    response::Response,
    routing::any,
};
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::support::{Resp, state};

#[derive(Clone, Debug)]
struct Cap {
    path: String,
    query: String,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Cap {
    fn header(&self, name: &str) -> &str {
        self.headers.get(name).and_then(|value| value.to_str().ok()).unwrap_or_default()
    }
}

async fn capture_with(reply: impl Fn(&Cap) -> (StatusCode, &'static str) + Send + Sync + 'static) -> (String, Arc<Mutex<Vec<Cap>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let capture = seen.clone();
    let reply = Arc::new(reply);
    let app = Router::new().fallback(any(move |uri: Uri, headers: HeaderMap, body: Bytes| {
        let capture = capture.clone();
        let reply = reply.clone();
        async move {
            let cap = Cap {
                path: uri.path().to_owned(),
                query: uri.query().unwrap_or_default().to_owned(),
                headers,
                body: body.to_vec(),
            };
            let (status, body) = reply(&cap);
            capture.lock().unwrap().push(cap);
            let mut response = Response::new(Body::from(body));
            *response.status_mut() = status;
            response.headers_mut().insert("content-type", "application/json".parse().unwrap());
            response
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { let _ = axum::serve(listener, app).await; });
    (format!("http://{address}"), seen)
}

fn seed(state: &busbar_api::ApiState, id: &str, provider: &str, priority: i64, data: Value) {
    state.repo.create_provider_connection(id, provider, "apikey", id, Some(priority), data.as_object().unwrap()).unwrap();
}

async fn drive(router: Router<busbar_api::ApiState>, state: &busbar_api::ApiState, method: &str, uri: &str, body: &str) -> Resp {
    let request = Request::builder().method(method).uri(uri).header("content-type", "application/json").body(Body::from(body.to_owned())).unwrap();
    let response = router.with_state(state.clone()).oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    Resp { status, headers, bytes }
}

fn media_routes() -> Router<busbar_api::ApiState> {
    busbar_api::media::engine_routes()
}

async fn drive_chat(state: &busbar_api::ApiState, method: &str, uri: &str, body: &str) -> Resp {
    let request = Request::builder().method(method).uri(uri).header("content-type", "application/json").body(Body::from(body.to_owned())).unwrap();
    let response = busbar_chat::routes().with_state(state.chat.clone()).oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    Resp { status, headers, bytes }
}

async fn fish_speech(body: &str) -> (Resp, Arc<Mutex<Vec<Cap>>>) {
    let (base, seen) = capture_with(|_| (StatusCode::OK, "audio-ok")).await;
    let (_file, state) = state();
    seed(&state, "c16-fish-speech", "fish-audio", 1, json!({"apiKey":"fish-test","baseUrl":base}));
    let response = drive(media_routes(), &state, "POST", "/v1/audio/speech", body).await;
    (response, seen)
}

#[tokio::test]
// go: internal/handlers/media/extras_endpoints_test.go::TestEstimateAnthropicTokens
async fn estimate_anthropic_tokens_counts_empty_and_simple_message() {
    let (_file, state) = state();
    for (name, body, expected) in [("empty", r#"{}"#, 1), ("simple message", r#"{"messages":[{"role":"user","content":"hello"}]}"#, 2)] {
        let response = drive_chat(&state, "POST", "/messages/count_tokens", body).await;
        assert_eq!(response.status, StatusCode::OK, "{name}: {}", response.text());
        assert_eq!(response.json()["input_tokens"], expected, "{name}");
    }
}

#[tokio::test]
// go: internal/handlers/media/extras_endpoints_test.go::TestHandleCountTokens
async fn count_tokens_returns_positive_input_token_count() {
    let (_file, state) = state();
    let resp = drive_chat(&state, "POST", "/messages/count_tokens", r#"{"messages":[{"role":"user","content":"hello world"}]}"#).await;
    assert_eq!(resp.status, StatusCode::OK, "{}", resp.text());
    assert!(resp.json()["input_tokens"].as_u64().is_some_and(|tokens| tokens > 0), "{}", resp.text());
    assert_eq!(resp.json()["input_tokens"], 3);
}

#[tokio::test]
// go: internal/handlers/media/extras_endpoints_test.go::TestHandleModelsInfo
async fn models_info_resolves_model_or_returns_missing_database_lookup_status() {
    let (_file, state) = state();
    let response = drive_chat(&state, "GET", "/models/info?id=openai%2Fgpt-4", "").await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let info = response.json();
    assert_eq!(info["id"], "openai/gpt-4");
    assert_eq!(info["object"], "model");
    assert_eq!(info["owned_by"], "openai");
    assert_eq!(info["endpoint"], "/v1/chat/completions");
    let context = info["context_window"].as_u64().unwrap();
    let output = info["max_output_tokens"].as_u64().unwrap();
    assert_eq!(info["context_length"], context);
    assert_eq!(info["max_completion_tokens"], output);
    assert_eq!(info["max_input_tokens"].as_u64().unwrap(), context - output);
    // An image model must not advertise the chat lane (#2291).
    let image = drive_chat(&state, "GET", "/models/info?id=openai%2Fdall-e-3", "").await;
    assert_eq!(image.status, StatusCode::OK, "{}", image.text());
    assert_eq!(image.json()["endpoint"], "/v1/images/generations");
}

#[tokio::test]
// go: internal/handlers/media/extras_endpoints_test.go::TestHandleModelsInfo_missingID
async fn models_info_without_id_is_bad_request() {
    let (_file, state) = state();
    let response = drive_chat(&state, "GET", "/models/info", "").await;
    assert_eq!(response.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
// go: internal/handlers/media/extras_endpoints_test.go::TestHandleModelsByKind
async fn models_by_image_kind_lists_at_least_one_model() {
    let (_file, state) = state();
    let response = drive_chat(&state, "GET", "/models/image", "").await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let body = response.json();
    assert_eq!(body["object"], "list");
    let data = body["data"].as_array().unwrap();
    assert!(!data.is_empty());
    // Every entry is an addressable "{provider}/{model}" id on the image lane.
    for model in data {
        let id = model["id"].as_str().unwrap();
        let owner = model["owned_by"].as_str().unwrap();
        assert!(id.starts_with(&format!("{owner}/")), "{id}");
        assert_eq!(model["kind"], "image", "{id}");
        assert_eq!(model["endpoint"], "/v1/images/generations", "{id}");
        assert_eq!(model["object"], "model", "{id}");
    }
}

#[tokio::test]
// go: internal/handlers/media/extras_endpoints_test.go::TestHandleModelsByKind_tts
async fn models_by_tts_kind_lists_elevenlabs() {
    let (_file, state) = state();
    let response = drive_chat(&state, "GET", "/models/tts", "").await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let body = response.json();
    let eleven = body["data"].as_array().unwrap().iter().find(|model| model["id"] == "elevenlabs").expect("elevenlabs in the TTS list");
    assert_eq!(eleven["kind"], "tts");
    assert_eq!(eleven["owned_by"], "elevenlabs");
    assert_eq!(eleven["endpoint"], "/v1/audio/speech");
}

#[tokio::test]
// go: internal/handlers/media/extras_endpoints_test.go::TestHandleAudioVoices_missingProvider
async fn voices_without_provider_returns_bad_request() {
    let (_file, state) = state();
    let response = drive(media_routes(), &state, "GET", "/v1/audio/voices", "").await;
    assert_eq!(response.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
// go: internal/handlers/media/extras_endpoints_test.go::TestHandleAudioVoices_unknownProvider
async fn voices_unknown_provider_returns_not_found() {
    let (_file, state) = state();
    let response = drive(media_routes(), &state, "GET", "/v1/audio/voices?provider=nonexistent", "").await;
    assert_eq!(response.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
// go: internal/handlers/media/fish_tts_test.go::TestForwardFishTTS_WireShape
async fn fish_tts_sends_model_header_and_synthesis_body() {
    let (response, seen) = fish_speech(r#"{"model":"fish/s2.1-pro","input":"hello world","voice":"alloy"}"#).await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let caps = seen.lock().unwrap();
    assert_eq!(caps[0].path, "/");
    assert_eq!(caps[0].header("model"), "s2.1-pro");
    assert_eq!(caps[0].header("authorization"), "Bearer fish-test");
    let body: Value = serde_json::from_slice(&caps[0].body).unwrap();
    assert_eq!(body["text"], "hello world");
    assert_eq!(body["format"], "mp3");
    assert!(body.get("reference_id").is_none());
}

#[tokio::test]
// go: internal/handlers/media/fish_tts_test.go::TestForwardFishTTS_BareModelIsNotAVoice
async fn fish_tts_bare_model_is_not_used_as_reference_voice() {
    let (response, seen) = fish_speech(r#"{"model":"fish/s2.1-pro-free","input":"hi"}"#).await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let caps = seen.lock().unwrap();
    assert_eq!(caps[0].header("model"), "s2.1-pro-free");
    assert!(serde_json::from_slice::<Value>(&caps[0].body).unwrap().get("reference_id").is_none());
}

#[tokio::test]
// go: internal/handlers/media/fish_tts_test.go::TestForwardFishTTS_BodyVoiceBecomesReferenceID
async fn fish_tts_uses_explicit_body_voice_as_reference() {
    let (response, seen) = fish_speech(r#"{"model":"fish/s2.1-pro","input":"hi","voice":"voice-abc"}"#).await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let caps = seen.lock().unwrap();
    let body: Value = serde_json::from_slice(&caps[0].body).unwrap();
    assert_eq!(body["reference_id"], "voice-abc");
    assert_eq!(caps[0].header("model"), "s2.1-pro");
}

#[tokio::test]
// go: internal/handlers/media/fish_tts_test.go::TestForwardFishTTS_ModelVoiceSegmentWins
async fn fish_tts_model_voice_segment_wins_over_body_voice() {
    let (response, seen) = fish_speech(r#"{"model":"fish/s2.1-pro/voice-in-model","input":"hi","voice":"voice-in-body"}"#).await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let caps = seen.lock().unwrap();
    let body: Value = serde_json::from_slice(&caps[0].body).unwrap();
    assert_eq!(body["reference_id"], "voice-in-model");
    assert_eq!(caps[0].header("model"), "s2.1-pro");
}

#[tokio::test]
// go: internal/handlers/media/fish_tts_test.go::TestForwardFishTTS_ResponseFormat
async fn fish_tts_forwards_response_format() {
    let (response, seen) = fish_speech(r#"{"model":"fish/s2.1-pro","input":"hi","response_format":"wav"}"#).await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let caps = seen.lock().unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&caps[0].body).unwrap()["format"], "wav");
}

#[test]
// go: internal/handlers/media/fish_tts_test.go::TestFishAudioModelsRegisteredAsTTS
fn fish_audio_model_kinds_are_registered_through_both_aliases() {
    for model in ["s2.1-pro-free", "s2.1-pro", "s2-pro", "s1"] {
        for provider in ["fish-audio", "fish"] {
            assert_eq!(busbar_providers::models::provider_model_kind(provider, model), Some("tts"), "{provider}/{model}");
        }
    }
}



#[tokio::test]
// go: internal/handlers/media/extras_endpoints_test.go::TestHandleSearch_MissingModel
async fn search_without_model_is_bad_request() {
    let (_file, state) = state();
    let response = drive(media_routes(), &state, "POST", "/v1/search", r#"{"query":"hello"}"#).await;
    assert_eq!(response.status, StatusCode::BAD_REQUEST);
}

/// A chat account must not be guessed (it needs a model name); a search account can be.
#[tokio::test]
async fn search_without_model_uses_the_first_search_account() {
    let (_file, state) = state();
    let (url, seen) = capture_with(|_| (StatusCode::OK, r#"{"results":[]}"#)).await;
    seed(&state, "chat", "openai", 1, json!({"apiKey":"sk-chat","baseUrl":url}));
    let refused = drive(media_routes(), &state, "POST", "/v1/search", r#"{"query":"hello"}"#).await;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST);
    assert!(refused.text().contains("no search account"), "{}", refused.text());
    assert!(seen.lock().unwrap().is_empty(), "nothing is sent to a guessed provider");

    seed(&state, "second", "exa", 3, json!({"apiKey":"sk-second","baseUrl":url}));
    seed(&state, "first", "tavily", 2, json!({"apiKey":"sk-first","baseUrl":url}));
    let found = drive(media_routes(), &state, "POST", "/v1/search", r#"{"query":"hello"}"#).await;
    assert_eq!(found.status, StatusCode::OK, "{}", found.text());
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert!(seen[0].header("authorization").contains("sk-first") || String::from_utf8_lossy(&seen[0].body).contains("sk-first"));
}

#[tokio::test]
// go: internal/handlers/media/extras_endpoints_test.go::TestHandleScrape_MissingModel
async fn scrape_without_model_is_bad_request() {
    let (_file, state) = state();
    let response = drive(media_routes(), &state, "POST", "/v1/scrape", r#"{"url":"https://example.com"}"#).await;
    assert_eq!(response.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
// go: internal/handlers/media/extras_endpoints_test.go::TestHandleWebFetch_missingFields
async fn web_fetch_missing_fields_are_rejected() {
    let (_file, state) = state();
    for body in [r#"{}"#, r#"{"model":"jina-reader/fetch"}"#, r#"{"url":"https://example.com"}"#] {
        let response = drive(media_routes(), &state, "POST", "/v1/web/fetch", body).await;
        assert!(matches!(response.status, StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND), "{}: {}", response.status, response.text());
    }
}

#[tokio::test]
// go: internal/handlers/media/extras_endpoints_test.go::TestHandleOllamaChat
async fn ollama_chat_alias_forwards_chat_completions() {
    let (base, seen) = capture_with(|_| (
        StatusCode::OK,
        r#"{"id":"chatcmpl-test","object":"chat.completion","choices":[{"index":0,"message":{"role":"assistant","content":"Hello!"},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}}"#,
    )).await;
    let (_file, state) = state();
    seed(&state, "c16-ollama-chat", "openai", 1, json!({"apiKey":"sk-test","baseUrl":base}));
    let response = drive_chat(&state, "POST", "/api/chat", r#"{"model":"openai/gpt-4","messages":[{"role":"user","content":"hi"}],"stream":false}"#).await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let reply = response.json();
    assert!(reply["choices"].is_array(), "{reply}");
    assert_eq!(reply["choices"][0]["message"]["content"], "Hello!");
    let caps = seen.lock().unwrap();
    assert_eq!(caps.len(), 1);
    assert_eq!(caps[0].path, "/v1/chat/completions");
    assert_eq!(caps[0].header("authorization"), "Bearer sk-test");
    let sent: Value = serde_json::from_slice(&caps[0].body).unwrap();
    assert_eq!(sent["messages"][0]["content"], "hi");
}

#[tokio::test]
// go: internal/handlers/media/extras_endpoints_test.go::TestHandleSearch_Success
async fn openai_search_forwards_and_returns_results() {
    let (base, seen) = capture_with(|_| (StatusCode::OK, r#"{"results":[{"title":"Result 1","url":"https://example.com/1"}]}"#)).await;
    let (_file, state) = state();
    seed(&state, "c16-search-ok", "openai", 1, json!({"apiKey":"sk-test","baseUrl":base}));
    let response = drive(media_routes(), &state, "POST", "/v1/search", r#"{"model":"openai/search","query":"golang proxy"}"#).await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    assert!(response.json()["results"].is_array());
    let caps = seen.lock().unwrap();
    assert_eq!(caps[0].path, "/v1/search");
    assert_eq!(caps[0].header("authorization"), "Bearer sk-test");
    assert_eq!(serde_json::from_slice::<Value>(&caps[0].body).unwrap()["query"], "golang proxy");
}

#[tokio::test]
// go: internal/handlers/media/extras_endpoints_test.go::TestHandleSearch_HonorsSearchURL
async fn search_honors_provider_search_url() {
    let (base, seen) = capture_with(|_| (StatusCode::OK, r#"{"results":[{"title":"Result 1","url":"https://example.com/1"}]}"#)).await;
    let (_file, state) = state();
    let _registry = busbar_providers::registry::override_for_thread("tavily", busbar_providers::registry::Endpoints { search_url: Some(format!("{base}/search")), ..busbar_providers::registry::Endpoints::none() });
    seed(&state, "c16-tavily-search-url", "tavily", 1, json!({"apiKey":"tvly-test"}));
    let response = drive(media_routes(), &state, "POST", "/v1/search", r#"{"model":"tavily/search","query":"golang"}"#).await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    assert_eq!(seen.lock().unwrap()[0].path, "/search");
}

#[tokio::test]
// go: internal/handlers/media/extras_endpoints_test.go::TestHandleSearch_UpstreamError
async fn search_preserves_upstream_unauthorized_status() {
    let (base, _) = capture_with(|_| (StatusCode::UNAUTHORIZED, r#"{"error":"invalid key"}"#)).await;
    let (_file, state) = state();
    seed(&state, "c16-search-unauthorized", "openai", 1, json!({"apiKey":"sk-test","baseUrl":base}));
    let response = drive(media_routes(), &state, "POST", "/v1/search", r#"{"model":"openai/search","query":"test"}"#).await;
    assert_eq!(response.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
// go: internal/handlers/media/extras_endpoints_test.go::TestHandleScrape_Success
async fn openai_scrape_forwards_content() {
    let (base, seen) = capture_with(|_| (StatusCode::OK, r##"{"content":{"format":"markdown","text":"# Title\nbody"}}"##)).await;
    let (_file, state) = state();
    seed(&state, "c16-scrape-ok", "openai", 1, json!({"apiKey":"sk-test","baseUrl":base}));
    let response = drive(media_routes(), &state, "POST", "/v1/scrape", r#"{"model":"openai/scrape","url":"https://example.com"}"#).await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    assert!(response.json()["content"].is_object());
    assert_eq!(seen.lock().unwrap()[0].path, "/v1/scrape");
}

#[tokio::test]
// go: internal/handlers/media/extras_endpoints_test.go::TestHandleWebFetch_jinaReader
async fn jina_web_fetch_forwards_credentials_and_normalizes_content() {
    let (base, seen) = capture_with(|_| (StatusCode::OK, r##"{"content":"# Title\nHello world"}"##)).await;
    let (_file, state) = state();
    seed(&state, "c16-jina-fetch", "jina-reader", 1, json!({"apiKey":"sk-test","baseUrl":base}));
    let response = drive(media_routes(), &state, "POST", "/v1/web/fetch", r#"{"model":"jina-reader/fetch","url":"https://example.com"}"#).await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    assert!(response.json()["content"].is_object());
    assert_eq!(seen.lock().unwrap()[0].header("authorization"), "Bearer sk-test");
}

#[tokio::test]
// go: internal/handlers/media/extras_endpoints_test.go::TestHandleWebFetch_Formats
async fn web_fetch_formats_are_forwarded_or_refused_by_provider() {
    let (base, seen) = capture_with(|_| (StatusCode::OK, r#"{"content":"ok"}"#)).await;
    let (_file, state) = state();
    seed(&state, "c16-jina-formats", "jina-reader", 1, json!({"apiKey":"sk-test","baseUrl":base}));
    seed(&state, "c16-tavily-formats", "tavily", 1, json!({"apiKey":"sk-tavily","baseUrl":base}));
    let jina_html = drive(media_routes(), &state, "POST", "/v1/web/fetch", r#"{"model":"jina-reader/fetch","url":"https://example.com","format":"html"}"#).await;
    assert_eq!(jina_html.status, StatusCode::OK, "{}", jina_html.text());
    assert_eq!(seen.lock().unwrap().last().unwrap().header("x-respond-with"), "html");
    let jina_pdf = drive(media_routes(), &state, "POST", "/v1/web/fetch", r#"{"model":"jina-reader/fetch","url":"https://example.com","format":"pdf"}"#).await;
    assert_eq!(jina_pdf.status, StatusCode::BAD_REQUEST);
    let tavily_text = drive(media_routes(), &state, "POST", "/v1/web/fetch", r#"{"model":"tavily/extract","url":"https://example.com","format":"text"}"#).await;
    assert_eq!(tavily_text.status, StatusCode::OK, "{}", tavily_text.text());
    let cap = seen.lock().unwrap().last().unwrap().clone();
    assert_eq!(serde_json::from_slice::<Value>(&cap.body).unwrap()["format"], "text");
    let tavily_html = drive(media_routes(), &state, "POST", "/v1/web/fetch", r#"{"model":"tavily/extract","url":"https://example.com","format":"html"}"#).await;
    assert_eq!(tavily_html.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
// go: internal/handlers/media/extras_endpoints_test.go::TestHandleWebFetch_firecrawl
async fn firecrawl_fetch_normalizes_markdown_content() {
    let (base, _) = capture_with(|_| (StatusCode::OK, r##"{"success":true,"data":{"markdown":"# Title"}}"##)).await;
    let (_file, state) = state();
    seed(&state, "c16-firecrawl", "firecrawl", 1, json!({"apiKey":"sk-fc-test","baseUrl":base}));
    let response = drive(media_routes(), &state, "POST", "/v1/web/fetch", r#"{"model":"firecrawl/fetch","url":"https://example.com"}"#).await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    assert_eq!(response.json()["content"]["text"], "# Title");
}

#[tokio::test]
// go: internal/handlers/media/extras_endpoints_test.go::TestHandleSearch_Keenable
async fn keenable_search_strips_non_query_fields() {
    let (base, seen) = capture_with(|_| (StatusCode::OK, r#"{"results":[{"title":"Keenable result","url":"https://example.com/1"}]}"#)).await;
    let (_file, state) = state();
    let _registry = busbar_providers::registry::override_for_thread("keenable", busbar_providers::registry::Endpoints { search_url: Some(format!("{base}/search")), ..busbar_providers::registry::Endpoints::none() });
    seed(&state, "c16-keenable-search", "keenable", 1, json!({"apiKey":"public"}));
    let response = drive(media_routes(), &state, "POST", "/v1/search", r#"{"model":"keenable/search","query":"golang release","max_results":5}"#).await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    assert_eq!(serde_json::from_slice::<Value>(&seen.lock().unwrap()[0].body).unwrap(), json!({"query":"golang release"}));
}

#[tokio::test]
// go: internal/handlers/media/extras_endpoints_test.go::TestHandleWebFetch_Keenable
async fn keenable_fetch_encodes_url_and_format_as_query_fields() {
    let (base, seen) = capture_with(|_| (StatusCode::OK, r#"{"title":"Keenable fetch","content":"fetched content"}"#)).await;
    let (_file, state) = state();
    let _registry = busbar_providers::registry::override_for_thread("keenable", busbar_providers::registry::Endpoints { fetch_url: Some(format!("{base}/fetch")), fetch_method: Some(busbar_providers::registry::HttpMethod::Get), ..busbar_providers::registry::Endpoints::none() });
    seed(&state, "c16-keenable-fetch", "keenable", 1, json!({"apiKey":"public"}));
    let response = drive(media_routes(), &state, "POST", "/v1/web/fetch", r#"{"model":"keenable/fetch","url":"https://example.com/page","format":"markdown"}"#).await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let cap = seen.lock().unwrap()[0].clone();
    assert!(cap.query.contains("url=https%3A%2F%2Fexample.com%2Fpage"), "{}", cap.query);
    assert!(cap.query.contains("format=markdown"), "{}", cap.query);
}

