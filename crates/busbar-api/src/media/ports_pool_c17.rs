//! Go media handler tests: combo lanes, forward URLs, cancellation, the media connection pool and
//! the per-kind model listing. Gemini-native, probe-verdict and probe-lock ports sit beside the code
//! they check (`gemini_native.rs`, `tools_model_probe.rs`, `tools_model_test.rs`, `tts_test.rs`).

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use axum::{
    Router,
    body::{Body, Bytes},
    extract::State,
    http::{Request, StatusCode},
    routing::any,
};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::test_support::{post as post_to, seed_connection, serve, state};

// go: internal/handlers/media/media_combo_lane_dispatch_test.go::TestHandleImagesComboDispatchesUcWebLane
#[tokio::test]
async fn images_combo_dispatches_the_uc_web_lane() {
    let (_dir, state) = state();
    state
        .repo
        .create_combo("uc-combo", "uc-combo", Some("image"), r#"["uc-web/not-a-model"]"#, "", "fallback")
        .unwrap();
    let (status, _, body) = post_to(
        super::images::routes(),
        &state,
        "/images/generations",
        "application/json",
        br#"{"model":"uc-combo","prompt":"a cat"}"#.to_vec(),
        &[],
    )
    .await;
    let text = String::from_utf8_lossy(&body);
    assert!(
        text.contains("Unknown UC image model"),
        "status {status}, want the uc-web lane to answer; got: {text}"
    );
}

// go: internal/handlers/media/media_combo_lane_url_test.go::TestHandleAudioSpeechComboUsesNormalizedLaneURL
#[tokio::test]
async fn audio_speech_combo_uses_the_normalized_lane_url() {
    let path = Arc::new(std::sync::Mutex::new(String::new()));
    let seen = path.clone();
    let address = serve(Router::new().fallback(move |uri: axum::http::Uri| {
        let seen = seen.clone();
        async move {
            *seen.lock().unwrap() = uri.path().to_owned();
            ([("content-type", "application/json")], r#"{"ok":true}"#)
        }
    }))
    .await;
    let (_dir, state) = state();
    // A base already ending in /v1 carries that segment: appending the gateway's /v1 route again
    // produced /v1/v1/audio/speech.
    seed_connection(
        &state,
        "conn-tts",
        "openai",
        "apikey",
        1,
        json!({"apiKey": "sk-test", "baseUrl": format!("http://{address}/v1")}),
    );
    state
        .repo
        .create_combo("tts-combo", "tts-combo", Some("audioSpeech"), r#"["openai/tts-1"]"#, "", "fallback")
        .unwrap();
    let (status, _, body) = post_to(
        super::audio::routes(),
        &state,
        "/v1/audio/speech",
        "application/json",
        br#"{"model":"tts-combo","input":"hello"}"#.to_vec(),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(*path.lock().unwrap(), "/v1/audio/speech", "combo forwarded to the wrong lane");
}

// go: internal/handlers/media/media_combo_lane_url_test.go::TestMediaForwardURLPrefersDedicatedLaneURL
#[test]
fn media_forward_url_prefers_the_dedicated_lane_url() {
    let config = busbar_providers::registry::ProviderConfig {
        base_url: Some("https://api.example.com/v1"),
        image_url: Some("https://image.example.com/v1/images/generations"),
        tts_url: Some("https://tts.example.com/v1/audio/speech"),
        stt_url: Some("https://stt.example.com/v1/audio/transcriptions"),
        ..busbar_providers::registry::ProviderConfig::EMPTY
    };
    for (endpoint, want) in [
        ("/v1/images/generations", "https://image.example.com/v1/images/generations"),
        ("/v1/audio/speech", "https://tts.example.com/v1/audio/speech"),
        ("/v1/audio/transcriptions", "https://stt.example.com/v1/audio/transcriptions"),
    ] {
        let (url, method) = super::forward::media_forward_url(&config, endpoint).unwrap();
        assert_eq!((&*url, method), (want, "POST"), "{endpoint}");
    }
    let bare = busbar_providers::registry::ProviderConfig {
        base_url: Some("https://api.example.com/v1"),
        ..busbar_providers::registry::ProviderConfig::EMPTY
    };
    let (url, _) = super::forward::media_forward_url(&bare, "/v1/audio/speech").unwrap();
    assert_eq!(url, "https://api.example.com/v1/audio/speech", "a registry /v1 base is not doubled");
}

// go: internal/handlers/media/media_contracts_test.go::TestMediaContracts_ClientCancellationAbortsUpstream
#[tokio::test]
async fn client_cancellation_aborts_the_upstream_request() {
    /// Signals when the upstream handler is dropped, i.e. when its socket closed.
    struct Canceled(Option<tokio::sync::oneshot::Sender<()>>);
    impl Drop for Canceled {
        fn drop(&mut self) {
            if let Some(sender) = self.0.take() {
                let _ = sender.send(());
            }
        }
    }
    let (hit_tx, hit_rx) = tokio::sync::oneshot::channel::<()>();
    let (canceled_tx, canceled_rx) = tokio::sync::oneshot::channel::<()>();
    let hit_tx = Arc::new(std::sync::Mutex::new(Some(hit_tx)));
    let canceled_tx = Arc::new(std::sync::Mutex::new(Some(canceled_tx)));
    let address = serve(Router::new().fallback(move |_body: Bytes| {
        let hit = hit_tx.lock().unwrap().take();
        let canceled = Canceled(canceled_tx.lock().unwrap().take());
        async move {
            if let Some(hit) = hit {
                let _ = hit.send(());
            }
            let _guard = canceled;
            std::future::pending::<()>().await;
        }
    }))
    .await;
    let (_dir, state) = state();
    seed_connection(
        &state,
        "conn-stt",
        "openai",
        "apikey",
        1,
        json!({"apiKey": "sk-test", "baseUrl": format!("http://{address}")}),
    );
    let request_state = state.clone();
    let request = tokio::spawn(async move {
        post_to(
            super::audio::routes(),
            &request_state,
            "/v1/audio/transcriptions",
            "application/json",
            br#"{"model":"openai/whisper-1"}"#.to_vec(),
            &[],
        )
        .await
    });
    hit_rx.await.expect("the request never reached the upstream");
    request.abort();
    tokio::time::timeout(std::time::Duration::from_secs(2), canceled_rx)
        .await
        .expect("client cancellation did not abort the upstream socket within 2s")
        .expect("upstream guard dropped");
}

// go: internal/handlers/media/media_contracts_test.go::TestMediaContracts_WebFetch_CanceledContext
#[tokio::test]
async fn web_fetch_cancelled_before_it_runs_never_reaches_the_upstream() {
    let hits = Arc::new(AtomicUsize::new(0));
    let address = serve(
        Router::new()
            .fallback(any(|State(hits): State<Arc<AtomicUsize>>| async move {
                hits.fetch_add(1, Ordering::SeqCst);
                ([("content-type", "application/json")], r##"{"content":"# Title"}"##)
            }))
            .with_state(hits.clone()),
    )
    .await;
    let (_dir, state) = state();
    seed_connection(
        &state,
        "conn-jina",
        "jina-reader",
        "apikey",
        1,
        json!({"apiKey": "sk-test", "baseUrl": format!("http://{address}")}),
    );
    // A literal public IP keeps the SSRF check off the DNS resolver.
    let body = br#"{"model":"jina-reader/fetch","url":"http://93.184.216.34/page"}"#.to_vec();
    let send = |state: crate::ApiState, body: Vec<u8>| async move {
        post_to(super::search::routes(), &state, "/v1/web/fetch", "application/json", body, &[]).await
    };

    // The un-cancelled control proves the fixture reaches the upstream at all.
    let (status, _, live) = send(state.clone(), body.clone()).await;
    assert!(
        status == StatusCode::OK && hits.load(Ordering::SeqCst) == 1,
        "control request did not reach upstream: status {status}, hits {}, {}",
        hits.load(Ordering::SeqCst),
        String::from_utf8_lossy(&live)
    );

    // Cancellation here is dropping the request: a task aborted before it first runs yields no
    // response at all, and nothing may arrive at the upstream.
    let cancelled = tokio::spawn(send(state.clone(), body));
    cancelled.abort();
    let outcome = cancelled.await;
    assert!(outcome.is_err_and(|error| error.is_cancelled()), "a cancelled request has no response");
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "a cancelled request reached the upstream; the client context is not on the request"
    );
}

fn seed_pool(state: &crate::ApiState) {
    seed_connection(state, "conn-text-only", "openai", "apikey", 1, json!({"apiKey":"sk-1","mediaEnabled":false}));
    seed_connection(state, "conn-media-only", "openai", "apikey", 2, json!({"apiKey":"sk-2","mediaEnabled":true}));
    seed_connection(
        state,
        "conn-image-disabled",
        "openai",
        "apikey",
        3,
        json!({"apiKey":"sk-3","providerSpecificData":{"disabledKinds":["image"]}}),
    );
}

// go: internal/handlers/media/media_pool_test.go::TestSelectMediaConnections
#[tokio::test]
async fn select_media_connections_excludes_disabled_kinds() {
    let (_dir, state) = state();
    seed_pool(&state);
    let ids = |kind: &str| {
        let mut ids: Vec<String> = state
            .repo
            .get_media_connections("openai", true, Some(kind), None)
            .unwrap()
            .into_iter()
            .map(|connection| connection.id)
            .collect();
        ids.sort();
        ids
    };
    assert_eq!(
        ids("image"),
        ["conn-media-only"],
        "image pool excludes mediaEnabled false and disabledKinds image"
    );
    assert_eq!(
        ids("video"),
        ["conn-image-disabled", "conn-media-only"],
        "video pool includes the disabledKinds image connection and drops the text-only one"
    );
}

// go: internal/handlers/media/media_pool_test.go::TestMediaPoolVsChatRouting
#[tokio::test]
async fn media_pool_vs_chat_routing() {
    use busbar_chat::connections::SelectCtx;

    let (_dir, state) = state();
    seed_connection(&state, "conn-text-only", "custom-media-prov", "apikey", 1, json!({"apiKey":"sk-text","mediaEnabled":false}));
    seed_connection(&state, "conn-media-only", "custom-media-prov", "apikey", 2, json!({"apiKey":"sk-media","mediaEnabled":true}));
    let media = |kind: &str| SelectCtx {
        service_kind: kind.to_owned(),
        ..SelectCtx::default()
    };
    let pick = |provider: &str, pinned: &str, ctx: &SelectCtx| {
        state.chat.get_best_connection(provider, pinned, &[], "", ctx)
    };

    // image/video requests skip the text-only connection and route to the media one
    let image = pick("custom-media-prov", "", &media("image")).unwrap();
    assert_eq!(image.conn.id, "conn-media-only");
    assert_eq!(image.data.api_key, "sk-media");
    assert_eq!(pick("custom-media-prov", "", &media("video")).unwrap().conn.id, "conn-media-only");

    // a chat request keeps conn-text-only eligible and picks it for its higher priority
    let chat = pick("custom-media-prov", "", &SelectCtx::default()).unwrap();
    assert_eq!(chat.conn.id, "conn-text-only");
    assert_eq!(chat.data.api_key, "sk-text");

    // a pinned text connection is ineligible for media (falls back) but honoured for chat
    assert_eq!(
        pick("custom-media-prov", "conn-text-only", &media("image")).unwrap().conn.id,
        "conn-media-only",
        "expected fallback to conn-media-only"
    );
    assert_eq!(
        pick("custom-media-prov", "conn-text-only", &SelectCtx::default()).unwrap().conn.id,
        "conn-text-only",
        "pin honoured in chat"
    );

    // a provider with only media-disabled connections has nothing for media, but serves chat
    seed_connection(&state, "conn-chat-only-provider", "text-only-provider", "apikey", 1, json!({"apiKey":"sk-alone","mediaEnabled":false}));
    assert!(
        pick("text-only-provider", "", &media("image")).is_err(),
        "expected an error for a media request on a text-only provider"
    );
    assert_eq!(
        pick("text-only-provider", "", &SelectCtx::default()).unwrap().conn.id,
        "conn-chat-only-provider"
    );
}

// go: internal/handlers/media/media_pool_test.go::TestIsConnectionMediaActiveHelper
#[test]
fn is_connection_media_active_reads_every_spelling() {
    let cases = [
        ("empty string defaults true", "", "image", true),
        ("empty json defaults true", "{}", "image", true),
        ("top-level mediaEnabled true", r#"{"mediaEnabled":true}"#, "image", true),
        ("top-level mediaEnabled false", r#"{"mediaEnabled":false}"#, "image", false),
        ("top-level isMediaActive false", r#"{"isMediaActive":false}"#, "image", false),
        ("psd mediaEnabled false", r#"{"providerSpecificData":{"mediaEnabled":false}}"#, "image", false),
        ("psd isMediaActive false", r#"{"providerSpecificData":{"isMediaActive":false}}"#, "image", false),
        ("disabledKinds contains kind", r#"{"providerSpecificData":{"disabledKinds":["image"]}}"#, "image", false),
        ("disabledKinds other kind", r#"{"providerSpecificData":{"disabledKinds":["image"]}}"#, "video", true),
        ("disabledKinds media keyword disables all", r#"{"providerSpecificData":{"disabledKinds":["media"]}}"#, "video", false),
        ("disabledKinds media keyword without kind", r#"{"providerSpecificData":{"disabledKinds":["media"]}}"#, "", false),
    ];
    for (name, data, kind, want) in cases {
        assert_eq!(busbar_db::repo::is_connection_media_active(data, Some(kind)), want, "{name}: {data}");
    }
}

async fn models_of(state: &crate::ApiState, kind: &str) -> Value {
    let response = busbar_chat::routes()
        .with_state(state.chat.clone())
        .oneshot(Request::builder().uri(format!("/models/{kind}")).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice(&bytes).expect("model list JSON")
}

// go: internal/handlers/media/models_kind_image_test.go::TestHandleModelsByKind_ImageEmitsResolvableIDs
#[tokio::test]
async fn image_listing_emits_resolvable_ids() {
    let (_dir, state) = state();
    let body = models_of(&state, "image").await;
    let data = body["data"].as_array().expect("data array");
    assert!(!data.is_empty(), "expected at least one image model");
    // The wire shape, not a local map: every entry carries only these fields.
    let allowed = ["id", "object", "kind", "owned_by", "endpoint", "created"];
    let mut checked = 0;
    for entry in data {
        for key in entry.as_object().unwrap().keys() {
            assert!(allowed.contains(&key.as_str()), "entry {entry} carries field {key:?}");
        }
        let id = entry["id"].as_str().unwrap();
        assert!(id.contains('/'), "image listing emitted {id:?}, which has no {{provider}}/{{model}} shape");
        assert_eq!(entry["kind"], "image", "{id}");
        assert_eq!(entry["endpoint"], "/v1/images/generations", "{id}");
        // The generation endpoint resolves the model before dispatching.
        match busbar_chat::resolution::resolve_model(&state.chat, id) {
            Ok(_) => checked += 1,
            Err(error) => panic!("{id:?} is listed but does not resolve: {error}"),
        }
    }
    assert!(checked > 0, "no emitted id resolved; the listing advertises unusable ids");
}

// go: internal/handlers/media/models_kind_image_test.go::TestHandleModelsByKind_ImageListsCodexModels
#[tokio::test]
async fn image_listing_includes_codex_models() {
    let (_dir, state) = state();
    let body = models_of(&state, "image").await;
    let data = body["data"].as_array().expect("data array");
    for want in [
        "codex/gpt-image-2.6-flare",
        "codex/gpt-image-2.6-sunburst",
        "codex/gpt-image-2.5",
        "codex/gpt-image-2",
    ] {
        assert!(
            data.iter().any(|entry| entry["id"] == want),
            "image listing is missing {want:?}; codex image models must be discoverable"
        );
    }
    for entry in data {
        let id = entry["id"].as_str().unwrap();
        if !id.starts_with("codex/") {
            continue;
        }
        assert_eq!(
            (&entry["kind"], &entry["endpoint"]),
            (&json!("image"), &json!("/v1/images/generations")),
            "{id}"
        );
        assert!(
            busbar_chat::resolution::resolve_model(&state.chat, id).is_ok(),
            "{id:?} is listed but does not resolve"
        );
    }
}

// go: internal/handlers/media/models_kind_image_test.go::TestHandleModelsByKind_TTSKeepsProviderIDs
#[tokio::test]
async fn tts_listing_keeps_provider_ids() {
    let (_dir, state) = state();
    let body = models_of(&state, "tts").await;
    let data = body["data"].as_array().expect("data array");
    assert!(!data.is_empty(), "expected at least one tts provider");
    for entry in data {
        let id = entry["id"].as_str().unwrap();
        assert!(
            !id.contains('/'),
            "tts entry {id:?} unexpectedly carries a model segment; the provider-level shape is what /v1/audio/speech expects"
        );
    }
}
