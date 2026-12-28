use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

use async_trait::async_trait;
use axum::{Router, body::Bytes, extract::State, http::StatusCode, routing::post};
use serde_json::{Value, json};

use super::routes;
use crate::{
    ApiState,
    media::test_support::{post as post_request, seed_connection, serve, state},
};

#[derive(Clone, Default)]
struct MockImageEdits(Arc<Mutex<Vec<(String, Value, String)>>>);

async fn mock_native_edit(response_body: &'static str) -> (String, MockImageEdits) {
    let capture = MockImageEdits::default();
    let server = Router::new()
        .route("/backend-api/codex/images/edits", post(move |State(seen): State<MockImageEdits>, headers: axum::http::HeaderMap, body: Bytes| async move {
            seen.0.lock().unwrap().push(("/backend-api/codex/images/edits".into(), serde_json::from_slice(&body).unwrap(), headers["accept"].to_str().unwrap().to_owned()));
            (StatusCode::OK, response_body)
        }))
        .with_state(capture.clone());
    let address = serve(server).await;
    (format!("http://{address}/backend-api/codex/responses"), capture)
}

#[derive(Default)]
struct ImageRefresher(AtomicUsize);

#[async_trait]
impl busbar_auth::token_refresh::TokenRefresher for ImageRefresher {
    async fn refresh(
        &self,
        _provider: &str,
        _connection: &serde_json::Map<String, Value>,
    ) -> Result<busbar_auth::token_refresh::RefreshedToken, busbar_core::Error> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(busbar_auth::token_refresh::RefreshedToken {
            access_token: "fresh-token".into(),
            refresh_token: Some("fresh-refresh".into()),
            expires_at: Some(chrono::Utc::now().timestamp() + 3600),
            extra: Default::default(),
        })
    }
}

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<(Value, String)>>>);

#[derive(Clone)]
struct MockResponses(Arc<Mutex<std::vec::IntoIter<(StatusCode, String)>>>);

async fn mock_upstream(statuses: Vec<(StatusCode, &str)>) -> (String, Capture) {
    let capture = Capture::default();
    let statuses = statuses
        .into_iter()
        .map(|(status, body)| (status, body.to_owned()))
        .collect::<Vec<_>>();
    let statuses = MockResponses(Arc::new(Mutex::new(statuses.into_iter())));
    let server = Router::new()
        .route(
            "/backend-api/codex/responses",
            post(move |State((seen, statuses)): State<(Capture, MockResponses)>, headers: axum::http::HeaderMap, body: Bytes| async move {
                let authorization = headers["authorization"].to_str().unwrap().to_owned();
                seen.0
                    .lock()
                    .unwrap()
                    .push((serde_json::from_slice(&body).unwrap(), authorization));
                let (status, response) = statuses.0.lock().unwrap().next().unwrap_or((
                    StatusCode::OK,
                    "event: response.output_item.done\ndata: {\"item\":{\"type\":\"image_generation_call\",\"result\":\"aW1hZ2U=\"}}\n\n".to_owned(),
                ));
                (status, response)
            }),
        )
        .with_state((capture.clone(), statuses));
    let address = serve(server).await;
    (
        format!("http://{address}/backend-api/codex/responses"),
        capture,
    )
}

fn router() -> Router<ApiState> {
    routes()
}

pub(super) fn plan_token(plan: &str) -> String {
    let auth = json!({"chatgpt_plan_type":plan});
    let claims = json!({"https://api.openai.com/auth":auth});
    let encoded = base64::Engine::encode(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD,
        claims.to_string(),
    );
    format!("header.{encoded}.sig")
}

async fn send_image(
    state: &ApiState,
    model: &str,
    headers: &[(&str, &str)],
) -> (StatusCode, Value) {
    let (status, _, body) = post_request(
        router(),
        state,
        "/images/generations",
        "application/json",
        json!({"model":model,"prompt":"draw a fox"})
            .to_string()
            .into_bytes(),
        headers,
    )
    .await;
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

/// Posts a raw image request and returns status, headers and the parsed body.
async fn send_body(
    state: &ApiState,
    path: &str,
    body: Value,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let (status, headers, bytes) = post_request(
        router(),
        state,
        path,
        "application/json",
        body.to_string().into_bytes(),
        &[],
    )
    .await;
    (status, headers, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// The Responses event stream for a generated image with the caller's usage object.
fn image_stream(image: &str, usage: &str) -> String {
    format!(
        "event: response.created\ndata: {{\"type\":\"response.created\",\"response\":{{\"id\":\"resp_1\"}}}}\n\n\
         event: response.image_generation_call.partial_image\ndata: {{\"partial_image_b64\":\"cG9ydGlhbA==\",\"partial_image_index\":0}}\n\n\
         event: response.output_item.done\ndata: {{\"type\":\"response.output_item.done\",\"item\":{{\"type\":\"image_generation_call\",\"result\":\"{image}\"}}}}\n\n\
         event: response.completed\ndata: {{\"type\":\"response.completed\",\"response\":{{\"id\":\"resp_1\",\"usage\":{usage}}}}}\n\n"
    )
}

fn usage_row(state: &ApiState, model: &str) -> Option<busbar_db::usage::UsageHistoryRow> {
    state
        .repo
        .get_recent_usage_history(50)
        .unwrap()
        .into_iter()
        .find(|row| row.model == model)
}

// go: internal/handlers/media/codex_image_test.go::TestHandleImages_Codex_RecordsExactUsage
#[tokio::test]
async fn codex_image_route_records_exact_usage() {
    let usage = r#"{"input_tokens":120,"output_tokens":45,"total_tokens":165,"input_tokens_details":{"cached_tokens":30},"output_tokens_details":{"reasoning_tokens":12}}"#;
    let (_dir, state) = state();
    let stream = image_stream("aW1hZ2U=", usage);
    let (base, capture) = mock_upstream(vec![(StatusCode::OK, stream.as_str())]).await;
    seed_connection(
        &state,
        "conn-codex-img",
        "codex",
        "apikey",
        1,
        json!({"apiKey":"sk-codex-TEST","baseUrl":base}),
    );
    let (status, _, body) = post_request(
        router().route_layer(axum::middleware::from_fn_with_state(state.clone(), crate::media::meter::meter)),
        &state,
        "/images/generations",
        "application/json",
        json!({"model":"codex/gpt-5.6-sol-image","prompt":"a red fox"}).to_string().into_bytes(),
        &[],
    )
    .await;
    let served: Value = serde_json::from_slice(&body).unwrap();
    assert!(state.chat.usage_writer.flush(std::time::Duration::from_secs(5)));
    assert_eq!(status, StatusCode::OK, "{served}");
    assert_eq!(capture.0.lock().unwrap()[0].0["model"], "gpt-5.6-sol", "the -image suffix is stripped for the wire");
    assert_eq!(served["data"].as_array().unwrap().len(), 1);
    assert_eq!(served["data"][0]["b64_json"], "aW1hZ2U=");
    let row = usage_row(&state, "gpt-5.6-sol").expect("a usage row for gpt-5.6-sol");
    assert_eq!((row.prompt_tokens, row.completion_tokens), (120, 45));
    assert!(row.tokens.contains(r#""cached_tokens":30"#), "{}", row.tokens);
    assert!(row.tokens.contains(r#""reasoning_tokens":12"#), "{}", row.tokens);
}

// go: internal/handlers/media/codex_image_usage_test.go::TestHandleImages_Codex_ReturnsUsageToClient
#[tokio::test]
async fn codex_image_route_returns_usage_to_client() {
    let usage = r#"{"input_tokens":120,"output_tokens":45,"total_tokens":165,"input_tokens_details":{"cached_tokens":30},"output_tokens_details":{"reasoning_tokens":12}}"#;
    let (_dir, state) = state();
    let stream = image_stream("aW1hZ2U=", usage);
    let (base, _) = mock_upstream(vec![(StatusCode::OK, stream.as_str())]).await;
    seed_connection(&state, "conn-codex-img", "codex", "apikey", 1, json!({"apiKey":"sk-codex-TEST","baseUrl":base}));
    let (status, headers, served) = send_body(
        &state,
        "/images/generations",
        json!({"model":"codex/gpt-5.6-sol-image","prompt":"a red fox"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{served}");
    let served_usage = served["usage"].as_object().expect("response carries a usage member");
    // The reported object is echoed as the upstream spelled it, details and all.
    assert_eq!(served_usage["input_tokens"], 120);
    assert_eq!(served_usage["output_tokens"], 45);
    assert_eq!(served_usage["input_tokens_details"]["cached_tokens"], 30);
    for (header, want) in [
        ("x-usage-prompt-tokens", "120"),
        ("x-usage-completion-tokens", "45"),
        ("x-usage-total-tokens", "165"),
    ] {
        assert_eq!(headers[header], want, "{header}");
    }
    assert!(
        headers["access-control-expose-headers"]
            .to_str()
            .unwrap()
            .contains("X-Usage-Total-Tokens")
    );
}

// go: internal/handlers/media/codex_image_usage_test.go::TestHandleImages_Codex_NativeEditReturnsUsageToClient
#[tokio::test]
async fn codex_native_edit_returns_usage_to_client() {
    let (_dir, state) = state();
    let (base, _) = mock_native_edit(
        r#"{"created":123,"data":[{"b64_json":"ZWRpdGVk"}],"usage":{"prompt_tokens":18,"completion_tokens":7,"total_tokens":25}}"#,
    )
    .await;
    seed_connection(&state, "conn-codex-img", "codex", "apikey", 1, json!({"apiKey":"sk-codex-TEST","baseUrl":base}));
    let (status, headers, served) = send_body(
        &state,
        "/images/generations",
        json!({"model":"codex/gpt-image-2.5","prompt":"make it blue","image":"data:image/png;base64,cmVm"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{served}");
    assert_eq!(served["usage"]["total_tokens"], 25, "native edit carries a usage member");
    assert_eq!(headers["x-usage-total-tokens"], "25");
}

// go: internal/handlers/media/codex_image_usage_test.go::TestHandleImages_Codex_NoUsageKeepsTheOldShape
#[tokio::test]
async fn codex_image_route_without_usage_keeps_the_old_shape() {
    let (_dir, state) = state();
    let (base, _) = mock_upstream(vec![]).await;
    seed_connection(&state, "conn-codex-img", "codex", "apikey", 1, json!({"apiKey":"sk-codex-TEST","baseUrl":base}));
    let (status, headers, served) = send_body(
        &state,
        "/images/generations",
        json!({"model":"codex/gpt-5.6-sol-image","prompt":"a red fox"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{served}");
    assert!(!served.to_string().contains("usage"), "an unbilled turn must not carry a usage member: {served}");
    for header in [
        "x-usage-prompt-tokens",
        "x-usage-completion-tokens",
        "x-usage-total-tokens",
        "access-control-expose-headers",
    ] {
        assert!(headers.get(header).is_none(), "{header} set on an unbilled turn");
    }
}

#[tokio::test]
async fn codex_image_route_returns_generated_image() {
    let (_dir, state) = state();
    let (base, capture) = mock_upstream(vec![]).await;
    seed_connection(
        &state,
        "image-ok",
        "codex",
        "apikey",
        1,
        json!({"apiKey":"token","baseUrl":base}),
    );
    let (status, body) = send_image(&state, "codex/gpt-5.6-sol-image", &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"][0]["b64_json"], "aW1hZ2U=");
    let calls = capture.0.lock().unwrap();
    assert_eq!(calls[0].0["model"], "gpt-5.6-sol");
    assert!(calls[0].0["tools"][0].get("model").is_none());
    assert_eq!(calls[0].0["tool_choice"], "auto");
    assert_eq!(calls[0].1, "Bearer token");
}

// go: internal/handlers/media/codex_image_test.go::TestHandleImages_Codex_NativeEditRoutesToImagesEdits
#[tokio::test]
async fn codex_native_image_edit_routes_to_edits_with_native_body() {
    let (_dir, state) = state();
    let (base, capture) = mock_native_edit(r#"{"created":123,"data":[{"b64_json":"ZWRpdGVk"}]}"#).await;
    seed_connection(&state, "codex-native-edit-c14", "codex", "apikey", 1, json!({"apiKey":"token","baseUrl":base}));
    let (status, _, body) = post_request(
        router(),
        &state,
        "/images/generations",
        "application/json",
        br#"{"model":"codex/gpt-image-2.5","prompt":"make it blue","image":"data:image/png;base64,cmVm"}"#.to_vec(),
        &[],
    ).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["data"][0]["b64_json"], "ZWRpdGVk");
    let calls = capture.0.lock().unwrap();
    assert_eq!(calls[0].0, "/backend-api/codex/images/edits");
    assert_eq!(calls[0].1["model"], "gpt-image-2.5");
    assert_eq!(calls[0].1["prompt"], "make it blue");
    assert_eq!(calls[0].1["images"][0]["image_url"], "data:image/png;base64,cmVm");
    assert_eq!(calls[0].1["n"], 1);
    assert_eq!(calls[0].1["size"], "auto");
    assert_eq!(calls[0].1["quality"], "auto");
    assert_eq!(calls[0].1["background"], "auto");
    assert_eq!(calls[0].2, "application/json");
    assert!(calls[0].1.get("tools").is_none());
}

// go: internal/handlers/media/codex_image_test.go::TestHandleImages_Codex_NativeEditMultipleImages
#[tokio::test]
async fn codex_native_image_edit_uses_images_array_before_single_image() {
    let (_dir, state) = state();
    let (base, capture) = mock_native_edit(r#"{"created":123,"data":[{"b64_json":"ZWRpdGVk"}]}"#).await;
    seed_connection(&state, "codex-native-multi-c14", "codex", "apikey", 1, json!({"apiKey":"token","baseUrl":base}));
    let (status, _, _) = post_request(
        router(),
        &state,
        "/images/edits",
        "application/json",
        br#"{"model":"codex/gpt-image-2.5","prompt":"combine","image":"data:image/png;base64,cmVm","images":["Zm9v"]}"#.to_vec(),
        &[],
    ).await;
    assert_eq!(status, StatusCode::OK);
    let calls = capture.0.lock().unwrap();
    assert_eq!(calls[0].1["images"].as_array().unwrap().len(), 2);
    assert_eq!(calls[0].1["images"][0]["image_url"], "data:image/png;base64,Zm9v");
    assert_eq!(calls[0].1["images"][1]["image_url"], "data:image/png;base64,cmVm");
}

// go: internal/handlers/media/codex_image_test.go::TestHandleImages_Codex_ReferenceImageOutsideNativeScopeStaysOnResponses
#[tokio::test]
async fn codex_reference_edits_outside_native_scope_stay_on_responses() {
    for (name, control) in [
        ("n greater than one", json!({"n":2})),
        ("fixed size", json!({"size":"1024x1024"})),
        ("webp output", json!({"output_format":"webp"})),
        ("jpeg output", json!({"output_format":"jpeg"})),
        ("output compression", json!({"output_compression":80})),
        ("transparent background", json!({"background":"transparent"})),
        ("xhigh quality", json!({"quality":"xhigh"})),
    ] {
        let (_dir, state) = state();
        let stream = image_stream("aXNSZWN0", r#"{"input_tokens":8,"output_tokens":2}"#);
        let (base, capture) = mock_upstream(vec![(StatusCode::OK, stream.as_str())]).await;
        seed_connection(&state, "conn-codex-img", "codex", "apikey", 1, json!({"apiKey":"sk-codex-TEST","baseUrl":base}));
        let mut request = json!({"model":"codex/gpt-image-2.5","prompt":"edit","image":"data:image/png;base64,cmVm"});
        for (key, value) in control.as_object().unwrap() {
            request[key] = value.clone();
        }
        let (status, _, served) = send_body(&state, "/images/generations", request).await;
        assert_eq!(status, StatusCode::OK, "{name}: {served}");
        let calls = capture.0.lock().unwrap();
        assert!(calls[0].0.get("tools").is_some(), "{name}: a Responses request carries the image_generation tool");
        assert!(
            calls[0].0["input"][0]["content"]
                .as_array()
                .unwrap()
                .iter()
                .any(|part| part["type"] == "input_image"),
            "{name}: the reference image must reach the Responses input"
        );
    }
}

// go: internal/handlers/media/codex_image_test.go::TestHandleImages_Codex_NoImageIsAnErrorAndRecordsNothing
#[tokio::test]
async fn codex_image_route_errors_when_upstream_returns_no_image() {
    let (_dir, state) = state();
    let stream = "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":9,\"output_tokens\":1}}}\n\n";
    let (base, capture) = mock_upstream(vec![(StatusCode::OK, stream)]).await;
    seed_connection(
        &state,
        "conn-codex-img",
        "codex",
        "apikey",
        1,
        json!({"apiKey":"sk-codex-TEST","baseUrl":base}),
    );
    let (status, served) = send_image(&state, "codex/gpt-5.6-sol-image", &[]).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{served}");
    assert!(
        usage_row(&state, "gpt-5.6-sol").is_none(),
        "no usage row may be written when no image came back"
    );
    assert_eq!(capture.0.lock().unwrap()[0].1, "Bearer sk-codex-TEST");
}

// go: internal/handlers/media/codex_image_test.go::TestHandleImages_Codex_Gpt6SolFallback
#[tokio::test]
async fn codex_image_route_gpt6_sol_fallback() {
    let valid = image_stream("ZmFsbGJhY2tfaW1hZ2U=", r#"{"input_tokens":100,"output_tokens":50,"total_tokens":150}"#);
    let unsupported = r#"{"error":{"message":"The 'gpt-6-sol' model is not supported when using Codex with a ChatGPT account."}}"#;
    struct Case<'a> {
        name: &'static str,
        model: &'static str,
        first: (StatusCode, &'a str),
        second: Option<(StatusCode, &'a str)>,
        status: StatusCode,
        models: &'static [&'static str],
        image: bool,
    }
    let cases = [
        Case {
            name: "gpt-6-sol unsupported 400 retries with gpt-5.6-terra and succeeds",
            model: "codex/gpt-image-2.5",
            first: (StatusCode::BAD_REQUEST, unsupported),
            second: Some((StatusCode::OK, valid.as_str())),
            status: StatusCode::OK,
            models: &["gpt-6-sol", "gpt-5.6-terra"],
            image: true,
        },
        Case {
            name: "explicit gpt-6-sol-image unsupported 400 retries with gpt-5.6-terra and succeeds",
            model: "codex/gpt-6-sol-image",
            first: (
                StatusCode::BAD_REQUEST,
                "The 'gpt-6-sol' model is not supported when using Codex with a ChatGPT account.",
            ),
            second: Some((StatusCode::OK, valid.as_str())),
            status: StatusCode::OK,
            models: &["gpt-6-sol", "gpt-5.6-terra"],
            image: true,
        },
        Case {
            name: "other 400 error does not trigger fallback",
            model: "codex/gpt-image-2.5",
            first: (StatusCode::BAD_REQUEST, r#"{"error":{"message":"Invalid parameter: size must be square"}}"#),
            second: None,
            status: StatusCode::BAD_GATEWAY,
            models: &["gpt-6-sol"],
            image: false,
        },
        Case {
            name: "400 tools error does not trigger fallback",
            model: "codex/gpt-image-2.5",
            first: (
                StatusCode::BAD_REQUEST,
                r#"{"error":{"message":"Tool choice 'image_generation' must be specified with 'tools' parameter"}}"#,
            ),
            second: None,
            status: StatusCode::BAD_GATEWAY,
            models: &["gpt-6-sol"],
            image: false,
        },
        Case {
            name: "500 error does not trigger fallback",
            model: "codex/gpt-image-2.5",
            first: (
                StatusCode::INTERNAL_SERVER_ERROR,
                r#"{"error":{"message":"The 'gpt-6-sol' model is not supported"}}"#,
            ),
            second: None,
            status: StatusCode::BAD_GATEWAY,
            models: &["gpt-6-sol"],
            image: false,
        },
        Case {
            name: "gpt-6-sol unsupported 400 retries with gpt-5.6-terra but second attempt also fails",
            model: "codex/gpt-image-2.5",
            first: (StatusCode::BAD_REQUEST, unsupported),
            second: Some((
                StatusCode::BAD_REQUEST,
                r#"{"error":{"message":"The 'gpt-5.6-terra' model is not supported"}}"#,
            )),
            status: StatusCode::BAD_GATEWAY,
            models: &["gpt-6-sol", "gpt-5.6-terra"],
            image: false,
        },
    ];
    for (index, case) in cases.into_iter().enumerate() {
        let (_dir, state) = state();
        let mut script = vec![case.first];
        script.extend(case.second);
        let (base, capture) = mock_upstream(script).await;
        seed_connection(
            &state,
            &format!("conn-fallback-{index}"),
            "codex",
            "apikey",
            1,
            json!({"apiKey":"sk-codex-TEST","baseUrl":base}),
        );
        let (status, _, served) = send_body(
            &state,
            "/images/generations",
            json!({"model":case.model,"prompt":"a sunset over mountains"}),
        )
        .await;
        assert_eq!(status, case.status, "{}: {served}", case.name);
        let calls = capture.0.lock().unwrap();
        let models: Vec<&str> = calls.iter().filter_map(|call| call.0["model"].as_str()).collect();
        assert_eq!(models, case.models, "{}", case.name);
        if case.image {
            assert_eq!(served["data"][0]["b64_json"], "ZmFsbGJhY2tfaW1hZ2U=", "{}", case.name);
        }
        // The gpt-image tool id still rides the tool definition on the fallback call.
        if case.model == "codex/gpt-image-2.5" {
            assert_eq!(calls[0].0["tools"][0]["model"], "gpt-image-2.5", "{}", case.name);
        }
    }
}

#[tokio::test]
async fn codex_image_route_skips_free_without_lock_and_sends_unknown_plan() {
    let (_dir, state) = state();
    let (base, capture) = mock_upstream(vec![]).await;
    seed_connection(
        &state,
        "image-free",
        "codex",
        "apikey",
        1,
        json!({"apiKey":plan_token("free"),"baseUrl":base}),
    );
    seed_connection(
        &state,
        "image-unknown",
        "codex",
        "apikey",
        2,
        json!({"apiKey":"unknown-plan","baseUrl":base}),
    );
    let (status, _) = send_image(&state, "codex/gpt-5.6-sol-image", &[]).await;
    assert_eq!(status, StatusCode::OK);
    let calls = capture.0.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].1, "Bearer unknown-plan");
    assert!(
        !state
            .repo
            .is_connection_model_locked("image-free", "gpt-5.6-sol")
            .unwrap()
    );
}

#[tokio::test]
async fn codex_image_route_reports_no_entitled_account_when_all_free() {
    let (_dir, state) = state();
    let (base, _) = mock_upstream(vec![]).await;
    seed_connection(
        &state,
        "image-free-only",
        "codex",
        "apikey",
        1,
        json!({"apiKey":plan_token("free"),"baseUrl":base}),
    );
    let (status, body) = send_image(&state, "codex/gpt-5.6-sol-image", &[]).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(
        body["error"]["message"],
        "no ChatGPT account entitled to image generation (paid ChatGPT plan required)"
    );
}

#[tokio::test]
async fn codex_image_route_honors_pinned_free_account() {
    let (_dir, state) = state();
    let (base, capture) = mock_upstream(vec![]).await;
    seed_connection(
        &state,
        "image-pinned-free",
        "codex",
        "apikey",
        1,
        json!({"apiKey":plan_token("free"),"baseUrl":base}),
    );
    let (status, body) = send_image(
        &state,
        "codex/gpt-5.6-sol-image",
        &[("x-connection-id", "image-pinned-free")],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        capture.0.lock().unwrap()[0].1,
        format!("Bearer {}", plan_token("free"))
    );
}

#[tokio::test]
async fn codex_image_route_uses_connection_proxy() {
    let (_dir, state) = state();
    let hits = Arc::new(AtomicUsize::new(0));
    let proxy_hits = hits.clone();
    let proxy = Router::new().fallback(move || {
        let hits = proxy_hits.clone();
        async move {
            hits.fetch_add(1, Ordering::SeqCst);
            (
                StatusCode::OK,
                r#"event: response.output_item.done
data: {"item":{"type":"image_generation_call","result":"aW1hZ2U="}}

"#,
            )
        }
    });
    let proxy_address = serve(proxy).await;
    seed_connection(
        &state,
        "image-proxy",
        "codex",
        "apikey",
        1,
        json!({"apiKey":"token","baseUrl":"http://upstream.invalid/backend-api/codex/responses","providerSpecificData":{"connectionProxyEnabled":true,"connectionProxyUrl":format!("http://{proxy_address}")}}),
    );
    let (status, _) = send_image(&state, "codex/gpt-5.6-sol-image", &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn codex_image_route_refreshes_expired_oauth_token() {
    let (_dir, mut state) = state();
    let (base, capture) = mock_upstream(vec![]).await;
    let refresher = Arc::new(ImageRefresher::default());
    state.token_refresher = refresher.clone();
    state.chat = state.chat.clone().with_token_refresher(refresher.clone());
    seed_connection(
        &state,
        "image-refresh",
        "codex",
        "oauth",
        1,
        json!({"apiKey":"old","accessToken":"old","refreshToken":"refresh","expiresAt":"2000-01-01T00:00:00Z","baseUrl":base}),
    );
    let (status, _) = send_image(&state, "codex/gpt-5.6-sol-image", &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(refresher.0.load(Ordering::SeqCst), 1);
    assert_eq!(capture.0.lock().unwrap()[0].1, "Bearer fresh-token");
}

#[tokio::test]
async fn codex_image_route_rotates_after_upstream_failure() {
    let (_dir, state) = state();
    let (failed_base, failed) =
        mock_upstream(vec![(StatusCode::TOO_MANY_REQUESTS, "rate limit")]).await;
    let (good_base, good) = mock_upstream(vec![]).await;
    seed_connection(
        &state,
        "image-rate-limited",
        "codex",
        "apikey",
        1,
        json!({"apiKey":"one","baseUrl":failed_base}),
    );
    seed_connection(
        &state,
        "image-next",
        "codex",
        "apikey",
        2,
        json!({"apiKey":"two","baseUrl":good_base}),
    );
    let (status, _) = send_image(&state, "codex/gpt-5.6-sol-image", &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        state
            .repo
            .is_connection_model_locked("image-rate-limited", "gpt-5.6-sol")
            .unwrap()
    );
    let until = crate::media::test_support::connection_data(&state, "image-rate-limited")["modelLock_gpt-5.6-sol"]
        .as_str()
        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
        .expect("classified model lock timestamp");
    let seconds_left = (until.timestamp() - chrono::Utc::now().timestamp()).abs();
    // Go: `LockConnectionModel(max(ClassifyError(...).CooldownMs/1000, 1), NewBackoffLevel)`.
    let expected = (busbar_providers::errors::classify_error(429, "rate limit", 0, Some(b"rate limit"))
        .cooldown_ms
        / 1000)
        .max(1) as i64;
    assert!(
        (expected - 1..=expected + 1).contains(&seconds_left),
        "expected classified cooldown of {expected}s, got {seconds_left}s"
    );
    assert_eq!(failed.0.lock().unwrap()[0].1, "Bearer one");
    assert_eq!(good.0.lock().unwrap()[0].1, "Bearer two");
}

#[tokio::test]
async fn codex_image_probe_does_not_write_failure_lock() {
    let (_dir, state) = state();
    let (base, capture) = mock_upstream(vec![(StatusCode::TOO_MANY_REQUESTS, "rate limit")]).await;
    seed_connection(
        &state,
        "image-probe",
        "codex",
        "apikey",
        1,
        json!({"apiKey":"token","baseUrl":base}),
    );
    let request = axum::http::Request::builder()
        .method("POST")
        .uri("/images/generations")
        .header("content-type", "application/json")
        .header("x-connection-id", "image-probe")
        .body(axum::body::Body::from(
            json!({"model":"codex/gpt-5.6-sol-image","prompt":"draw"}).to_string(),
        ))
        .unwrap();
    let app = router().with_state(state.clone());
    let response = crate::media::PROBE
        .scope(true, tower::ServiceExt::oneshot(app, request))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(capture.0.lock().unwrap()[0].1, "Bearer token");
    assert!(
        !state
            .repo
            .is_connection_model_locked("image-probe", "gpt-5.6-sol")
            .unwrap()
    );
}

#[tokio::test]
async fn codex_image_route_uses_access_token_when_api_key_is_empty() {
    let (_dir, state) = state();
    let (base, capture) = mock_upstream(vec![]).await;
    seed_connection(
        &state,
        "image-access-token",
        "codex",
        "apikey",
        1,
        json!({"apiKey":"","accessToken":"access-token","baseUrl":base}),
    );
    let (status, _) = send_image(&state, "codex/gpt-5.6-sol-image", &[]).await;
    assert_eq!(status, StatusCode::OK);
    let calls = capture.0.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].1, "Bearer access-token");
}

/// An image without token counts is still one request in the usage history, streamed or not.
#[tokio::test]
async fn an_image_without_token_counts_is_recorded_once() {
    for (accept, model, sent) in [
        ("application/json", "gpt-5.6-sol", "codex/gpt-5.6-sol-image"),
        ("text/event-stream", "gpt-5.6-sol", "codex/gpt-5.6-sol-image"),
    ] {
        let (_dir, state) = state();
        let (base, _) = mock_upstream(vec![]).await;
        seed_connection(&state, "conn-codex-img", "codex", "apikey", 1, json!({"apiKey":"sk-codex-TEST","baseUrl":base}));
        let (status, _, body) = post_request(
            router().route_layer(axum::middleware::from_fn_with_state(state.clone(), crate::media::meter::meter)),
            &state,
            "/images/generations",
            "application/json",
            json!({"model":sent,"prompt":"a red fox","stream":accept == "text/event-stream"}).to_string().into_bytes(),
            &[("accept", accept)],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        assert!(state.chat.usage_writer.flush(std::time::Duration::from_secs(5)));
        let rows = state.repo.get_recent_usage_history(50).unwrap();
        assert_eq!(rows.iter().map(|row| row.model.as_str()).collect::<Vec<_>>(), [model], "{accept}");
        assert_eq!((rows[0].prompt_tokens, rows[0].completion_tokens), (0, 0));
    }
}
