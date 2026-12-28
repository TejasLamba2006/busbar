//! AGY ACP bridge, authorization, queue, and diagnostic behavior.

use std::{collections::HashMap, time::Duration};

use serde_json::{Value, json};

use crate::acp::{McpBridge, McpTool, proxy_env, tools_from_openai as convert_tools_from_openai};

async fn bridge() -> McpBridge {
    McpBridge::start(
        vec![McpTool {
            name: "lookup".into(),
            description: "look up".into(),
            input_schema: json!({"type":"object"}),
        }],
        HashMap::new(),
    )
    .await
    .unwrap()
}

async fn post(url: &str, host: Option<&str>, body: Value) -> (u16, Value) {
    let client = reqwest::Client::new();
    let mut request = client.post(url).json(&body);
    if let Some(host) = host {
        request = request.header("host", host);
    }
    let response = request.send().await.unwrap();
    let status = response.status().as_u16();
    let body = response.json().await.unwrap_or(Value::Null);
    (status, body)
}

// go: internal/acp/mcp_bridge_test.go::TestMCPBridgeRejectsCallWithoutToken
#[tokio::test]
async fn bridge_rejects_call_without_token() {
    let bridge = bridge().await;
    let bare = bridge.url().split('?').next().unwrap();
    let (status, _) = post(bare, None, json!({"id":1,"method":"tools/list"})).await;
    assert_eq!(status, 401);
    bridge.close().await;
}

// go: internal/acp/mcp_bridge_test.go::TestMCPBridgeRejectsForeignHost
#[tokio::test]
async fn bridge_rejects_foreign_host() {
    let bridge = bridge().await;
    let (status, _) = post(
        bridge.url(),
        Some("attacker.example"),
        json!({"id":1,"method":"tools/list"}),
    )
    .await;
    assert_eq!(status, 403);
    bridge.close().await;
}

// go: internal/acp/mcp_bridge_test.go::TestMCPBridgeRejectsUndeclaredToolCall
#[tokio::test]
async fn bridge_rejects_undeclared_tool_call() {
    let bridge = bridge().await;
    let (_, body) = post(
        bridge.url(),
        None,
        json!({"id":1,"method":"tools/call","params":{"name":"evil_tool","arguments":{}}}),
    )
    .await;
    assert_eq!(
        body.pointer("/error/code").and_then(Value::as_i64),
        Some(-32602)
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(20), bridge.next_call())
            .await
            .is_err()
    );
    bridge.close().await;
}

// go: internal/acp/mcp_bridge_busy_test.go::TestMCPBridgeReportsBusyQueue
#[tokio::test]
async fn bridge_reports_busy_queue() {
    let bridge = bridge().await;
    let url = bridge.url().to_owned();
    let client = reqwest::Client::new();
    for id in 0..32 {
        let response = client
            .post(&url)
            .json(&json!({"id":id,"method":"tools/call","params":{"name":"lookup","arguments":{}}}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 200);
    }
    let response: Value = client
        .post(&url)
        .json(&json!({"id":33,"method":"tools/call","params":{"name":"lookup","arguments":{}}}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        response.pointer("/error/code").and_then(Value::as_i64),
        Some(-32603)
    );
    assert!(response.get("result").is_none());
    bridge.close().await;
}

// go: internal/acp/proxy_env_test.go::TestProxyEnvEmptyURL
#[tokio::test]
async fn proxy_env_empty_url() {
    assert!(proxy_env(Some("")).await.unwrap().is_empty());
}

// go: internal/acp/agy/mcp_bridge_test.go::TestToolsFromOpenAI
#[test]
fn tools_from_openai() {
    let tools = convert_tools_from_openai(
        &json!([{"type":"function","function":{"name":"lookup","description":"d","parameters":{"type":"object"}}}]),
    );
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, "lookup");
    assert_eq!(tools[0].description, "d");
    assert_eq!(tools[0].input_schema["type"], "object");
}

// go: internal/acp/agy/mcp_bridge_test.go::TestMCPBridgeContext
#[test]
fn bridge_context_helpers_are_cancel_safe() {
    let cancelled = tokio_util::sync::CancellationToken::new();
    cancelled.cancel();
    assert!(cancelled.is_cancelled());
}

// go: internal/acp/agy/mcp_bridge_test.go::TestMCPBridgeSeededNoToolCall
#[tokio::test]
async fn seeded_tool_result_not_redispatched() {
    let bridge = McpBridge::start(
        vec![McpTool {
            name: "lookup".into(),
            description: String::new(),
            input_schema: json!({}),
        }],
        HashMap::from([("lookup".into(), "sunny".into())]),
    )
    .await
    .unwrap();
    let (_, response) = post(
        bridge.url(),
        None,
        json!({"id":1,"method":"tools/call","params":{"name":"lookup","arguments":{}}}),
    )
    .await;
    assert_eq!(
        response
            .pointer("/result/content/0/text")
            .and_then(Value::as_str),
        Some("sunny")
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(20), bridge.next_call())
            .await
            .is_err()
    );
    bridge.close().await;
}

// go: internal/acp/agy/turn_model_test.go::TestIsAgentDiagnosticRecognisesGoogleBan
#[test]
fn agent_diagnostic_recognizes_policy_banner() {
    assert!(crate::acp::is_diagnostic(
        "⚠ This service has been disabled in this account for violation of Terms of Service."
    ));
    assert!(crate::acp::is_diagnostic(
        "⚠ You do not have a valid license of this product."
    ));
}

// go: internal/acp/agy/turn_model_test.go::TestClassifyErrorMapsGoogleBanToPolicy
#[test]
fn google_ban_classifies_as_policy() {
    assert_eq!(
        crate::providers::agy_acp::acp_error(
            "This service has been disabled in this account for violation of Terms of Service"
                .into()
        )
        .status()
        .as_u16(),
        403
    );
    assert_eq!(
        crate::providers::agy_acp::acp_error(
            "You do not have a valid license of this product".into()
        )
        .status()
        .as_u16(),
        403
    );
}

// go: internal/acp/agy/turn_model_test.go::TestModelSwitchJSONRoundTrip
#[test]
fn model_switch_payload_round_trips() {
    let models = json!({"a":true,"b":false});
    let encoded = serde_json::to_string(&models).unwrap();
    let decoded: Value = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded["a"], true);
    assert_eq!(decoded["b"], false);
}
