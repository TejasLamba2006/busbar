//! Go `nvidia_degraded_cooldown_test.go`: NIM answers 400 "degraded" for one unhealthy model cluster.

use busbar_chat::connections::SelectCtx;
use busbar_db::repo::connection_cooldown_until;
use serde_json::json;

use crate::common::{Reply, call, chat, fixture, spawn_mock};

const MODEL: &str = "nvidia/nemotron-3-ultra-550b-a55b";

fn nvidia_conn(f: &crate::common::Fixture, id: &str, url: &str) {
    let data = json!({"apiKey": "nvapi-test", "baseUrl": url, "allowPrivateNetworking": true});
    f.insert_conn("nvidia", id, 1, &data.to_string());
}

// go: internal/handlers/chat/nvidia_degraded_cooldown_test.go::TestNVIDIModelScopedDegradedDoesNotLockAPIKey
#[tokio::test]
async fn a_degraded_model_locks_the_model_not_the_api_key() {
    let up = spawn_mock(|_, _| {
        Reply::json(
            400,
            r#"{"error":{"message":"DEGRADED function cannot be invoked","type":"invalid_request_error"}}"#,
        )
    })
    .await;
    let f = fixture();
    nvidia_conn(&f, "conn-nv-deg", &up.url);
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat(&format!("nvidia/{MODEL}"))).await;
    assert!(status.is_client_error() || status.is_server_error(), "{status}: {body}");

    assert!(
        f.repo.is_connection_model_locked("conn-nv-deg", MODEL).expect("lock check"),
        "the degraded model must be locked"
    );
    let data = f.connection_data("conn-nv-deg");
    assert!(
        connection_cooldown_until(&data).is_none(),
        "the account-scoped cooldown must not be set: the API key still serves other models: {data}"
    );
    let sibling = f
        .state
        .get_best_connection("nvidia", "", &[], "meta/llama-3.3-70b-instruct", &SelectCtx::default())
        .map(|selected| selected.conn.id);
    assert_eq!(sibling.as_deref().ok(), Some("conn-nv-deg"), "{sibling:?}");
}

// The combo half of the Go file calls `comboLockRetryable` directly, which a 400 never reaches over
// HTTP (a 400 is request-scoped to a combo); it is ported in `service_ports_schatc.rs`.
