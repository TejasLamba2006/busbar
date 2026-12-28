use super::media::{GenerateRequest, find_video_url, generate};
use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, Uri},
    routing::any,
};
use base64::Engine;
use serde_json::Value;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use tokio::net::TcpListener;

#[derive(Clone)]
struct MockState {
    body: String,
    video: Vec<u8>,
    seen: Arc<Mutex<Vec<Value>>>,
    count: Arc<AtomicUsize>,
}

async fn mock(
    State(state): State<MockState>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> axum::response::Response {
    if uri.path().starts_with("/v/") || uri.path().ends_with("/final.mp4") {
        return axum::response::Response::builder()
            .status(http::StatusCode::OK)
            .header("content-type", "video/mp4")
            .body(axum::body::Body::from(state.video))
            .unwrap();
    }
    if headers
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("image/") || value.starts_with("video/"))
    {
        return axum::response::Response::builder()
            .status(http::StatusCode::OK)
            .header("content-type", "video/mp4")
            .body(axum::body::Body::from(state.video))
            .unwrap();
    }
    if headers.get("accept").and_then(|value| value.to_str().ok()) == Some("*/*") {
        return axum::response::Response::builder()
            .status(http::StatusCode::OK)
            .header("content-type", "image/jpeg")
            .body(axum::body::Body::from(vec![
                0xff, 0xd8, 0xff, 0xe0, 0, 0, 0, 0,
            ]))
            .unwrap();
    }
    if let Ok(payload) = serde_json::from_slice::<Value>(&body) {
        state.seen.lock().unwrap().push(payload);
    }
    state.count.fetch_add(1, Ordering::SeqCst);
    axum::response::Response::builder()
        .status(http::StatusCode::OK)
        .header("content-type", "text/plain")
        .body(axum::body::Body::from(state.body))
        .unwrap()
}

async fn server(
    body: &str,
    asset: &[u8],
) -> (
    reqwest::Client,
    String,
    Arc<Mutex<Vec<Value>>>,
    Arc<AtomicUsize>,
) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let count = Arc::new(AtomicUsize::new(0));
    let state = MockState {
        body: body.into(),
        video: asset.to_vec(),
        seen: seen.clone(),
        count: count.clone(),
    };
    let app = Router::new().fallback(any(mock)).with_state(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (
        reqwest::Client::new(),
        format!("http://{address}"),
        seen,
        count,
    )
}

// go: internal/proxy/executor/grok_web_media_test.go::TestGrokFindVideoURL
#[test]
fn grok_find_video_url_deep_scans_and_uses_last_hit() {
    assert_eq!(
        find_video_url(
            r#"{"result":{"response":{"cardAttachment":{"jsonData":"{\"videoUrl\":\"https://assets.grok.com/v/abc.mp4\"}"}}}}"#
        ),
        "https://assets.grok.com/v/abc.mp4"
    );
    assert_eq!(
        find_video_url(
            "{\"a\":{\"u\":\"https://x/one.mp4\"}}\n{\"b\":{\"u\":\"https://x/two.mp4\"}}"
        ),
        "https://x/two.mp4"
    );
    assert!(find_video_url(r#"{"nothing":"here"}"#).is_empty());
}

// go: internal/proxy/executor/grok_web_media_test.go::TestGenerateGrokMediaImage
#[tokio::test]
async fn grok_generate_image_payload_and_download() {
    let raw = r#"{"result":{"response":{"cardAttachment":{"jsonData":"{\"image_chunk\":{\"progress\":100,\"imageUrl\":\"/img/final.jpg\",\"mimeType\":\"image/jpeg\"}}"}}}}"#;
    let asset = [0xff, 0xd8, 0xff, 0xe0, 0, 0, 0, 0];
    let (client, root, seen, _) = server(raw, &asset).await;
    let result = generate(GenerateRequest {
        client: &client,
        chat_url: &format!("{root}/rest/app-chat/conversations/new"),
        assets_base: &root,
        cookie: "sso=abc",
        prompt: "a cat",
        kind: "image",
        size: "1:1",
        duration: 0.0,
        count: 1,
    })
    .await
    .unwrap();
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].mime, "image/jpeg");
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(&result[0].b64)
            .unwrap(),
        asset
    );
    let payload = &seen.lock().unwrap()[0];
    assert_eq!(payload["modelName"], "grok-4-1-thinking-1129");
    assert_eq!(payload["enableImageGeneration"], true);
    assert_eq!(payload["message"], "Generate an image (1:1): a cat");
}

// go: internal/proxy/executor/grok_web_media_test.go::TestGenerateGrokMediaVideo
#[tokio::test]
async fn grok_generate_video_downloads_one_asset() {
    let raw = r#"{"result":{"response":{"cardAttachment":{"jsonData":"{\"render\":{\"url\":\"/v/final.mp4\"}}"}}}}"#;
    let mp4 = b"aaaaftyp\0\0\0\0";
    let (client, root, seen, count) = server(raw, mp4).await;
    let result = generate(GenerateRequest {
        client: &client,
        chat_url: &format!("{root}/rest/app-chat/conversations/new"),
        assets_base: &root,
        cookie: "sso=abc",
        prompt: "a dance",
        kind: "video",
        size: "9:16",
        duration: 8.0,
        count: 3,
    })
    .await
    .unwrap();
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].mime, "video/mp4");
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(&result[0].b64)
            .unwrap(),
        mp4
    );
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let payload = &seen.lock().unwrap()[0];
    assert_eq!(payload["modelName"], "imagine-video-gen");
    assert_eq!(payload["kind"], "CONVERSATION_KIND_IMAGINE");
    assert_eq!(
        payload["mediaGenInput"]["textToVideo"]["aspectRatio"],
        "9:16"
    );
    assert_eq!(payload["mediaGenInput"]["textToVideo"]["duration"], 8.0);
    assert_eq!(
        payload["mediaGenInput"]["textToVideo"]["resolutionName"],
        "480p"
    );
    assert_eq!(payload["message"], "a dance --mode=custom");
}

// go: internal/proxy/executor/grok_web_media_test.go::TestGenerateGrokMediaGuards
#[tokio::test]
async fn grok_media_rejects_missing_inputs_and_moderated_images() {
    let (client, root, _, _) = server("{}", &[]).await;
    assert!(
        generate(GenerateRequest {
            client: &client, chat_url: &root, assets_base: &root, cookie: "", prompt: "x",
            kind: "image", size: "", duration: 0.0, count: 1,
        })
        .await
        .is_err()
    );
    assert!(
        generate(GenerateRequest {
            client: &client, chat_url: &root, assets_base: &root, cookie: "sso=abc", prompt: "  ",
            kind: "image", size: "", duration: 0.0, count: 1,
        })
        .await
        .is_err()
    );
    assert!(
        generate(GenerateRequest {
            client: &client, chat_url: &root, assets_base: &root, cookie: "sso=abc", prompt: "x",
            kind: "audio", size: "", duration: 0.0, count: 1,
        })
        .await
        .is_err()
    );
    let error = generate(GenerateRequest {
        client: &client, chat_url: &root, assets_base: &root, cookie: "sso=abc", prompt: "x",
        kind: "image", size: "", duration: 0.0, count: 1,
    })
    .await
    .unwrap_err();
    assert!(error.to_string().contains("no completed image chunk"));
}
