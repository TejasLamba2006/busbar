use busbar_providers::azure_deployment::{azure_deployment_owns_model, get_azure_deployment_pool};
use serde_json::json;

// go: internal/providers/azure_deployment_test.go::TestGetAzureDeploymentPool
#[test]
fn go_get_azure_deployment_pool() {
    let data = json!({
        "deploymentMode": "pool",
        "enabledModels": ["assistant-a", "  ", "assistant-b", 42]
    });
    assert_eq!(
        get_azure_deployment_pool(Some(&data)),
        Some(vec!["assistant-a".into(), "assistant-b".into()])
    );
    assert_eq!(
        get_azure_deployment_pool(Some(&json!({"deploymentMode":"fixed"}))),
        None
    );
    assert_eq!(get_azure_deployment_pool(None), None);
    assert!(azure_deployment_owns_model(
        Some(&json!({"deployment":"gpt-4"})),
        "gpt-4"
    ));
    assert!(!azure_deployment_owns_model(
        Some(&json!({"deployment":"gpt-4"})),
        "other"
    ));
}
