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

/// A provider the user added, of either type, is called at the address saved on its connection.
#[tokio::test]
async fn embeddings_reach_a_custom_provider() {
    for (kind, model) in [("custom-embedding", "mine/embed-1"), ("openai-compatible", "mine/embed-1")] {
        let (router, hits) = scripted(vec![("sk-mine", 200, JSON, OK_PAYLOAD.as_bytes().to_vec())], None);
        let base = format!("http://{}/v1", serve(router).await);
        let (_dir, state) = crate::media::test_support::state();
        let node = format!("{kind}-1");
        let data = serde_json::json!({"prefix": "mine", "baseUrl": base});
        state.repo.create_provider_node(&node, Some(kind), Some("Mine"), data.as_object().unwrap()).unwrap();
        let data = serde_json::json!({"apiKey": "sk-mine", "providerSpecificData": data});
        crate::media::test_support::seed_connection(&state, "mine-1", &node, "apikey", 1, data);
        let body = format!(r#"{{"model":"{model}","input":"hello"}}"#);
        let (status, _, body) = post_media(&state, crate::media::engine_routes(), "/embeddings", &body, &[], false).await;
        assert_eq!((status, body_text(&body)), (StatusCode::OK, OK_PAYLOAD.to_owned()), "{kind}");
        assert_eq!(count(&hits, "sk-mine"), 1, "{kind}");
    }
}

#[test]
fn a_custom_base_url_keeps_its_path() {
    use crate::media::embeddings::custom_node_url as url;
    assert_eq!(url("http://a.test"), "http://a.test/v1/embeddings");
    assert_eq!(url("http://a.test/openai/v4/"), "http://a.test/openai/v4/embeddings");
    assert_eq!(url("http://a.test/v1/chat/completions"), "http://a.test/v1/embeddings");
    assert_eq!(url("http://a.test/v1/embeddings"), "http://a.test/v1/embeddings");
}
