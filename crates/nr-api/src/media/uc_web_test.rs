//! Go `internal/handlers/media/uc_web_test.go`: every persona endpoint is aimed at one loopback
//! fake (Clerk, image API, video API, signed-URL bucket, result URL).

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{
    Router,
    body::{Body, Bytes},
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::Response,
    routing::any,
};
use base64::Engine;
use serde_json::{Value, json};

use super::{
    uc_web::{self, aspect_for},
    uc_web_session::{UcEndpoints, decode_claims, mint, parse_cookie, validate_cookie_at, with_rotated_client},
    uc_web_video,
};
use crate::{
    ApiState,
    media::test_support::{connection_data, seed_connection, serve, state},
};

/// What the fake persona API saw.
#[derive(Default)]
struct Seen {
    clerk_listings: AtomicUsize,
    generation_posts: AtomicUsize,
    signed_posts: AtomicUsize,
    result_ready: AtomicUsize,
    upload: Mutex<Vec<u8>>,
    last_body: Mutex<Value>,
    last_authorization: Mutex<String>,
    signed_authorization: Mutex<String>,
}

/// An unverified JWT whose payload carries `claims`.
fn fake_jwt(claims: Value) -> String {
    format!("head.{}.sig", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string()))
}

fn cookie() -> String {
    format!("__client={}; other=1", fake_jwt(json!({"sid": "sess_legacy"})))
}

async fn fake(
    State(seen): State<Arc<Seen>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let origin = format!("http://{}", headers["host"].to_str().unwrap());
    let path = uri.path();
    let reply = |status: u16, content_type: &str, body: Vec<u8>| {
        Response::builder()
            .status(status)
            .header("content-type", content_type)
            .body(Body::from(body))
            .unwrap()
    };
    let authorization = || headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
    match path {
        "/v1/client" => {
            // The rotating __client chain: every call hands back a new value.
            seen.clerk_listings.fetch_add(1, Ordering::SeqCst);
            Response::builder()
                .header("set-cookie", "__client=rotated-client-jwt; Path=/; Secure")
                .body(Body::from(
                    r#"{"response":{"sessions":[{"id":"sess_idle","status":""},{"id":"sess_active","status":"active"}]}}"#,
                ))
                .unwrap()
        }
        p if p.ends_with("/tokens") => {
            reply(200, "application/json", json!({"jwt": fake_jwt(json!({"uid": "user_42"}))}).to_string().into_bytes())
        }
        "/result" if method == Method::HEAD => {
            // 404 once, then ready.
            if seen.result_ready.fetch_add(1, Ordering::SeqCst) == 0 {
                reply(404, "text/plain", vec![])
            } else {
                reply(200, "image/png", vec![])
            }
        }
        "/result" => reply(200, "image/png", b"PNGDATA".to_vec()),
        "/generate-signed-url" => {
            seen.signed_posts.fetch_add(1, Ordering::SeqCst);
            *seen.signed_authorization.lock().unwrap() = authorization();
            reply(
                200,
                "application/json",
                json!({"signed_url": format!("{origin}/upload"), "blob_name": "blob-1"}).to_string().into_bytes(),
            )
        }
        "/upload" => {
            *seen.upload.lock().unwrap() = body.to_vec();
            reply(200, "text/plain", vec![])
        }
        "/v2/image-gen" | "/image_to_video" => {
            seen.generation_posts.fetch_add(1, Ordering::SeqCst);
            *seen.last_authorization.lock().unwrap() = authorization();
            *seen.last_body.lock().unwrap() = serde_json::from_slice(&body).unwrap_or(Value::Null);
            reply(
                200,
                "application/json",
                json!({"url": format!("{origin}/result"), "timeout_seconds": 1}).to_string().into_bytes(),
            )
        }
        _ => reply(404, "text/plain", vec![]),
    }
}

async fn fake_site() -> (Arc<Seen>, UcEndpoints) {
    let seen = Arc::new(Seen::default());
    let address = serve(Router::new().fallback(any(fake)).with_state(seen.clone())).await;
    let base = format!("http://{address}");
    let endpoints = UcEndpoints {
        clerk_fapi: base.clone(),
        image_url: format!("{base}/v2/image-gen"),
        video_url: format!("{base}/image_to_video"),
        signed_url: format!("{base}/generate-signed-url"),
        poll_interval: Duration::from_millis(10),
    };
    (seen, endpoints)
}

/// A state with one uc-web cookie connection (`conn-uc-1`).
fn seeded_state(cookie: &str) -> (tempfile::TempDir, ApiState) {
    let (dir, state) = state();
    seed_connection(&state, "conn-uc-1", "uc-web", "cookie", 1, json!({"apiKey": cookie}));
    (dir, state)
}

async fn body_json(response: Response) -> (StatusCode, Value) {
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

// go: internal/handlers/media/uc_web_test.go::TestUcDecodeJWT
#[test]
fn decode_claims_reads_payload_and_rejects_malformed_tokens() {
    let claims = decode_claims(&fake_jwt(json!({"uid": "user_1", "sid": "sess_9"}))).expect("claims");
    assert_eq!(claims["uid"], "user_1");
    assert_eq!(claims["sid"], "sess_9");
    assert!(decode_claims("garbage").is_none(), "malformed tokens must read as nil");
    assert!(decode_claims("a.b").is_none(), "malformed tokens must read as nil");
    assert!(decode_claims("a.b.c.d").is_none(), "only three-part tokens carry claims");
}

// go: internal/handlers/media/uc_web_test.go::TestUcCookieJarAndRotation
#[test]
fn cookie_jar_and_rotation() {
    let jar = parse_cookie("__client=abc; other=1; empty=; __client=dup");
    assert_eq!(jar["__client"], "dup", "last duplicate should win");
    assert!(jar.contains_key("empty"));
    assert!(!parse_cookie("=orphan; ok=1").contains_key(""), "an unnamed cookie is dropped");

    assert_eq!(with_rotated_client("__client=old; x=1", ""), "", "no rotation must answer empty");
    assert_eq!(with_rotated_client("__client=old; x=1", "old"), "", "same rotation must answer empty");
    let rotated = with_rotated_client("__client=old; x=1", "new");
    assert!(
        rotated == "__client=new; x=1" || rotated == "x=1; __client=new",
        "rotated header = {rotated:?}"
    );
}

// go: internal/handlers/media/uc_web_test.go::TestUcMintSession
#[tokio::test]
async fn mint_session_resolves_sessions_and_rotation() {
    let (seen, endpoints) = fake_site().await;
    let (_dir, state) = state();

    let missing = mint(&state, &endpoints, "other=1").await.expect_err("a cookie without __client must fail");
    assert_eq!(missing.status, StatusCode::UNAUTHORIZED, "expected typed 401");
    assert!(missing.message.contains("__client"), "expected __client guidance, got {}", missing.message);

    // A legacy sid claim mints without the client listing.
    let session = mint(&state, &endpoints, &cookie()).await.expect("mint");
    assert_eq!(session.uid, "user_42");
    assert_eq!(seen.clerk_listings.load(Ordering::SeqCst), 0, "legacy sid must skip the /v1/client listing");

    // The client listing resolves the active session and surfaces the rotated cookie.
    let session = mint(&state, &endpoints, "__client=opaque").await.expect("mint");
    assert_eq!(session.uid, "user_42");
    assert_eq!(session.rotated_client, "rotated-client-jwt", "rotated __client was not surfaced");
    assert_eq!(seen.clerk_listings.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn mint_session_reports_clerk_refusals() {
    // A token mint answering 403 is relayed with its status and a body excerpt.
    let address = serve(Router::new().fallback(any(|| async { (StatusCode::FORBIDDEN, "nope") }))).await;
    let endpoints = UcEndpoints { clerk_fapi: format!("http://{address}"), ..UcEndpoints::production() };
    let (_dir, state) = state();
    let error = mint(&state, &endpoints, &cookie()).await.expect_err("403 must fail");
    assert_eq!(error.status, StatusCode::FORBIDDEN);
    assert!(error.message.contains("HTTP 403") && error.message.contains("nope"), "{}", error.message);

    // No active session in the listing: guidance, 401.
    let address = serve(Router::new().fallback(any(|| async { r#"{"response":{"sessions":[]}}"# }))).await;
    let endpoints = UcEndpoints { clerk_fapi: format!("http://{address}"), ..UcEndpoints::production() };
    let error = mint(&state, &endpoints, "__client=opaque").await.expect_err("no session");
    assert_eq!(error.status, StatusCode::UNAUTHORIZED);
    assert!(error.message.contains("Clerk session not found"), "{}", error.message);
}

// go: internal/handlers/media/uc_web_test.go::TestHandleUcWebImage
#[tokio::test]
async fn handle_image_posts_mapped_aspect_and_returns_the_artifact() {
    let (seen, endpoints) = fake_site().await;
    let (_dir, state) = seeded_state(&cookie());

    let response = uc_web::image_lane(
        &state,
        &endpoints,
        "seedream-v4.5",
        br#"{"model":"uc/seedream-v4.5","prompt":"a cat","size":"1792x1024"}"#,
    )
    .await;
    let (status, out) = body_json(response).await;
    assert_eq!(status, StatusCode::OK, "{out}");

    assert_eq!(seen.generation_posts.load(Ordering::SeqCst), 1);
    let payload = seen.last_body.lock().unwrap().clone();
    assert_eq!(payload["prompt"], "a cat");
    assert_eq!(payload["model_version"], "seedream-v4.5");
    assert_eq!(payload["mode"], "dev");
    assert_eq!(payload["moderationMode"], "SUPER_LIGHT");
    assert_eq!(payload["country"], "US");
    // 1792x1024 (1.75) is closest to 16:9 (1.78) within the model's aspects.
    assert_eq!(payload["aspect_ratio"], "16:9", "{payload}");
    assert_eq!(payload["imageWidth"], "1024");
    assert_eq!(payload["imageHeight"], "576");
    let bearer = seen.last_authorization.lock().unwrap().clone();
    assert!(bearer.starts_with("Bearer head."), "Authorization = {bearer:?}");

    let data = out["data"].as_array().expect("data");
    assert_eq!(data.len(), 1, "client body = {out}");
    let decoded = base64::engine::general_purpose::STANDARD.decode(data[0]["b64_json"].as_str().unwrap()).unwrap();
    assert_eq!(decoded, b"PNGDATA", "artifact bytes");
    assert_eq!(data[0]["mime_type"], "image/png");
}

// go: internal/handlers/media/uc_web_test.go::TestHandleUcWebImageValidation
#[tokio::test]
async fn handle_image_validation() {
    let (seen, endpoints) = fake_site().await;
    let (_dir, state) = seeded_state(&cookie());

    // Unknown model answers a typed 400.
    let (status, out) = body_json(uc_web::image_lane(&state, &endpoints, "nope", br#"{"prompt":"x"}"#).await).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
    assert!(out["error"]["message"].as_str().unwrap().contains("Unknown UC image model"), "{out}");
    assert_eq!(seen.generation_posts.load(Ordering::SeqCst), 0, "a refused model must not reach the API");

    // Resolution pins to the first allowed value.
    let (status, out) =
        body_json(uc_web::image_lane(&state, &endpoints, "seedream-v5-flash", br#"{"prompt":"x"}"#).await).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(seen.last_body.lock().unwrap()["resolution"], "1k");

    // A listed resolution is honoured case-insensitively; models without a list send none.
    body_json(
        uc_web::image_lane(&state, &endpoints, "seedream-v5-flash", br#"{"prompt":"x","resolution":"2K"}"#).await,
    )
    .await;
    assert_eq!(seen.last_body.lock().unwrap()["resolution"], "2k");
    body_json(uc_web::image_lane(&state, &endpoints, "seedream-v4.5", br#"{"prompt":"x"}"#).await).await;
    assert!(seen.last_body.lock().unwrap().get("resolution").is_none());

    // The wan-2.6-image catalog id posts the upstream `wan-2.6` model_version.
    body_json(uc_web::image_lane(&state, &endpoints, "wan-2.6-image", br#"{"prompt":"x"}"#).await).await;
    assert_eq!(seen.last_body.lock().unwrap()["model_version"], "wan-2.6");

    // The bare provider names fall back to the default model; a missing prompt is a plain 502.
    body_json(uc_web::image_lane(&state, &endpoints, "uc-web", br#"{"prompt":"x"}"#).await).await;
    assert_eq!(seen.last_body.lock().unwrap()["model_version"], "seedream-v4.5");
    let (status, out) = body_json(uc_web::image_lane(&state, &endpoints, "", br#"{"model":"uc/nope","prompt":" "}"#).await).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{out}");
    assert_eq!(out["error"]["message"], "missing required field: prompt");
}

#[tokio::test]
async fn generation_persists_rotated_cookie_and_stamps_the_connection() {
    let (_seen, endpoints) = fake_site().await;
    // An opaque __client forces the listing, which rotates the cookie.
    let (_dir, state) = seeded_state("__client=opaque; other=1");

    let (status, out) = body_json(uc_web::image_lane(&state, &endpoints, "seedream-v4.5", br#"{"prompt":"x"}"#).await).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let data = connection_data(&state, "conn-uc-1");
    assert_eq!(data["apiKey"], "__client=rotated-client-jwt; other=1", "{data}");
    let stored = state.repo.get_provider_connection_by_id("conn-uc-1").unwrap().unwrap();
    assert!(stored.last_used_at.is_some(), "the connection must be stamped used");
}

#[tokio::test]
async fn generation_without_a_connection_is_a_plain_502() {
    let (_seen, endpoints) = fake_site().await;
    let (_dir, state) = state();
    let (status, out) = body_json(uc_web::image_lane(&state, &endpoints, "seedream-v4.5", br#"{"prompt":"x"}"#).await).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(out["error"]["message"].as_str().unwrap().starts_with("no active connection for uc-web"), "{out}");
}

// go: internal/handlers/media/uc_web_test.go::TestHandleUcWebVideo
#[tokio::test]
async fn handle_video_text_and_image_to_video() {
    // Text-to-video posts a null blob and never touches the signed-url endpoint.
    {
        let (seen, endpoints) = fake_site().await;
        let (_dir, state) = seeded_state(&cookie());
        let (status, out) = body_json(
            uc_web_video::video_lane(&state, &endpoints, "default", br#"{"prompt":"a dance","seconds":8}"#).await,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{out}");
        let payload = seen.last_body.lock().unwrap().clone();
        assert!(payload["media_blob_name"].is_null(), "t2v must post a null blob, got {payload}");
        assert_eq!(payload["seconds"], 8);
        assert_eq!(payload["num_frames"], 129);
        assert_eq!(payload["aspect_ratio"], "auto");
        assert_eq!(payload["resolution"], "480p");
        assert_eq!(seen.signed_posts.load(Ordering::SeqCst), 0, "t2v must not touch the signed-url endpoint");
    }

    // Image-to-video uploads through the signed URL.
    {
        let (seen, endpoints) = fake_site().await;
        let (_dir, state) = seeded_state(&cookie());
        let data_url =
            format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode("INPUTIMAGE"));
        let body = json!({"prompt": "animate", "image": data_url}).to_string();
        let (status, out) = body_json(uc_web_video::video_lane(&state, &endpoints, "wan-2.6", body.as_bytes()).await).await;
        assert_eq!(status, StatusCode::OK, "{out}");
        assert_eq!(seen.signed_posts.load(Ordering::SeqCst), 1);
        assert!(seen.signed_authorization.lock().unwrap().starts_with("Bearer head."));
        assert_eq!(&*seen.upload.lock().unwrap(), b"INPUTIMAGE", "uploaded bytes");
        assert_eq!(seen.last_body.lock().unwrap()["media_blob_name"], "blob-1");
    }

    // An unknown model refuses the request with a typed 400.
    let (seen, endpoints) = fake_site().await;
    let (_dir, state) = seeded_state(&cookie());
    let (status, out) =
        body_json(uc_web_video::video_lane(&state, &endpoints, "not-a-model", br#"{"prompt":"x"}"#).await).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
    assert_eq!(seen.generation_posts.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn video_defaults_follow_the_model_catalog() {
    let (seen, endpoints) = fake_site().await;
    let (_dir, state) = seeded_state(&cookie());
    // sora-2 lists 4/8/12 seconds: a missing or invalid `seconds` takes the first.
    for body in [r#"{"prompt":"x"}"#, r#"{"prompt":"x","seconds":"abc"}"#, r#"{"prompt":"x","seconds":0}"#] {
        let (status, out) = body_json(uc_web_video::video_lane(&state, &endpoints, "sora-2", body.as_bytes()).await).await;
        assert_eq!(status, StatusCode::OK, "{out}");
        assert_eq!(seen.last_body.lock().unwrap()["seconds"], 4, "{body}");
    }
    // A model with no list falls back to 5 and the 9:16-less catalog aspect, and a numeric string parses.
    body_json(uc_web_video::video_lane(&state, &endpoints, "wan-2.7", br#"{"prompt":"x","seconds":"6"}"#).await).await;
    let payload = seen.last_body.lock().unwrap().clone();
    assert_eq!((payload["seconds"].clone(), payload["num_frames"].clone()), (json!(6), json!(97)));
    assert_eq!(payload["aspect_ratio"], "9:16");
    // Resolutions pin to the model list; the pro flags follow the model id.
    body_json(
        uc_web_video::video_lane(&state, &endpoints, "turbo", br#"{"prompt":"x","resolution":"720p"}"#).await,
    )
    .await;
    let payload = seen.last_body.lock().unwrap().clone();
    assert_eq!(payload["resolution"], "720p");
    assert_eq!(payload["sora_resolution"], "720p");
    assert_eq!(payload["turbo"], true);
    assert_eq!(payload["pro_mode"], false);
}

// go: internal/handlers/media/uc_web_test.go::TestUcAspectFor
#[test]
fn aspect_for_resolves_ratio_and_pixel_size() {
    for (name, size, allowed, want) in [
        ("direct ratio", "16:9", vec![], "16:9"),
        ("direct ratio outside the allowed list falls back", "16:9", vec!["1:1", "9:16"], "1:1"),
        ("closest WxH", "1792x1024", vec!["1:1", "16:9", "9:16"], "16:9"),
        ("portrait WxH", "768x1344", vec![], "9:16"),
        ("garbage falls back to the first allowed", "banana", vec!["3:4"], "3:4"),
        ("garbage with no list falls back to 1:1", "banana", vec![], "1:1"),
    ] {
        let got = aspect_for(size, &allowed).unwrap_or_else(|| panic!("{name}: no aspect"));
        assert_eq!(got["aspect_ratio"], want, "{name}: aspect_for({size:?}, {allowed:?}) = {got:?}");
        assert!(got.contains_key("imageWidth") && got.contains_key("imageHeight"), "{name}: pixel size missing: {got:?}");
    }
}

// go: internal/handlers/media/uc_web_test.go::TestValidateUcWebCookie
#[tokio::test]
async fn validate_cookie_mints_a_session_without_generating() {
    let (seen, endpoints) = fake_site().await;
    let (_dir, state) = state();
    assert_eq!(validate_cookie_at(&state, &endpoints, &cookie()).await, (true, String::new()));
    let (valid, message) = validate_cookie_at(&state, &endpoints, "other=1").await;
    assert!(!valid && !message.is_empty(), "a cookie without __client must fail with guidance, got {valid} {message:?}");
    assert_eq!(seen.generation_posts.load(Ordering::SeqCst), 0);
}

// go: internal/handlers/media/uc_web_test.go::TestUcResolveImageBytes_RefusesPrivateLoopbackAndRedirects
#[tokio::test]
async fn resolve_image_bytes_refuses_reachable_loopback() {
    let hits = Arc::new(AtomicUsize::new(0));
    let seen = hits.clone();
    let address = serve(Router::new().fallback(any(move || {
        let seen = seen.clone();
        async move {
            seen.fetch_add(1, Ordering::SeqCst);
            ([("content-type", "image/png")], b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR".as_slice())
        }
    })))
    .await;
    let error = super::uc_web_session::resolve_image_bytes(&format!("http://{address}/img.png"))
        .await
        .expect_err("expected loopback input image URL to be refused");
    assert!(error.message.contains("SSRF"), "refusal must name SSRF guard, got: {}", error.message);
    assert_eq!(hits.load(Ordering::SeqCst), 0, "loopback server received a request");
    // The redirect-to-private half runs where the scripted first hop lives
    // (`vision_image_download::tests::uc_resolve_image_bytes_refuses_redirect_to_loopback`).
}

#[tokio::test]
async fn resolve_image_bytes_decodes_data_urls_and_bare_base64() {
    use super::uc_web_session::resolve_image_bytes;
    let b64 = base64::engine::general_purpose::STANDARD.encode("IMG");
    assert_eq!(resolve_image_bytes(&format!("data:image/png;base64,{b64}")).await.unwrap(), b"IMG");
    assert_eq!(resolve_image_bytes(&b64).await.unwrap(), b"IMG");
    assert!(resolve_image_bytes("%%%not base64%%%").await.is_err());
}
