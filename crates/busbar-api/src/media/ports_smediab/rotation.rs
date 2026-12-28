//! Go `media_forward_rotation_test.go`: account rotation, locks and probe mode of the
//! generic media forwarder and the systemone lane.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use axum::{
    Router,
    http::{HeaderMap, StatusCode},
    routing::any,
};
use serde_json::json;

use crate::{
    ApiState,
    media::{
        PROBE,
        test_support::{post as post_to, seed_connection, serve, state},
    },
};

pub(super) type Hits = Arc<Mutex<HashMap<String, usize>>>;

/// `(auth header, status, content type, body)` answered per upstream key.
pub(super) type Script = Vec<(&'static str, u16, &'static str, Vec<u8>)>;

pub(super) fn scripted(
    script: Script,
    extra: Option<(&'static str, &'static str)>,
) -> (Router, Hits) {
    let hits: Hits = Arc::default();
    let seen = hits.clone();
    let script = Arc::new(script);
    let router = Router::new().fallback(any(move |headers: HeaderMap| {
        let seen = seen.clone();
        let script = script.clone();
        async move {
            let auth = headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_owned();
            *seen.lock().unwrap().entry(auth.clone()).or_default() += 1;
            let Some((_, status, content_type, body)) = script
                .iter()
                .find(|(key, ..)| format!("Bearer {key}") == auth)
            else {
                return (StatusCode::UNAUTHORIZED, HeaderMap::new(), Vec::new());
            };
            let mut out = HeaderMap::new();
            out.insert("content-type", content_type.parse().unwrap());
            if let Some((name, value)) = extra {
                out.insert(name, value.parse().unwrap());
            }
            (StatusCode::from_u16(*status).unwrap(), out, body.clone())
        }
    }));
    (router, hits)
}

pub(super) fn count(hits: &Hits, key: &str) -> usize {
    hits.lock()
        .unwrap()
        .get(&format!("Bearer {key}"))
        .copied()
        .unwrap_or(0)
}

pub(super) fn seed_pair(
    state: &ApiState,
    provider: &str,
    keys: [&str; 2],
    base: &str,
    ids: [&str; 2],
) {
    for (index, (key, id)) in keys.iter().zip(ids).enumerate() {
        seed_connection(
            state,
            id,
            provider,
            "apikey",
            index as i64 + 1,
            json!({"apiKey": key, "baseUrl": base}),
        );
    }
}

pub(super) async fn post_media(
    state: &ApiState,
    router: Router<ApiState>,
    path: &str,
    body: &str,
    headers: &[(&str, &str)],
    probe: bool,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let call = post_to(
        router,
        state,
        path,
        "application/json",
        body.as_bytes().to_vec(),
        headers,
    );
    if probe {
        PROBE.scope(true, call).await
    } else {
        call.await
    }
}

pub(super) fn body_text(body: &[u8]) -> String {
    String::from_utf8_lossy(body).into_owned()
}

const OK_IMAGE: &str = r#"{"created":1,"data":[{"url":"https://example.com/cat.png"}]}"#;
const IMG_BODY: &str = r#"{"model":"openai/dall-e-3","prompt":"cat"}"#;

// go: internal/handlers/media/media_forward_rotation_test.go::TestForwardMediaRequest_ConnectionRotation
#[tokio::test]
async fn forward_media_request_connection_rotation() {
    let images = || crate::media::images::routes();
    let speech = || crate::media::audio::routes();

    // rotates_on_429_and_locks_failed_connection
    {
        let (router, hits) = scripted(
            vec![
                (
                    "sk-img-1",
                    429,
                    "application/json",
                    br#"{"error":{"message":"rate limit exceeded"}}"#.to_vec(),
                ),
                (
                    "sk-img-2",
                    200,
                    "application/json",
                    OK_IMAGE.as_bytes().to_vec(),
                ),
            ],
            None,
        );
        let address = serve(router).await;
        let (_dir, state) = state();
        seed_pair(
            &state,
            "openai",
            ["sk-img-1", "sk-img-2"],
            &format!("http://{address}"),
            ["conn-img-1", "conn-img-2"],
        );
        let (status, _, body) = post_media(
            &state,
            images(),
            "/images/generations",
            IMG_BODY,
            &[],
            false,
        )
        .await;
        assert_eq!(
            (status, body_text(&body)),
            (StatusCode::OK, OK_IMAGE.to_owned())
        );
        assert_eq!((count(&hits, "sk-img-1"), count(&hits, "sk-img-2")), (1, 1));
        let (status, _, body) = post_media(
            &state,
            images(),
            "/images/generations",
            IMG_BODY,
            &[],
            false,
        )
        .await;
        assert_eq!(
            (status, body_text(&body)),
            (StatusCode::OK, OK_IMAGE.to_owned())
        );
        assert_eq!(
            (count(&hits, "sk-img-1"), count(&hits, "sk-img-2")),
            (1, 2),
            "cooled conn-img-1 must be skipped"
        );
    }

    // rotates_on_401_invalid_key
    {
        let audio = b"ID3-mock-mp3-audio-bytes".to_vec();
        let (router, hits) = scripted(
            vec![
                (
                    "sk-tts-1",
                    401,
                    "application/json",
                    br#"{"error":{"message":"invalid api key"}}"#.to_vec(),
                ),
                ("sk-tts-2", 200, "audio/mpeg", audio.clone()),
            ],
            None,
        );
        let address = serve(router).await;
        let (_dir, state) = state();
        seed_pair(
            &state,
            "openai",
            ["sk-tts-1", "sk-tts-2"],
            &format!("http://{address}"),
            ["conn-tts-1", "conn-tts-2"],
        );
        let tts = r#"{"model":"openai/tts-1","input":"hello","voice":"alloy"}"#;
        let (status, _, body) =
            post_media(&state, speech(), "/audio/speech", tts, &[], false).await;
        assert_eq!((status, body), (StatusCode::OK, audio.clone()));
        assert_eq!((count(&hits, "sk-tts-1"), count(&hits, "sk-tts-2")), (1, 1));
        let (status, _, body) =
            post_media(&state, speech(), "/audio/speech", tts, &[], false).await;
        assert_eq!((status, body), (StatusCode::OK, audio));
        assert_eq!(
            (count(&hits, "sk-tts-1"), count(&hits, "sk-tts-2")),
            (1, 2),
            "locked conn-tts-1 stays skipped"
        );
    }

    // does_not_rotate_or_lock_on_non_retryable_400
    {
        let client_err = r#"{"error":{"message":"invalid prompt"}}"#;
        let (router, hits) = scripted(
            vec![
                (
                    "sk-img-1",
                    400,
                    "application/json",
                    client_err.as_bytes().to_vec(),
                ),
                (
                    "sk-img-2",
                    200,
                    "application/json",
                    OK_IMAGE.as_bytes().to_vec(),
                ),
            ],
            None,
        );
        let address = serve(router).await;
        let (_dir, state) = state();
        seed_pair(
            &state,
            "openai",
            ["sk-img-1", "sk-img-2"],
            &format!("http://{address}"),
            ["conn-img-1", "conn-img-2"],
        );
        let (status, _, body) = post_media(
            &state,
            images(),
            "/images/generations",
            IMG_BODY,
            &[],
            false,
        )
        .await;
        assert_eq!(
            (status, body_text(&body)),
            (StatusCode::BAD_REQUEST, client_err.to_owned())
        );
        assert_eq!((count(&hits, "sk-img-1"), count(&hits, "sk-img-2")), (1, 0));
        let (status, ..) = post_media(
            &state,
            images(),
            "/images/generations",
            IMG_BODY,
            &[],
            false,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            (count(&hits, "sk-img-1"), count(&hits, "sk-img-2")),
            (2, 0),
            "a 400 must not lock conn-img-1"
        );
    }

    // video_create_rotates_on_429_but_does_not_rotate_on_500
    {
        let video = r#"{"model":"openai/sora-2","prompt":"wave"}"#;
        let video_ok = r#"{"id":"vid_123","status":"queued"}"#;
        let (router, hits) = scripted(
            vec![
                (
                    "sk-vid-1",
                    429,
                    "application/json",
                    br#"{"error":{"message":"rate limit exceeded"}}"#.to_vec(),
                ),
                (
                    "sk-vid-2",
                    200,
                    "application/json",
                    video_ok.as_bytes().to_vec(),
                ),
            ],
            None,
        );
        let address = serve(router).await;
        let (_dir, state) = state();
        seed_pair(
            &state,
            "openai",
            ["sk-vid-1", "sk-vid-2"],
            &format!("http://{address}"),
            ["conn-vid-1", "conn-vid-2"],
        );
        let (status, _, body) = post_media(
            &state,
            crate::media::images::routes(),
            "/videos/generations",
            video,
            &[],
            false,
        )
        .await;
        assert_eq!(
            (status, body_text(&body)),
            (StatusCode::OK, video_ok.to_owned())
        );
        assert_eq!((count(&hits, "sk-vid-1"), count(&hits, "sk-vid-2")), (1, 1));

        let server_err = r#"{"error":{"message":"upstream internal error"}}"#;
        let (router, hits) = scripted(
            vec![
                (
                    "sk-vid-1",
                    500,
                    "application/json",
                    server_err.as_bytes().to_vec(),
                ),
                (
                    "sk-vid-2",
                    200,
                    "application/json",
                    video_ok.as_bytes().to_vec(),
                ),
            ],
            None,
        );
        let address = serve(router).await;
        let (_dir, state) = crate::media::test_support::state();
        seed_pair(
            &state,
            "openai",
            ["sk-vid-1", "sk-vid-2"],
            &format!("http://{address}"),
            ["conn-vid-1", "conn-vid-2"],
        );
        let (status, _, body) = post_media(
            &state,
            crate::media::images::routes(),
            "/videos/generations",
            video,
            &[],
            false,
        )
        .await;
        assert_eq!(
            (status, body_text(&body)),
            (StatusCode::INTERNAL_SERVER_ERROR, server_err.to_owned())
        );
        assert_eq!((count(&hits, "sk-vid-1"), count(&hits, "sk-vid-2")), (1, 0));
        let (status, ..) = post_media(
            &state,
            crate::media::images::routes(),
            "/videos/generations",
            video,
            &[],
            false,
        )
        .await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            (count(&hits, "sk-vid-1"), count(&hits, "sk-vid-2")),
            (2, 0),
            "a 500 on billable video creation must not lock"
        );
    }

    // respects_pinned_x_connection_id_header
    {
        let (router, hits) = scripted(
            vec![
                (
                    "sk-img-1",
                    429,
                    "application/json",
                    br#"{"error":{"message":"rate limited"}}"#.to_vec(),
                ),
                (
                    "sk-img-2",
                    200,
                    "application/json",
                    OK_IMAGE.as_bytes().to_vec(),
                ),
            ],
            None,
        );
        let address = serve(router).await;
        let (_dir, state) = state();
        seed_pair(
            &state,
            "openai",
            ["sk-img-1", "sk-img-2"],
            &format!("http://{address}"),
            ["conn-img-1", "conn-img-2"],
        );
        let (status, _, body) = post_media(
            &state,
            images(),
            "/images/generations",
            IMG_BODY,
            &[("x-connection-id", "conn-img-1")],
            false,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::TOO_MANY_REQUESTS,
            "{}",
            body_text(&body)
        );
        assert_eq!((count(&hits, "sk-img-1"), count(&hits, "sk-img-2")), (1, 0));
    }

    // returns_last_upstream_error_when_all_connections_exhausted
    {
        let quota = r#"{"error":{"message":"quota exceeded"}}"#;
        let (router, hits) = scripted(
            vec![
                (
                    "sk-img-1",
                    429,
                    "application/json",
                    quota.as_bytes().to_vec(),
                ),
                (
                    "sk-img-2",
                    429,
                    "application/json",
                    quota.as_bytes().to_vec(),
                ),
            ],
            Some(("x-upstream-err", "retry-later")),
        );
        let address = serve(router).await;
        let (_dir, state) = state();
        seed_pair(
            &state,
            "openai",
            ["sk-img-1", "sk-img-2"],
            &format!("http://{address}"),
            ["conn-img-1", "conn-img-2"],
        );
        let (status, headers, body) = post_media(
            &state,
            images(),
            "/images/generations",
            IMG_BODY,
            &[],
            false,
        )
        .await;
        assert_eq!(
            (status, body_text(&body)),
            (StatusCode::TOO_MANY_REQUESTS, quota.to_owned())
        );
        assert_eq!(
            headers.get("x-upstream-err").map(|v| v.to_str().unwrap()),
            Some("retry-later")
        );
        assert_eq!((count(&hits, "sk-img-1"), count(&hits, "sk-img-2")), (1, 1));
    }

    // probe_context_rotates_without_persisting_lock
    {
        let (router, hits) = scripted(
            vec![
                (
                    "sk-img-1",
                    429,
                    "application/json",
                    br#"{"error":{"message":"quota exceeded"}}"#.to_vec(),
                ),
                (
                    "sk-img-2",
                    200,
                    "application/json",
                    OK_IMAGE.as_bytes().to_vec(),
                ),
            ],
            None,
        );
        let address = serve(router).await;
        let (_dir, state) = state();
        seed_pair(
            &state,
            "openai",
            ["sk-img-1", "sk-img-2"],
            &format!("http://{address}"),
            ["conn-img-1", "conn-img-2"],
        );
        let (status, _, body) =
            post_media(&state, images(), "/images/generations", IMG_BODY, &[], true).await;
        assert_eq!(
            (status, body_text(&body)),
            (StatusCode::OK, OK_IMAGE.to_owned())
        );
        assert_eq!((count(&hits, "sk-img-1"), count(&hits, "sk-img-2")), (1, 1));
        let (status, ..) = post_media(
            &state,
            images(),
            "/images/generations",
            IMG_BODY,
            &[],
            false,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            (count(&hits, "sk-img-1"), count(&hits, "sk-img-2")),
            (2, 2),
            "follow-up must still try conn-img-1 first"
        );
    }
}

// go: internal/handlers/media/media_forward_rotation_test.go::TestForwardSystemoneRequest_ConnectionRotation
#[tokio::test]
async fn forward_systemone_request_connection_rotation() {
    const OK_SYS: &str = r#"{"model":"gpt-4o","answers":{"q":{"type":"noul","noul":0.5}}}"#;
    const SYS_BODY: &str =
        r#"{"model":"openai/gpt-4o","state":"ok","questions":{"q":{"type":"noul"}}}"#;
    let route = || crate::media::engine_routes();

    // rotates_on_429_and_locks_failed_connection
    {
        let (router, hits) = scripted(
            vec![
                (
                    "sk-sys-1",
                    429,
                    "application/json",
                    br#"{"error":{"message":"rate limit exceeded"}}"#.to_vec(),
                ),
                (
                    "sk-sys-2",
                    200,
                    "application/json",
                    OK_SYS.as_bytes().to_vec(),
                ),
            ],
            None,
        );
        let address = serve(router).await;
        let (_dir, state) = state();
        seed_pair(
            &state,
            "openai",
            ["sk-sys-1", "sk-sys-2"],
            &format!("http://{address}"),
            ["conn-sys-1", "conn-sys-2"],
        );
        let (status, _, body) =
            post_media(&state, route(), "/systemone", SYS_BODY, &[], false).await;
        assert_eq!(
            (status, body_text(&body)),
            (StatusCode::OK, OK_SYS.to_owned())
        );
        assert_eq!((count(&hits, "sk-sys-1"), count(&hits, "sk-sys-2")), (1, 1));
        let (status, _, body) =
            post_media(&state, route(), "/systemone", SYS_BODY, &[], false).await;
        assert_eq!(
            (status, body_text(&body)),
            (StatusCode::OK, OK_SYS.to_owned())
        );
        assert_eq!((count(&hits, "sk-sys-1"), count(&hits, "sk-sys-2")), (1, 2));
    }

    // does_not_rotate_or_lock_on_non_retryable_400
    {
        let client_err = r#"{"error":{"message":"bad state"}}"#;
        let (router, hits) = scripted(
            vec![
                (
                    "sk-sys-1",
                    400,
                    "application/json",
                    client_err.as_bytes().to_vec(),
                ),
                (
                    "sk-sys-2",
                    200,
                    "application/json",
                    OK_SYS.as_bytes().to_vec(),
                ),
            ],
            None,
        );
        let address = serve(router).await;
        let (_dir, state) = state();
        seed_pair(
            &state,
            "openai",
            ["sk-sys-1", "sk-sys-2"],
            &format!("http://{address}"),
            ["conn-sys-1", "conn-sys-2"],
        );
        let (status, _, body) =
            post_media(&state, route(), "/systemone", SYS_BODY, &[], false).await;
        assert_eq!(
            (status, body_text(&body)),
            (StatusCode::BAD_REQUEST, client_err.to_owned())
        );
        assert_eq!((count(&hits, "sk-sys-1"), count(&hits, "sk-sys-2")), (1, 0));
        let (status, ..) = post_media(&state, route(), "/systemone", SYS_BODY, &[], false).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!((count(&hits, "sk-sys-1"), count(&hits, "sk-sys-2")), (2, 0));
    }

    // probe_context_rotates_without_mutating_cooldown_locks
    {
        let (router, hits) = scripted(
            vec![
                (
                    "sk-sys-1",
                    429,
                    "application/json",
                    br#"{"error":{"message":"quota exceeded"}}"#.to_vec(),
                ),
                (
                    "sk-sys-2",
                    200,
                    "application/json",
                    OK_SYS.as_bytes().to_vec(),
                ),
            ],
            None,
        );
        let address = serve(router).await;
        let (_dir, state) = state();
        seed_pair(
            &state,
            "openai",
            ["sk-sys-1", "sk-sys-2"],
            &format!("http://{address}"),
            ["conn-sys-1", "conn-sys-2"],
        );
        let (status, _, body) =
            post_media(&state, route(), "/systemone", SYS_BODY, &[], true).await;
        assert_eq!(status, StatusCode::OK, "{}", body_text(&body));
        assert_eq!((count(&hits, "sk-sys-1"), count(&hits, "sk-sys-2")), (1, 1));
        let (status, _, body) =
            post_media(&state, route(), "/systemone", SYS_BODY, &[], false).await;
        assert_eq!(status, StatusCode::OK, "{}", body_text(&body));
        assert_eq!((count(&hits, "sk-sys-1"), count(&hits, "sk-sys-2")), (2, 2));
    }
}
