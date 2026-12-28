mod common;

use axum::http::StatusCode;
use common::{Reply, call, chat, fixture, spawn_mock};
use serde_json::json;

fn obj(value: serde_json::Value) -> busbar_db::repo::Obj {
    value.as_object().cloned().expect("object")
}

fn claude_request(model: &str) -> serde_json::Value {
    json!({"model":model,"max_tokens":50,"messages":[{"role":"user","content":"hi"}]})
}

// go: internal/handlers/chat/combo_availability_test.go::TestComboAvailability_MessagesAndFusionAndCustomNodes
#[tokio::test]
async fn messages_fusion_and_custom_nodes_skip_disabled_seats() {
    let disabled = spawn_mock(|_, _| Reply::json(500, "unexpected disabled node hit")).await;
    let enabled = spawn_mock(|_, _| Reply::ok("from-enabled-node")).await;
    let claude = spawn_mock(|_, _| Reply::json(200, r#"{"id":"msg_1","type":"message","role":"assistant","model":"claude-sonnet-4-5","content":[{"type":"text","text":"claude-ok"}],"stop_reason":"end_turn","usage":{"input_tokens":5,"output_tokens":3}}"#)).await;
    let f = fixture();
    f.exec("DELETE FROM providerConnections", vec![]);
    for (id, prefix, url) in [
        ("openai-compatible-node-a", "nodea", &disabled.url),
        ("openai-compatible-node-b", "nodeb", &enabled.url),
    ] {
        f.repo
            .create_provider_node(
                id,
                Some("openai-compatible"),
                Some(id),
                &obj(json!({"prefix":prefix,"apiType":"openai-compatible","baseUrl":url})),
            )
            .expect("node");
        f.upstream_conn(id, &format!("conn-{id}"), 0, url);
    }
    f.upstream_conn("anthropic-compatible-acme", "conn-anth", 0, &claude.url);
    f.repo
        .set_kv(
            "disabledModels",
            "openai-compatible-node-a",
            r#"["shared-model"]"#,
        )
        .expect("disable node seat");
    f.combo(
        "messages-node-combo",
        &[
            "nodea/shared-model",
            "anthropic-compatible-acme/claude-sonnet-4-5",
        ],
        "fallback",
    );
    let (status, _, body) = call(
        &f.app(),
        "/messages",
        &claude_request("messages-node-combo"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("claude-ok"), "{body}");
    assert_eq!(disabled.hits(), 0);
    assert_eq!(claude.hits(), 1);

    f.combo(
        "fusion-node-combo",
        &["nodea/shared-model", "nodeb/shared-model"],
        "fusion",
    );
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("fusion-node-combo")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(disabled.hits(), 0);
    assert_eq!(enabled.hits(), 1);
}

// go: internal/handlers/chat/combo_availability_test.go::TestComboAvailability_VendorQualifiedNodeSeatServedNotSilentlyDropped
#[tokio::test]
async fn vendor_qualified_disabled_node_seat_remains_routable() {
    let node = spawn_mock(|_, _| Reply::ok("from-node")).await;
    let f = fixture();
    f.repo
        .create_provider_node(
            "openai-compatible-node-mart",
            Some("openai-compatible"),
            Some("martllm"),
            &obj(json!({"prefix":"martllm","apiType":"openai-compatible","baseUrl":node.url})),
        )
        .expect("node");
    f.upstream_conn("openai-compatible-node-mart", "conn-mart", 0, &node.url);
    f.repo
        .set_kv(
            "disabledModels",
            "openai-compatible-node-mart",
            r#"["deepseek/deepseek-v4.1-flash-1017"]"#,
        )
        .expect("disabled model");
    let seat = "martllm/deepseek/deepseek-v4.1-flash-1017";
    f.combo("vendor-seat", &[seat], "fallback");

    for model in [
        seat,
        "vendor-seat",
        "openai-compatible-node-mart/deepseek/deepseek-v4.1-flash-1017",
    ] {
        let (status, _, body) = call(&f.app(), "/chat/completions", &chat(model)).await;
        assert_eq!(status, StatusCode::OK, "model={model}: {body}");
    }
    assert_eq!(node.hits(), 3);
}

// go: internal/handlers/chat/combo_availability_test.go::TestComboAvailability_AllDisabledFallsBackOrReturns503Safely
#[tokio::test]
async fn all_disabled_combo_uses_configured_fallback_or_returns_503() {
    let fallback = spawn_mock(|_, _| Reply::ok("from-fallback-combo")).await;
    let f = fixture();
    f.upstream_conn("openai", "conn-oai", 0, "http://127.0.0.1:1");
    f.exec(
        "UPDATE providerConnections SET isActive=0 WHERE id='conn-oai'",
        vec![],
    );
    f.upstream_conn("deepseek", "conn-ds", 0, &fallback.url);
    f.combo("primary-off", &["openai/gpt-4o"], "fallback");
    f.combo("fb-combo", &["deepseek/deepseek-chat"], "fallback");
    f.raw_settings(r#"{"comboStrategies":{"primary-off":{"strategy":"fallback","fallbackCombos":["fb-combo"]}}}"#);

    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("primary-off")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("from-fallback-combo"), "{body}");
    assert_eq!(fallback.hits(), 1);

    let no_fallback = fixture();
    no_fallback.upstream_conn("openai", "conn-off", 0, "http://127.0.0.1:1");
    no_fallback.exec(
        "UPDATE providerConnections SET isActive=0 WHERE id='conn-off'",
        vec![],
    );
    no_fallback.combo("standalone-off", &["openai/gpt-4o"], "fallback");
    let (status, _, body) = call(
        &no_fallback.app(),
        "/chat/completions",
        &chat("standalone-off"),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
}
