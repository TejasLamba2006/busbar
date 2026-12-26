#[path = "it/common.rs"]
mod common;

use common::{Env, Reply, chat_body};
use serde_json::{Value, json};

const FREE_TIER_REFUSAL: &str = r#"{"error":{"type":"FreeTierError","message":"free tier can only be used from within OpenCode"}}"#;

/// Go `inferenceChatStream`: a minimal complete SSE completion.
const INFERENCE_CHAT_STREAM: &str = concat!(
    "data: {\"id\":\"chatcmpl-zen\",\"object\":\"chat.completion.chunk\",\"model\":\"deepseek-v4-flash-free\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\"},\"finish_reason\":null}]}\n\n",
    "data: {\"id\":\"chatcmpl-zen\",\"object\":\"chat.completion.chunk\",\"model\":\"deepseek-v4-flash-free\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"free-tier-200\"},\"finish_reason\":null}]}\n\n",
    "data: {\"id\":\"chatcmpl-zen\",\"object\":\"chat.completion.chunk\",\"model\":\"deepseek-v4-flash-free\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2,\"total_tokens\":5}}\n\n",
    "data: [DONE]\n\n",
);

fn tool_name(tool: &Value) -> &str {
    tool.pointer("/function/name")
        .or_else(|| tool.get("name"))
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// Go `inferenceGate.status`: the first rule a request breaks, as `(status, reason)`.
fn inference_gate(header: impl Fn(&str) -> String, body: &Value) -> Result<(), (u16, String)> {
    let ua = header("user-agent");
    let parts: Vec<&str> = ua.split('/').collect();
    let major = parts.get(2).and_then(|part| part.split('.').next()).unwrap_or("");
    if !(parts.len() == 4 && parts[0] == "opencode" && (major == "2" || major.parse::<u32>().is_ok_and(|major| major >= 3))) {
        return Err((403, format!("User-Agent {ua} is not the OpenCode 2.x CLI shape")));
    }
    let session = header("x-opencode-session");
    if session.is_empty() {
        return Err((403, "x-opencode-session missing".into()));
    }
    for mirror in ["x-opencode-session-id", "x-session-affinity", "x-session-id"] {
        if header(mirror) != session {
            return Err((403, format!("{mirror} must carry the x-opencode-session value")));
        }
    }
    if !header("x-opencode-request").is_empty() {
        return Err((403, "x-opencode-request must not be sent on the inference gate".into()));
    }
    if header("authorization") != "Bearer public" {
        return Err((403, "Authorization must be the keyless Bearer public credential".into()));
    }
    if body["stream"] != true {
        return Err((403, "the gate rejects non-streaming free requests".into()));
    }
    let tools = body["tools"].as_array().map_or(&[][..], Vec::as_slice);
    if tools.is_empty() {
        return Err((403, "no tools declared".into()));
    }
    let mut seen = std::collections::HashSet::new();
    for tool in tools {
        let name = tool_name(tool);
        if !name.is_empty() && !seen.insert(name) {
            return Err((500, format!("duplicate tool name {name}")));
        }
    }
    let Some(read) = tools.iter().find(|tool| tool_name(tool) == "read") else {
        return Err((403, r#"no tool named exactly "read""#.into()));
    };
    let definition = read.get("function").unwrap_or(read);
    let description = definition["description"].as_str().unwrap_or_default();
    if !description.starts_with("Read the contents of a file or directory.") {
        return Err((403, format!("read description is not the verbatim CLI 2.x text: {description}")));
    }
    if read.get("name").is_some() && read["strict"] != false {
        return Err((403, "flat read tool must carry strict:false".into()));
    }
    if definition.pointer("/parameters/properties/path").is_none() {
        return Err((403, "read parameters must require path".into()));
    }
    Ok(())
}

async fn free_gate(
    env: &Env,
    gate: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
) -> common::Upstream {
    env.upstream(move |request| match inference_gate(|name| request.header(name), &request.json()) {
        Ok(()) => Reply::sse(INFERENCE_CHAT_STREAM),
        Err((status, reason)) => {
            gate.lock().expect("gate refusals").push(reason);
            Reply::json(status, FREE_TIER_REFUSAL)
        }
    })
    .await
}

fn claude_code_toolset() -> Value {
    json!([
        {"type":"function","function":{"name":"Bash","parameters":{"type":"object"}}},
        {"type":"function","function":{"name":"Read","parameters":{"type":"object"}}},
        {"type":"function","function":{"name":"Edit","parameters":{"type":"object"}}},
    ])
}

// go: internal/integration/opencode_zen_gate_simulation_test.go::TestInferenceGate_RawBodyIsRefused
#[test]
fn inference_gate_raw_body_is_refused() {
    let mut raw = chat_body("ocz/deepseek-v4-flash-free", true);
    raw["tools"] = claude_code_toolset();
    // A plausible but non-compliant client: v1 UA, no session mirrors.
    let status = inference_gate(
        |name| if name == "user-agent" { "opencode/1.18.31".into() } else { String::new() },
        &raw,
    );
    assert_eq!(status.map_err(|(status, _)| status), Err(403));
    // The same body with compliant headers still fails on the tool contract.
    let session = "ses_000000000000AAAAAAAAAAAAAA";
    let status = inference_gate(
        |name| match name {
            "user-agent" => "opencode/latest/2.0.29/cli".into(),
            "authorization" => "Bearer public".into(),
            "x-opencode-session" | "x-opencode-session-id" | "x-session-affinity"
            | "x-session-id" => session.into(),
            _ => String::new(),
        },
        &raw,
    );
    assert_eq!(status.map_err(|(status, _)| status), Err(403));
}

// go: internal/integration/opencode_zen_gate_simulation_test.go::TestInferenceGate_ShapedHarnessBodyAnswers200
#[tokio::test]
async fn inference_gate_shaped_harness_body_answers_200() {
    let env = Env::new();
    let refusals = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let upstream = free_gate(&env, refusals.clone()).await;
    env.add_zen_connection_at(&format!("{}/inference/v1/chat/completions", upstream.url));
    let mut body = chat_body("ocz/deepseek-v4-flash-free", true);
    body["tools"] = claude_code_toolset();
    let response = env.post("/v1/chat/completions", &body).await;
    assert_eq!(
        response.status,
        200,
        "refusals={:?} body={}",
        refusals.lock().unwrap(),
        response.trunc()
    );
    assert!(response.text().contains("free-tier-200"));
    assert!(refusals.lock().expect("refusal record").is_empty());
    let sent = upstream.last();
    assert_eq!(sent.path, "/inference/openai/v1/chat/completions");
    let sent_body = sent.json();
    let names: Vec<&str> = sent_body["tools"]
        .as_array()
        .map(|tools| tools.iter().map(tool_name).collect())
        .unwrap_or_default();
    assert!(
        names.contains(&"read") && names.contains(&"shell"),
        "shaped body must declare the exact read and shell tools, got {names:?}"
    );
}

// go: internal/integration/opencode_zen_gate_simulation_test.go::TestInferenceGate_ToolLessBodyAnswers200
#[tokio::test]
async fn inference_gate_tool_less_body_answers_200() {
    let env = Env::new();
    let refusals = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let upstream = free_gate(&env, refusals.clone()).await;
    env.add_zen_connection_at(&format!("{}/inference/v1/chat/completions", upstream.url));
    let response = env
        .post(
            "/v1/chat/completions",
            &chat_body("ocz/deepseek-v4-flash-free", true),
        )
        .await;
    assert_eq!(
        response.status,
        200,
        "refusals={:?} body={}",
        refusals.lock().unwrap(),
        response.trunc()
    );
    assert!(
        !refusals
            .lock()
            .expect("refusal record")
            .iter()
            .any(|refusal| refusal.contains("tools missing"))
    );
}

// go: internal/integration/opencode_zen_gate_simulation_test.go::TestInferenceGate_ContractIsEnforced
#[test]
fn inference_gate_contract_is_enforced() {
    let session = "ses_000000000000AAAAAAAAAAAAAA";
    let status = inference_gate(
        |name| match name {
            "user-agent" => "opencode/latest/2.0.29/cli".into(),
            "authorization" => "Bearer sk-user-key".into(),
            "x-opencode-session" | "x-opencode-session-id" | "x-session-affinity"
            | "x-session-id" => session.into(),
            _ => String::new(),
        },
        &chat_body("ocz/deepseek-v4-flash-free", true),
    );
    assert_eq!(status.map_err(|(status, _)| status), Err(403));
}
