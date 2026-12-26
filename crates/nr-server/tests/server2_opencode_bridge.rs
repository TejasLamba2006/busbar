#[path = "it/common.rs"]
mod common;

use common::{Env, Reply};
use serde_json::json;

const CALL_ARGS: &str = r#"{"code":"CALL_TOOL web_search {\"query\":\"new free AI model tier\"}"}"#;

fn tool_call_stream() -> String {
    let arguments = serde_json::to_string(CALL_ARGS).expect("encode tool arguments");
    format!(
        "data: {{\"id\":\"gen-repro\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"hy4-flash-free\",\"choices\":[{{\"index\":0,\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":\"call-1\",\"type\":\"function\",\"function\":{{\"name\":\"execute\",\"arguments\":{arguments}}}}}]}}}}]}}\n\ndata: {{\"id\":\"gen-repro\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"hy4-flash-free\",\"choices\":[{{\"index\":0,\"finish_reason\":\"tool_calls\",\"delta\":{{\"role\":\"assistant\",\"content\":\"\"}}}}]}}\n"
    ) + "data: [DONE]\n\n"
}

fn events(body: &str) -> Vec<String> {
    body.split("\n\n")
        .filter_map(|event| {
            let data = event
                .lines()
                .filter_map(|line| line.strip_prefix("data:"))
                .map(str::trim)
                .collect::<Vec<_>>();
            (!data.is_empty()).then(|| data.join("\n"))
        })
        .collect()
}

// go: internal/integration/opencode_bridge_done_boundary_test.go::TestOpenCodeBridgeDoneBoundary_StrictClientParsesStream
#[tokio::test]
async fn opencode_bridge_done_boundary_strict_client_parses_stream() {
    let env = Env::new();
    let upstream_body = tool_call_stream();
    let upstream = env.upstream(move |_| Reply::sse(&upstream_body)).await;
    env.add_connection_data(
        "conn-bridge-done",
        "opencode",
        "OpenCode",
        json!({"apiKey":"public","baseUrl":format!("{}/inference/v1/chat/completions", upstream.url)}),
    );
    let response = env
        .post(
            "/v1/chat/completions",
            &json!({
                "model":"oc/hy4-flash-free",
                "stream":true,
                "messages":[{"role":"user","content":"Search for new free AI model tiers."}],
                "tools":[{"type":"function","function":{"name":"web_search","description":"Search the web","parameters":{"type":"object","properties":{"query":{"type":"string"}},"required":["query"]}}}]
            }),
        )
        .await;
    response.assert_status(200);
    let parsed = events(&response.text());
    assert!(!parsed.is_empty(), "client received no SSE events");
    let mut call_seen = false;
    let mut finish_seen = false;
    let mut done_seen = false;
    for payload in parsed {
        if payload == "[DONE]" {
            done_seen = true;
            continue;
        }
        let event: serde_json::Value = serde_json::from_str(&payload)
            .unwrap_or_else(|error| panic!("invalid standalone event ({error}): {payload:?}"));
        for choice in event["choices"].as_array().into_iter().flatten() {
            finish_seen |= choice["finish_reason"] == "tool_calls";
            for tool in choice["delta"]["tool_calls"]
                .as_array()
                .into_iter()
                .flatten()
            {
                let name = tool["function"]["name"].as_str().unwrap_or_default();
                assert_ne!(name, "execute", "execute tool leaked to client");
                if name == "web_search" {
                    call_seen = true;
                    assert!(
                        tool["function"]["arguments"]
                            .as_str()
                            .unwrap_or_default()
                            .contains("new free AI model tier")
                    );
                }
            }
        }
    }
    assert!(call_seen, "rewritten tool call missing");
    assert!(finish_seen, "terminal tool_calls event missing");
    assert!(done_seen, "[DONE] event missing");
}
