//! Go `nvidia_embeddings_test.go`, `ollama_local_embeddings_test.go`, `rerank_test.go`.

use axum::http::StatusCode;
use serde_json::{Value, json};

use super::{
    rotation::{body_text, count, post_media, scripted, seed_pair},
    support::{capture, last_cap},
};
use crate::media::{
    embeddings::{
        forward_nvidia_input_type, forward_ollama_dimensions, ollama_embedding_url, rerank_url,
    },
    guard::test_override,
    test_support::{seed_connection, serve, state},
};

const NV_EMBED_OK: &str = r#"{"object":"list","data":[{"object":"embedding","index":0,"embedding":[0.1]}],"model":"m","usage":{"prompt_tokens":1,"total_tokens":1}}"#;

// go: internal/handlers/media/nvidia_embeddings_test.go::TestHandleEmbeddings_NvidiaInputType
#[tokio::test]
async fn handle_embeddings_nvidia_input_type() {
    let cases: [(&str, &str, &str, Option<&str>); 7] = [
        (
            "query preserved",
            "nvidia/nemotron-3.5-embed-8b",
            r#"{"model":"MODEL","input":"hello","input_type":"query"}"#,
            Some("query"),
        ),
        (
            "passage preserved",
            "nvidia/nemotron-3.5-embed-8b",
            r#"{"model":"MODEL","input":"hello","input_type":"passage"}"#,
            Some("passage"),
        ),
        (
            "missing defaults to query",
            "nvidia/nemotron-3.5-embed-8b",
            r#"{"model":"MODEL","input":"hello"}"#,
            Some("query"),
        ),
        (
            "empty defaults to query",
            "nvidia/nemotron-3.5-embed-8b",
            r#"{"model":"MODEL","input":"hello","input_type":""}"#,
            Some("query"),
        ),
        (
            "invalid defaults to query",
            "nvidia/nemotron-3.5-embed-8b",
            r#"{"model":"MODEL","input":"hello","input_type":"bogus"}"#,
            Some("query"),
        ),
        (
            "symmetric nvclip no input_type",
            "nvidia/nvclip",
            r#"{"model":"MODEL","input":"hello"}"#,
            None,
        ),
        (
            "non-embedding parakeet no input_type",
            "nvidia/parakeet-ctc-1.1b-asr",
            r#"{"model":"MODEL","input":"hello"}"#,
            None,
        ),
    ];
    for (name, model, body, want) in cases {
        let (router, caps) = capture(200, "application/json", NV_EMBED_OK);
        let address = serve(router).await;
        let (_dir, state) = state();
        seed_connection(
            &state,
            "conn-nv-emb",
            "nvidia",
            "apikey",
            1,
            json!({"apiKey": "nv-test-key", "baseUrl": format!("http://{address}")}),
        );
        let body = body.replacen("MODEL", model, 1);
        let (status, _, response) = post_media(
            &state,
            crate::media::engine_routes(),
            "/embeddings",
            &body,
            &[],
            false,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{name}: {}", body_text(&response));
        let captured = last_cap(&caps).json();
        assert_eq!(
            captured.get("input_type").and_then(Value::as_str),
            want,
            "{name}: body={captured}"
        );
    }
}

// go: internal/handlers/media/nvidia_embeddings_test.go::TestForwardNvidiaEmbeddingInputType_Unit
#[test]
fn forward_nvidia_embedding_input_type_unit() {
    for (name, input, want) in [
        ("query", r#"{"input":"x","input_type":"query"}"#, "query"),
        (
            "passage",
            r#"{"input":"x","input_type":"passage"}"#,
            "passage",
        ),
        ("missing", r#"{"input":"x"}"#, "query"),
        ("empty", r#"{"input":"x","input_type":""}"#, "query"),
        ("invalid", r#"{"input":"x","input_type":"bogus"}"#, "query"),
    ] {
        let out = forward_nvidia_input_type(input.as_bytes());
        let value: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(
            value["input_type"].as_str().unwrap_or_default(),
            want,
            "{name}"
        );
    }
}

fn seed_ollama_embedding(state: &crate::ApiState, data: Value) {
    seed_connection(
        state,
        "conn-ollama-local-embed",
        "ollama-local",
        "none",
        1,
        data,
    );
}

// go: internal/handlers/media/ollama_local_embeddings_test.go::TestHandleEmbeddings_OllamaLocal
#[tokio::test]
async fn handle_embeddings_ollama_local() {
    // custom base URL lands on /v1/embeddings
    {
        let (router, caps) = capture(
            200,
            "application/json",
            r#"{"object":"list","data":[{"embedding":[0.1,0.2]}]}"#,
        );
        let address = serve(router).await;
        let (_dir, state) = state();
        seed_ollama_embedding(
            &state,
            json!({"apiKey": "none", "baseUrl": format!("http://{address}")}),
        );
        let body = r#"{"model":"ollama-local/nomic-embed-text","input":"hello","dimensions":512}"#;
        let (status, _, response) = post_media(
            &state,
            crate::media::engine_routes(),
            "/embeddings",
            body,
            &[],
            false,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{}", body_text(&response));
        let cap = last_cap(&caps);
        assert_eq!(cap.path, "/v1/embeddings");
        let sent = cap.json();
        assert_eq!(sent["model"], "nomic-embed-text");
        assert_eq!(sent["dimensions"].as_f64(), Some(512.0));
    }

    // keyless connection answers without Authorization
    {
        let (router, caps) = capture(
            200,
            "application/json",
            r#"{"object":"list","data":[{"embedding":[0.1]}]}"#,
        );
        let address = serve(router).await;
        let (_dir, state) = state();
        seed_ollama_embedding(&state, json!({"baseUrl": format!("http://{address}")}));
        let body = r#"{"model":"ollama-local/bge-m3","input":"hello"}"#;
        let (status, _, response) = post_media(
            &state,
            crate::media::engine_routes(),
            "/embeddings",
            body,
            &[],
            false,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{}", body_text(&response));
        assert!(
            !last_cap(&caps).headers.contains_key("authorization"),
            "no Authorization may reach the keyless local lane"
        );
    }

    // registry default host: loopback must stay reachable under ALLOW_PRIVATE_NETWORKING=false.
    if let Ok(listener) = tokio::net::TcpListener::bind("127.0.0.1:11434").await {
        let (router, caps) = capture(
            200,
            "application/json",
            r#"{"object":"list","data":[{"embedding":[0.1]}]}"#,
        );
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let (_dir, state) = state();
        seed_ollama_embedding(&state, json!({"apiKey": "none"}));
        let _restore = test_override::force(false);
        let body = r#"{"model":"ollama-local/qwen3-embedding","input":"hello"}"#;
        let (status, _, response) = post_media(
            &state,
            crate::media::engine_routes(),
            "/embeddings",
            body,
            &[],
            false,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{}", body_text(&response));
        let cap = last_cap(&caps);
        assert_eq!(cap.path, "/v1/embeddings");
        assert_eq!(cap.json()["model"], "qwen3-embedding");
    }
}

// go: internal/handlers/media/ollama_local_embeddings_test.go::TestBuildOllamaEmbeddingsURL
#[test]
fn build_ollama_embeddings_url() {
    for (name, base, want) in [
        (
            "registry default chat lane",
            "http://localhost:11434/v1/chat/completions",
            "http://localhost:11434/v1/embeddings",
        ),
        (
            "bare host",
            "http://192.168.1.100:11434",
            "http://192.168.1.100:11434/v1/embeddings",
        ),
        (
            "trailing slashes",
            "http://192.168.1.100:11434///",
            "http://192.168.1.100:11434/v1/embeddings",
        ),
        (
            "host with version prefix",
            "http://192.168.1.100:11434/v1",
            "http://192.168.1.100:11434/v1/embeddings",
        ),
        (
            "host already on the embeddings lane",
            "http://192.168.1.100:11434/v1/embeddings",
            "http://192.168.1.100:11434/v1/embeddings",
        ),
        (
            "embeddings lane with trailing slash",
            "http://192.168.1.100:11434/v1/embeddings/",
            "http://192.168.1.100:11434/v1/embeddings",
        ),
        (
            "reverse-proxied daemon behind a path",
            "http://example.com/api/v1/chat/completions",
            "http://example.com/api/v1/embeddings",
        ),
    ] {
        assert_eq!(ollama_embedding_url(base), want, "{name}");
    }
}

// go: internal/handlers/media/ollama_local_embeddings_test.go::TestForwardOllamaEmbeddingDimensions
#[test]
fn forward_ollama_embedding_dimensions() {
    for (name, body, want) in [
        (
            "positive forwarded",
            r#"{"model":"m","input":"x","dimensions":768}"#,
            r#"{"model":"m","input":"x","dimensions":768}"#,
        ),
        (
            "absent untouched",
            r#"{"model":"m","input":"x"}"#,
            r#"{"model":"m","input":"x"}"#,
        ),
        (
            "zero dropped",
            r#"{"model":"m","dimensions":0}"#,
            r#"{"model":"m"}"#,
        ),
        (
            "negative dropped",
            r#"{"model":"m","dimensions":-5}"#,
            r#"{"model":"m"}"#,
        ),
        (
            "non-numeric dropped",
            r#"{"model":"m","dimensions":"wide"}"#,
            r#"{"model":"m"}"#,
        ),
    ] {
        let got: Value =
            serde_json::from_slice(&forward_ollama_dimensions(body.as_bytes())).unwrap();
        let want: Value = serde_json::from_str(want).unwrap();
        assert_eq!(got, want, "{name}");
    }
}

// go: internal/handlers/media/ollama_local_embeddings_test.go::TestOllamaLocalEmbeddingCatalogWiring
#[test]
fn ollama_local_embedding_catalog_wiring() {
    let meta = busbar_providers::registry::get_metadata("ollama-local").expect("ollama-local metadata");
    assert!(
        meta.service_kinds.contains(&busbar_providers::registry::ServiceKind::Embedding),
        "ServiceKinds = {:?}",
        meta.service_kinds
    );
    let models = busbar_providers::models::provider_models_for("ollama-local").expect("models");
    let embedding = models
        .iter()
        .filter(|id| {
            busbar_providers::models::provider_model_kind("ollama-local", id) == Some("embedding")
        })
        .count();
    assert!(
        embedding >= 90,
        "embedding-classified models = {embedding}, want the 97-tag upstream catalog"
    );
    assert_eq!(
        busbar_providers::models::provider_model_kind("ollama-local", "nomic-embed-text"),
        Some("embedding")
    );
    assert_eq!(
        busbar_providers::models::provider_model_kind("ollama-local", "phonon"),
        Some("tts")
    );
}

// go: internal/handlers/media/rerank_test.go::TestHandleRerank_Success
#[tokio::test]
async fn handle_rerank_success() {
    let (router, caps) = capture(
        200,
        "application/json",
        r#"{"object":"list","data":[{"index":0,"relevance_score":0.98}]}"#,
    );
    let address = serve(router).await;
    let (_dir, state) = state();
    seed_connection(
        &state,
        "conn-1",
        "cohere",
        "apikey",
        1,
        json!({"apiKey": "sk-test", "baseUrl": format!("http://{address}")}),
    );
    let body = r#"{"model":"cohere/rerank-v3","query":"what is a gateway","documents":["a","b"]}"#;
    let (status, _, response) = post_media(
        &state,
        crate::media::engine_routes(),
        "/rerank",
        body,
        &[],
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", body_text(&response));
    let cap = last_cap(&caps);
    assert_eq!(cap.path, "/v1/rerank");
    assert_eq!(cap.header("authorization"), "Bearer sk-test");
    assert_eq!(cap.header("content-type"), "application/json");
    let sent = cap.json();
    assert_eq!(sent["model"], "rerank-v3");
    assert!(
        sent.get("query").is_some(),
        "the query field must survive the forward"
    );
    let reply: Value = serde_json::from_slice(&response).unwrap();
    assert_eq!(reply["data"].as_array().map(Vec::len), Some(1));
}

// go: internal/handlers/media/rerank_test.go::TestHandleRerank_MissingModel
#[tokio::test]
async fn handle_rerank_missing_model() {
    let (_dir, state) = state();
    let (status, ..) = post_media(
        &state,
        crate::media::engine_routes(),
        "/rerank",
        "{}",
        &[],
        false,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

// go: internal/handlers/media/rerank_test.go::TestHandleRerank_InvalidJSON
#[tokio::test]
async fn handle_rerank_invalid_json() {
    let (_dir, state) = state();
    let (status, ..) = post_media(
        &state,
        crate::media::engine_routes(),
        "/rerank",
        "not json",
        &[],
        false,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

// go: internal/handlers/media/rerank_test.go::TestHandleRerank_NoConnection
#[tokio::test]
async fn handle_rerank_no_connection() {
    let (_dir, state) = state();
    let (status, ..) = post_media(
        &state,
        crate::media::engine_routes(),
        "/rerank",
        r#"{"model":"nope/rerank-v3"}"#,
        &[],
        false,
    )
    .await;
    assert!(
        status == StatusCode::BAD_REQUEST || status == StatusCode::NOT_FOUND,
        "{status}"
    );
}

// go: internal/handlers/media/rerank_test.go::TestBuildRerankURL
#[test]
fn build_rerank_url() {
    for (name, input, want) in [
        (
            "bare host",
            "https://api.cohere.com",
            "https://api.cohere.com/rerank",
        ),
        (
            "host with trailing slash",
            "https://api.cohere.com/",
            "https://api.cohere.com/rerank",
        ),
        (
            "chat lane is rewritten",
            "https://api.example.com/v1/chat/completions",
            "https://api.example.com/v1/rerank",
        ),
        (
            "embeddings lane is rewritten",
            "https://api.example.com/v1/embeddings",
            "https://api.example.com/v1/rerank",
        ),
        (
            "v1 base gains the lane",
            "https://api.example.com/v1",
            "https://api.example.com/v1/rerank",
        ),
    ] {
        assert_eq!(rerank_url(input), want, "{name}");
    }
}

const RR_OK: &str = r#"{"object":"list","data":[{"index":0,"relevance_score":0.99}]}"#;
const RR_BODY: &str = r#"{"model":"cohere/rerank-v3","query":"q","documents":["a"]}"#;

// go: internal/handlers/media/webfetch_ssrf_test.go::TestHandleWebFetch_RejectsNonHTTPSchemes
#[tokio::test]
async fn web_fetch_rejects_non_http_schemes() {
    use crate::media::test_support::{post as post_to, state};

    let (_dir, state) = state();
    for target in ["file:///etc/passwd", "gopher://127.0.0.1/", "ftp://example.com/"] {
        let (status, _, body) = post_to(
            crate::media::engine_routes(),
            &state,
            "/v1/web/fetch",
            "application/json",
            json!({"model":"jina-reader","url":target}).to_string().into_bytes(),
            &[],
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{target}: {}", body_text(&body));
    }
}

// go: internal/handlers/media/webfetch_ssrf_test.go::TestHandleWebFetch_RejectsMissingURL
#[tokio::test]
async fn web_fetch_requires_url() {
    use crate::media::test_support::{post as post_to, state};

    let (_dir, state) = state();
    let (status, ..) = post_to(
        crate::media::engine_routes(),
        &state,
        "/v1/web/fetch",
        "application/json",
        br#"{"model":"jina-reader"}"#.to_vec(),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

// go: internal/handlers/media/webfetch_ssrf_test.go::TestHandleWebFetch_RejectsPrivateTargets
#[tokio::test]
async fn web_fetch_refuses_private_target_before_forwarding() {
    use crate::media::{guard::test_override, test_support::{post as post_to, state}};

    let _closed = test_override::force(false);
    let (_dir, state) = state();
    let (status, _, body) = post_to(
        crate::media::engine_routes(),
        &state,
        "/v1/web/fetch",
        "application/json",
        br#"{"model":"jina-reader","url":"http://127.0.0.1:9/private"}"#.to_vec(),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{}", body_text(&body));
    assert!(body_text(&body).contains("SSRF protection"), "{}", body_text(&body));
}


// go: internal/handlers/media/media_forward_client_credentials_test.go::TestMediaForwardDropsClientCredentials
#[tokio::test]
async fn media_forward_drops_client_credentials() {
    use crate::media::test_support::{seed_connection, serve, state, call};
    use axum::{Router, http::Request, body::Body};
    use axum::routing::any;
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    for (provider, uri, model, credential_header, expected_credential) in [
        ("openai", "/images/generations", "openai/dall-e-3", "xi-api-key", "sk-provider"),
    ] {
        let seen = Arc::new(Mutex::new(None));
        let capture = seen.clone();
        let upstream = Router::new().fallback(any(move |request: Request<Body>| {
            let capture = capture.clone();
            async move {
                let header = |name: &str| request.headers().get(name).and_then(|value| value.to_str().ok()).unwrap_or_default().to_owned();
                *capture.lock().unwrap() = Some((header("authorization"), header("cookie"), header("xi-api-key")));
                ([ ("content-type", "application/json") ], r#"{"created":1}"#)
            }
        }));
        let address = serve(upstream).await;
        let (_dir, state) = state();
        // Go swaps the registry entry for one that authenticates on raw `xi-api-key` and serves images at the upstream.
        let _registry = busbar_providers::registry::override_for_thread(provider, busbar_providers::registry::Endpoints {
            image_url: Some(format!("http://{address}")),
            auth: Some(("xi-api-key", busbar_providers::registry::AuthScheme::Raw)),
            ..busbar_providers::registry::Endpoints::none()
        });
        seed_connection(&state, "conn-forward", provider, "apikey", 1, json!({"apiKey":"sk-provider","baseUrl":format!("http://{address}")}));
        let request = Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/json")
            .header("authorization", "Bearer gateway-key")
            .header("cookie", "session=gateway-session")
            .body(Body::from(json!({"model":model,"prompt":"a cat"}).to_string()))
            .unwrap();
        let (status, _, body) = call(crate::media::images::routes(), &state, request).await;
        assert_eq!(status, StatusCode::OK, "{provider}: {}", body_text(&body));
        let (authorization, cookie, xi_api_key) = seen.lock().unwrap().clone().expect("upstream was called");
        assert_ne!(authorization, "Bearer gateway-key", "{provider}: gateway Authorization reached upstream");
        assert_eq!(cookie, "", "{provider}: client Cookie reached upstream");
        let credential = if credential_header == "xi-api-key" { xi_api_key } else { authorization.clone() };
        assert_eq!(credential, expected_credential, "{provider}: provider credential");
        if credential_header == "xi-api-key" {
            assert_eq!(authorization, "", "{provider}: gateway Authorization reached upstream");
        }
    }
}
// go: internal/handlers/media/webfetch_ssrf_test.go::TestTargetPrivate_RespectsAllowPrivateNetworking
#[tokio::test]
async fn target_private_respects_global_private_networking_switch() {
    use crate::media::{guard::test_override, test_support::{post as post_to, state}};

    let (_dir, state) = state();
    for (allowed, target) in [
        (false, "http://127.0.0.1:9/private"),
        (false, "http://localhost:9/private"),
        (true, "http://127.0.0.1:9/private"),
        (true, "http://localhost:9/private"),
    ] {
        let _override = test_override::force(allowed);
        let (status, _, body) = post_to(
            crate::media::engine_routes(),
            &state,
            "/v1/web/fetch",
            "application/json",
            json!({"model":"jina-reader","url":target}).to_string().into_bytes(),
            &[],
        )
        .await;
        assert_eq!(status == StatusCode::FORBIDDEN, !allowed, "{target}: {}", body_text(&body));
    }
}

// go: internal/handlers/media/media_systemone_unwrap_test.go::TestHandleSystemone_CloudflareUnwrap
#[tokio::test]
async fn systemone_unwraps_cloudflare_result() {
    use crate::media::test_support::{call as drive, seed_connection, serve, state};
    use axum::Router;
    use axum::routing::any;

    let wrapped = r#"{"result":{"model":"clef-flash","answers":{"is_urgent":{"type":"noul","noul":0.9}}},"success":true,"errors":[],"messages":[]}"#;
    let upstream = Router::new().fallback(any(move || async move {
        ([ ("content-type", "application/json") ], wrapped)
    }));
    let address = serve(upstream).await;
    let (_dir, state) = state();
    seed_connection(&state, "conn-systemone-unwrapped", "opencode", "none", 1, json!({"baseUrl": format!("http://{address}")}));
    let request = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/systemone")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(r#"{"model":"opencode/jev-1.13-free","state":"s","questions":{}}"#))
        .unwrap();
    let (status, _, body) = drive(crate::media::engine_routes(), &state, request).await;
    assert_eq!(status, StatusCode::OK, "{}", body_text(&body));
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert!(body.get("result").is_none());
    assert_eq!(body["model"], "clef-flash");
    assert!(body["answers"]["is_urgent"].is_object());
}

// go: internal/handlers/media/media_systemone_unwrap_test.go::TestHandleSystemone_NormalPassthrough
#[tokio::test]
async fn systemone_keeps_normal_response_passthrough() {
    use crate::media::test_support::{call as drive, seed_connection, serve, state};
    use axum::Router;
    use axum::routing::any;

    let normal = r#"{"model":"jev-1.13","answers":{"is_urgent":{"type":"noul","noul":0.5}}}"#;
    let upstream = Router::new().fallback(any(move || async move {
        ([ ("content-type", "application/json") ], normal)
    }));
    let address = serve(upstream).await;
    let (_dir, state) = state();
    seed_connection(&state, "conn-systemone-normal", "opencode", "none", 1, json!({"baseUrl": format!("http://{address}")}));
    let request = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/systemone")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(r#"{"model":"opencode/jev-1.13-free","state":"s","questions":{}}"#))
        .unwrap();
    let (status, _, body) = drive(crate::media::engine_routes(), &state, request).await;
    assert_eq!(status, StatusCode::OK, "{}", body_text(&body));
    assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), serde_json::from_str::<Value>(normal).unwrap());
}

async fn xquik_search_case(body: &str, upstream_body: &'static str, expected_title: &str) -> (StatusCode, Value) {
    use super::support::{capture, last_cap};
    use crate::media::test_support::{post as post_to, seed_connection, serve, state};

    let (upstream, caps) = capture(200, "application/json", upstream_body);
    let address = serve(upstream).await;
    let (_dir, state) = state();
    seed_connection(
        &state,
        "conn-xquik-port",
        "xquik",
        "apikey",
        1,
        json!({"apiKey":"test-xquik-key","baseUrl":format!("http://{address}")}),
    );
    let (status, _, response) = post_to(
        crate::media::engine_routes(),
        &state,
        "/v1/search",
        "application/json",
        body.as_bytes().to_vec(),
        &[],
    )
    .await;
    if status.is_success() {
        let cap = last_cap(&caps);
        assert_eq!(cap.path, "/api/v1/x/tweets/search");
        assert_eq!(cap.header("x-api-key"), "test-xquik-key");
        assert_eq!(cap.query, "q=golang+release&limit=5&queryType=Latest");
        let response: Value = serde_json::from_slice(&response).unwrap();
        assert_eq!(response["provider"], "xquik");
        assert_eq!(response["results"][0]["title"], expected_title);
        return (status, response);
    }
    (status, serde_json::from_slice(&response).unwrap_or(Value::Null))
}

// go: internal/handlers/media/xquik_search_test.go::TestXquikSearch_Success
#[tokio::test]
async fn xquik_search_success() {
    let body = r#"{"model":"xquik","query":"golang release","max_results":5,"provider_options":{"queryType":"Latest"}}"#;
    let response = r#"{"tweets":[{"id":"1234567890","text":"Go 1.26 is released!","createdAt":"2026-08-25T12:00:00Z","author":{"username":"golang","name":"Go Programming Language"},"media":[{"mediaUrl":"https://pbs.twimg.com/media/example.jpg","type":"photo"}]}],"has_next_page":true,"next_cursor":"cursor-2"}"#;
    let (status, value) = xquik_search_case(body, response, "@golang on X").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["results"][0]["url"], "https://x.com/golang/status/1234567890");
    assert_eq!(value["results"][0]["display_url"], "x.com/golang/status/1234567890");
    assert_eq!(value["results"][0]["metadata"]["author"], "@golang");
    assert_eq!(value["results"][0]["metadata"]["image_url"], "https://pbs.twimg.com/media/example.jpg");
    assert_eq!(value["usage"]["provider_credits_used"], 1);
    assert_eq!(value["pagination"]["has_more"], true);
    assert_eq!(value["pagination"]["next_cursor"], "cursor-2");
}

// go: internal/handlers/media/xquik_search_test.go::TestXquikSearch_InvalidQueryType
#[tokio::test]
async fn xquik_search_rejects_invalid_query_type() {
    let body = r#"{"model":"xquik","query":"test","provider_options":{"queryType":"Popular"}}"#;
    let (status, value) = xquik_search_case(body, "{}", "").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(value["error"]["message"].as_str().unwrap_or_default().contains("Xquik queryType must be Latest or Top"));
}

// go: internal/handlers/media/xquik_search_test.go::TestXquikSearch_AuthorUnavailableFallback
#[tokio::test]
async fn xquik_search_uses_anonymous_author_fallback() {
    let body = r#"{"model":"xquik","query":"golang release","max_results":5,"provider_options":{"queryType":"Latest"}}"#;
    let response = r#"{"tweets":[{"id":"9876543210","text":"Anonymous post text"}],"has_next_page":false}"#;
    let (status, value) = xquik_search_case(body, response, "X post").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["results"][0]["url"], "https://x.com/i/web/status/9876543210");
}

// go: internal/handlers/media/systemone_test.go::TestHandleSystemone_MissingModel
#[tokio::test]
async fn systemone_missing_model_is_rejected() {
    use crate::media::test_support::{post as send, state};
    let (_dir, state) = state();
    for body in ["{}", r#"{"state":"x"}"#, "not-json"] {
        let (status, _, response) = send(
            crate::media::engine_routes(), &state, "/v1/systemone", "application/json", body.as_bytes().to_vec(), &[],
        ).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {}", body_text(&response));
    }
}

// go: internal/handlers/media/systemone_test.go::TestHandleSystemone_NoConnection
#[tokio::test]
async fn systemone_unknown_provider_has_no_connection() {
    use crate::media::test_support::{post as send, state};
    let (_dir, state) = state();
    let (status, _, body) = send(
        crate::media::engine_routes(), &state, "/v1/systemone", "application/json",
        br#"{"model":"nosuchprovider/jev-1.13","state":"x","questions":{}}"#.to_vec(), &[],
    ).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{}", body_text(&body));
}

// go: internal/handlers/media/rerank_test.go::TestHandleRerank_ConnectionRotation
#[tokio::test]
async fn handle_rerank_connection_rotation() {
    let route = crate::media::engine_routes;
    let json_ct = "application/json";

    // rotates_on_429_and_locks_failed_connection
    {
        let (router, hits) = scripted(
            vec![
                (
                    "sk-rr-1",
                    429,
                    json_ct,
                    br#"{"message":"rate limit exceeded"}"#.to_vec(),
                ),
                ("sk-rr-2", 200, json_ct, RR_OK.as_bytes().to_vec()),
            ],
            None,
        );
        let address = serve(router).await;
        let (_dir, state) = state();
        seed_pair(
            &state,
            "cohere",
            ["sk-rr-1", "sk-rr-2"],
            &format!("http://{address}"),
            ["conn-rr-1", "conn-rr-2"],
        );
        let (status, _, body) = post_media(&state, route(), "/rerank", RR_BODY, &[], false).await;
        assert_eq!(
            (status, body_text(&body)),
            (StatusCode::OK, RR_OK.to_owned())
        );
        assert_eq!((count(&hits, "sk-rr-1"), count(&hits, "sk-rr-2")), (1, 1));
        let (status, _, body) = post_media(&state, route(), "/rerank", RR_BODY, &[], false).await;
        assert_eq!(
            (status, body_text(&body)),
            (StatusCode::OK, RR_OK.to_owned())
        );
        assert_eq!(
            (count(&hits, "sk-rr-1"), count(&hits, "sk-rr-2")),
            (1, 2),
            "cooled conn-rr-1 must be skipped"
        );
    }

    // rotates_on_401_invalid_key
    {
        let (router, hits) = scripted(
            vec![
                (
                    "sk-rr-1",
                    401,
                    json_ct,
                    br#"{"message":"invalid token"}"#.to_vec(),
                ),
                ("sk-rr-2", 200, json_ct, RR_OK.as_bytes().to_vec()),
            ],
            None,
        );
        let address = serve(router).await;
        let (_dir, state) = state();
        seed_pair(
            &state,
            "cohere",
            ["sk-rr-1", "sk-rr-2"],
            &format!("http://{address}"),
            ["conn-rr-1", "conn-rr-2"],
        );
        let (status, _, body) = post_media(&state, route(), "/rerank", RR_BODY, &[], false).await;
        assert_eq!(
            (status, body_text(&body)),
            (StatusCode::OK, RR_OK.to_owned())
        );
        assert_eq!((count(&hits, "sk-rr-1"), count(&hits, "sk-rr-2")), (1, 1));
        let (status, ..) = post_media(&state, route(), "/rerank", RR_BODY, &[], false).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!((count(&hits, "sk-rr-1"), count(&hits, "sk-rr-2")), (1, 2));
    }

    // does_not_rotate_or_lock_on_non_retryable_400
    {
        let client_err = r#"{"message":"invalid documents"}"#;
        let (router, hits) = scripted(
            vec![
                ("sk-rr-1", 400, json_ct, client_err.as_bytes().to_vec()),
                ("sk-rr-2", 200, json_ct, RR_OK.as_bytes().to_vec()),
            ],
            None,
        );
        let address = serve(router).await;
        let (_dir, state) = state();
        seed_pair(
            &state,
            "cohere",
            ["sk-rr-1", "sk-rr-2"],
            &format!("http://{address}"),
            ["conn-rr-1", "conn-rr-2"],
        );
        let (status, _, body) = post_media(&state, route(), "/rerank", RR_BODY, &[], false).await;
        assert_eq!(
            (status, body_text(&body)),
            (StatusCode::BAD_REQUEST, client_err.to_owned())
        );
        assert_eq!((count(&hits, "sk-rr-1"), count(&hits, "sk-rr-2")), (1, 0));
        let (status, ..) = post_media(&state, route(), "/rerank", RR_BODY, &[], false).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!((count(&hits, "sk-rr-1"), count(&hits, "sk-rr-2")), (2, 0));
    }

    // respects_pinned_x_connection_id_header
    {
        let (router, hits) = scripted(
            vec![
                (
                    "sk-rr-1",
                    429,
                    json_ct,
                    br#"{"message":"rate limited"}"#.to_vec(),
                ),
                ("sk-rr-2", 200, json_ct, RR_OK.as_bytes().to_vec()),
            ],
            None,
        );
        let address = serve(router).await;
        let (_dir, state) = state();
        seed_pair(
            &state,
            "cohere",
            ["sk-rr-1", "sk-rr-2"],
            &format!("http://{address}"),
            ["conn-rr-1", "conn-rr-2"],
        );
        let (status, _, body) = post_media(
            &state,
            route(),
            "/rerank",
            RR_BODY,
            &[("x-connection-id", "conn-rr-1")],
            false,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::TOO_MANY_REQUESTS,
            "{}",
            body_text(&body)
        );
        assert_eq!((count(&hits, "sk-rr-1"), count(&hits, "sk-rr-2")), (1, 0));
    }

    // returns_last_upstream_error_when_all_connections_exhausted
    {
        let quota = r#"{"message":"quota exceeded"}"#;
        let (router, hits) = scripted(
            vec![
                ("sk-rr-1", 429, json_ct, quota.as_bytes().to_vec()),
                ("sk-rr-2", 429, json_ct, quota.as_bytes().to_vec()),
            ],
            None,
        );
        let address = serve(router).await;
        let (_dir, state) = state();
        seed_pair(
            &state,
            "cohere",
            ["sk-rr-1", "sk-rr-2"],
            &format!("http://{address}"),
            ["conn-rr-1", "conn-rr-2"],
        );
        let (status, _, body) = post_media(&state, route(), "/rerank", RR_BODY, &[], false).await;
        assert_eq!(
            (status, body_text(&body)),
            (StatusCode::TOO_MANY_REQUESTS, quota.to_owned())
        );
        assert_eq!((count(&hits, "sk-rr-1"), count(&hits, "sk-rr-2")), (1, 1));
    }

    // probe_context_rotates_without_persisting_lock
    {
        let (router, hits) = scripted(
            vec![
                (
                    "sk-rr-1",
                    429,
                    json_ct,
                    br#"{"message":"quota exceeded"}"#.to_vec(),
                ),
                ("sk-rr-2", 200, json_ct, RR_OK.as_bytes().to_vec()),
            ],
            None,
        );
        let address = serve(router).await;
        let (_dir, state) = state();
        seed_pair(
            &state,
            "cohere",
            ["sk-rr-1", "sk-rr-2"],
            &format!("http://{address}"),
            ["conn-rr-1", "conn-rr-2"],
        );
        let (status, _, body) = post_media(&state, route(), "/rerank", RR_BODY, &[], true).await;
        assert_eq!(
            (status, body_text(&body)),
            (StatusCode::OK, RR_OK.to_owned())
        );
        assert_eq!((count(&hits, "sk-rr-1"), count(&hits, "sk-rr-2")), (1, 1));
        let (status, ..) = post_media(&state, route(), "/rerank", RR_BODY, &[], false).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!((count(&hits, "sk-rr-1"), count(&hits, "sk-rr-2")), (2, 2));
    }
}
