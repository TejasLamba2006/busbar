//! Go `embeddings_test.go::TestHandleEmbeddings_ConnectionRotation`: account rotation, locks,
//! pinning and probe mode of the generic embeddings lane.

use axum::http::StatusCode;

use super::rotation::{body_text, count, post_media, scripted, seed_pair};
use crate::media::test_support::serve;

const OK_PAYLOAD: &str = r#"{"object":"list","data":[{"object":"embedding","index":0,"embedding":[0.42]}]}"#;
const BODY: &str = r#"{"model":"openai/text-embedding-ada-002","input":"hello"}"#;
const JSON: &str = "application/json";

async fn post(state: &crate::ApiState, headers: &[(&str, &str)], probe: bool) -> (StatusCode, String) {
    let (status, _, body) = post_media(state, crate::media::engine_routes(), "/embeddings", BODY, headers, probe).await;
    (status, body_text(&body))
}

// go: internal/handlers/media/embeddings_test.go::TestHandleEmbeddings_ConnectionRotation
#[tokio::test]
async fn embeddings_connection_rotation_matches_go_subtests() {
    let ids = ["conn-emb-1", "conn-emb-2"];
    let keys = ["sk-emb-1", "sk-emb-2"];
    let ok = || OK_PAYLOAD.as_bytes().to_vec();

    // rotates_on_429_and_locks_failed_connection, and rotates_on_401_invalid_key
    for (name, status, message) in [
        ("429", 429, r#"{"error":{"message":"rate limit exceeded"}}"#),
        ("401", 401, r#"{"error":{"message":"invalid api key"}}"#),
    ] {
        let (router, hits) = scripted(
            vec![(keys[0], status, JSON, message.as_bytes().to_vec()), (keys[1], 200, JSON, ok())],
            None,
        );
        let base = format!("http://{}", serve(router).await);
        let (_dir, state) = crate::media::test_support::state();
        seed_pair(&state, "openai", keys, &base, ids);
        assert_eq!(post(&state, &[], false).await, (StatusCode::OK, OK_PAYLOAD.to_owned()), "{name}");
        assert_eq!((count(&hits, keys[0]), count(&hits, keys[1])), (1, 1), "{name}");
        // The cooled first account is skipped on the follow-up request.
        assert_eq!(post(&state, &[], false).await.0, StatusCode::OK, "{name}");
        assert_eq!((count(&hits, keys[0]), count(&hits, keys[1])), (1, 2), "{name}");
    }

    // does_not_rotate_or_lock_on_non_retryable_400
    let client_error = r#"{"error":{"message":"invalid input"}}"#;
    let (router, hits) = scripted(
        vec![(keys[0], 400, JSON, client_error.as_bytes().to_vec()), (keys[1], 200, JSON, ok())],
        None,
    );
    let base = format!("http://{}", serve(router).await);
    let (_dir, state) = crate::media::test_support::state();
    seed_pair(&state, "openai", keys, &base, ids);
    assert_eq!(post(&state, &[], false).await, (StatusCode::BAD_REQUEST, client_error.to_owned()));
    assert_eq!((count(&hits, keys[0]), count(&hits, keys[1])), (1, 0));
    assert_eq!(post(&state, &[], false).await.0, StatusCode::BAD_REQUEST);
    assert_eq!((count(&hits, keys[0]), count(&hits, keys[1])), (2, 0));

    // respects_pinned_x_connection_id_header
    let (router, hits) = scripted(
        vec![
            (keys[0], 429, JSON, br#"{"error":{"message":"rate limited"}}"#.to_vec()),
            (keys[1], 200, JSON, ok()),
        ],
        None,
    );
    let base = format!("http://{}", serve(router).await);
    let (_dir, state) = crate::media::test_support::state();
    seed_pair(&state, "openai", keys, &base, ids);
    let (status, body) = post(&state, &[("x-connection-id", ids[0])], false).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!((count(&hits, keys[0]), count(&hits, keys[1])), (1, 0));

    // returns_last_upstream_error_when_all_connections_exhausted
    let quota = r#"{"error":{"message":"quota exceeded"}}"#;
    let (router, hits) = scripted(
        vec![(keys[0], 429, JSON, quota.as_bytes().to_vec()), (keys[1], 429, JSON, quota.as_bytes().to_vec())],
        None,
    );
    let base = format!("http://{}", serve(router).await);
    let (_dir, state) = crate::media::test_support::state();
    seed_pair(&state, "openai", keys, &base, ids);
    assert_eq!(post(&state, &[], false).await, (StatusCode::TOO_MANY_REQUESTS, quota.to_owned()));
    assert_eq!((count(&hits, keys[0]), count(&hits, keys[1])), (1, 1));

    // probe_context_rotates_without_persisting_lock
    let (router, hits) = scripted(
        vec![(keys[0], 429, JSON, quota.as_bytes().to_vec()), (keys[1], 200, JSON, ok())],
        None,
    );
    let base = format!("http://{}", serve(router).await);
    let (_dir, state) = crate::media::test_support::state();
    seed_pair(&state, "openai", keys, &base, ids);
    assert_eq!(post(&state, &[], true).await, (StatusCode::OK, OK_PAYLOAD.to_owned()));
    assert_eq!((count(&hits, keys[0]), count(&hits, keys[1])), (1, 1));
    // A follow-up request still tries the first account first.
    assert_eq!(post(&state, &[], false).await.0, StatusCode::OK);
    assert_eq!((count(&hits, keys[0]), count(&hits, keys[1])), (2, 2));
}
