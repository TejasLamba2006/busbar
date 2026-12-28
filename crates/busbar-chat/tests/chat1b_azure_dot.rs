mod common;

use common::{call, chat, fixture, spawn_mock};
use serde_json::json;

static ENV: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

// go: internal/handlers/chat/azure_model_path_test.go::TestForwardAzureRequest_RefusesDotDeployment
#[tokio::test]
async fn azure_refuses_dot_deployment_before_upstream_request() {
    let _guard = ENV.lock().await;
    unsafe { std::env::remove_var("AZURE_DEPLOYMENT") }
    let upstream = spawn_mock(|_, _| common::Reply::ok("unexpected")).await;
    let f = fixture();
    for (index, deployment, model) in [
        (0, Some("."), "gpt-4"),
        (1, Some(".."), "gpt-4"),
        (2, None, "."),
    ] {
        let id = format!("azure-{index}");
        f.insert_conn(
            "azure",
            &id,
            1,
            &json!({
                "apiKey":"sk-azure",
                "baseUrl":upstream.url,
                "providerSpecificData":{"deployment":deployment}
            })
            .to_string(),
        );

        let (status, _, body) = call(
            &f.app(),
            "/chat/completions",
            &chat(&format!("azure/{model}")),
        )
        .await;
        assert_eq!(status, 422, "invalid deployment: {body}");
        assert!(
            body.contains("model must not be empty"),
            "refusal body: {body}"
        );
        assert_eq!(upstream.hits(), 0, "invalid deployment reached upstream");
    }
}
