#[path = "it/common.rs"]
mod common;

use common::Env;
use serde_json::json;

// go: internal/integration/modelhealth_operator_test.go::TestDisabledModelsWriteReachesModelHealthAudit
#[tokio::test]
async fn disabled_models_write_reaches_model_health_audit() {
    let env = Env::new();
    env.add_node(
        "node-vsllm",
        "openai-compatible",
        "VSLLM",
        json!({"prefix":"vsllm","apiType":"openai-compatible"}),
    );
    env.repo
        .set_kv(
            "customModels",
            "node-vsllm|m1|llm",
            r#"{"providerAlias":"node-vsllm","id":"m1","type":"llm"}"#,
        )
        .expect("seed custom model");
    env.repo
        .set_kv(
            "modelHealth.failures",
            "node-vsllm/m1",
            r#"{"count":3,"disabledByScheduler":true,"everProbed":true}"#,
        )
        .expect("seed scheduler failure state");
    env.repo
        .set_kv("disabledModels", "node-vsllm", "[\"m1\"]")
        .expect("seed disabled model");

    let response = env
        .put("/api/models/disabled/node-vsllm", &json!({"models": []}))
        .await;
    response.assert_status(200);
    let audit = env.get("/api/models/health").await;
    audit.assert_status(200);
    let audit_body = audit.json();
    let entries = audit_body["audit"].as_array().expect("audit entries");
    assert!(
        entries
            .iter()
            .any(|entry| {
            entry["model"] == "m1"
                && entry["action"] == "enabled"
                && entry["actor"] == "operator"
        }),
        "operator decision missing from audit: {}",
        audit.trunc()
    );
}
