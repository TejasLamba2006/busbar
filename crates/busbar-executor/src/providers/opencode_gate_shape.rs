//! v2 free-tier gate shaping for the keyless lanes (Go `opencode_gate_shape.go`).

use std::collections::{BTreeMap, HashSet};

use busbar_translator::gemini::opencode as wire;
use serde_json::Value;

/// Go `shapeOpenCodeFreeBody`.
///
/// The two request kinds need different shapes and the gate treats them differently: an agent
/// turn needs the CLI's tool declarations and the caller's tools described as prompt text; a
/// title-generation request is one system instruction plus user text, which the gate accepts
/// tool-less and refuses once agent declarations are attached. `flat` is true for Responses
/// bodies. The returned rename map is empty for a title request: no tool is renamed.
pub(crate) fn shape_free_body(
    body: &[u8],
    flat: bool,
    clean_model: &str,
) -> (Vec<u8>, BTreeMap<String, String>) {
    if wire::is_opencode_title_request(body) {
        return (
            wire::shape_opencode_title_request(body, flat),
            BTreeMap::new(),
        );
    }
    // forceAuto follows the model's declared capability, never a name list: a model that rejects
    // forced pins (forcedToolChoice:false, or the operator's override) gets its choice rewritten
    // to "auto".
    let caps = busbar_providers::caps::get_capabilities_for_model("opencode", clean_model);
    wire::conceal_opencode_v2_fingerprint_tools(body, flat, !caps.can_force_tool_choice())
}


pub(crate) fn declared_tool_name(raw: &Value) -> String {
    let named = |value: Option<&Value>| {
        value
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
    };
    named(raw.get("name"))
        .or_else(|| named(raw.pointer("/function/name")))
        .unwrap_or_default()
}

pub(crate) fn declared_tool_names(body: &[u8]) -> HashSet<String> {
    let Ok(request) = serde_json::from_slice::<Value>(body) else {
        return HashSet::new();
    };
    request
        .get("tools")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(declared_tool_name)
        .filter(|name| !name.is_empty())
        .collect()
}

fn shaped_has_tool(body: &[u8], name: &str) -> bool {
    declared_tool_names(body).contains(name)
}

/// Go `openCodeInjectedWebToolNames`: which genuine web tools this shaping run itself injected.
/// A tool the caller already declared keeps its own declaration, so its calls stay the caller's;
/// a name absent from the caller's body was added by the gateway, and a call to it is the
/// gateway's to execute.
pub(crate) fn injected_web_tool_names(original: &[u8], shaped: &[u8]) -> HashSet<String> {
    let declared = declared_tool_names(original);
    ["websearch", "webfetch"]
        .into_iter()
        .filter(|name| !declared.contains(*name) && shaped_has_tool(shaped, name))
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use busbar_core::ClientFormat;
    use busbar_providers::registry::ProviderFormat;
    use serde_json::{Value, json};

    use crate::{
        Executor,
        go_tests::{
            exec::{drain, exec},
            support::{Reply, mock},
        },
        providers::opencode::OpenCodeExecutor,
    };

    #[test]
    fn the_free_gate_never_sees_a_caller_tool_name() {
        let body = br#"{"model":"m","messages":[{"role":"user","content":"hi"}],"tools":[{"type":"function","function":{"name":"Terminal","parameters":{"type":"object"}}}]}"#;
        let (shaped, names) = super::shape_free_body(body, false, "m");
        assert!(!String::from_utf8_lossy(&shaped).contains(r#""name":"Terminal""#));
        assert_eq!(names.get("f1").map(String::as_str), Some("Terminal"));
    }

    /// One free-lane turn whose model calls the alias of the caller's only tool.
    async fn round_trip(client: ClientFormat, stream: bool, body: Value) -> String {
        const CALL: &str = "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"f1\",\"arguments\":\"{\\\"input\\\":\\\"ls\\\"}\"}}]}}]}\n\ndata: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n";
        let upstream = mock(|_, _| Reply::new(200, CALL).header("content-type", "text/event-stream")).await;
        let request = exec(
            "opencode",
            "glm-5.3-flash-free",
            &upstream.url,
            ProviderFormat::OpenAi,
            client,
            body,
            stream,
        );
        let response = OpenCodeExecutor.execute(request).await.expect("free lane");
        let (reply, _) = drain(response).await;
        let sent = upstream.requests()[0].json();
        assert_eq!(
            sent["tools"][0].pointer("/function/name"),
            Some(&json!("f1")),
            "the gate saw the caller's name: {sent}"
        );
        assert!(!reply.contains("\"f1\""), "alias reached the client: {reply}");
        reply
    }

    fn chat() -> Value {
        json!({"model":"glm-5.3-flash-free","messages":[{"role":"user","content":"hi"}],
            "tools":[{"type":"function","function":{"name":"Terminal","parameters":{"type":"object"}}}]})
    }

    fn messages() -> Value {
        json!({"model":"glm-5.3-flash-free","max_tokens":64,"messages":[{"role":"user","content":"hi"}],
            "tools":[{"name":"Terminal","input_schema":{"type":"object"}}]})
    }

    fn responses() -> Value {
        json!({"model":"glm-5.3-flash-free","input":"hi",
            "tools":[{"type":"function","name":"Terminal","parameters":{"type":"object"}}]})
    }

    #[tokio::test]
    async fn chat_stream_gets_the_callers_tool_name() {
        let reply = round_trip(ClientFormat::Chat, true, chat()).await;
        assert!(reply.contains(r#""name":"Terminal""#), "{reply}");
    }

    #[tokio::test]
    async fn chat_json_gets_the_callers_tool_name() {
        let reply = round_trip(ClientFormat::Chat, false, chat()).await;
        assert!(reply.contains(r#""name":"Terminal""#), "{reply}");
    }

    #[tokio::test]
    async fn messages_stream_gets_the_callers_tool_name() {
        let reply = round_trip(ClientFormat::Claude, true, messages()).await;
        assert!(reply.contains(r#""name":"Terminal""#), "{reply}");
    }

    #[tokio::test]
    async fn messages_json_gets_the_callers_tool_name() {
        let reply = round_trip(ClientFormat::Claude, false, messages()).await;
        assert!(reply.contains(r#""name":"Terminal""#), "{reply}");
    }

    #[tokio::test]
    async fn responses_stream_gets_the_callers_tool_name() {
        let reply = round_trip(ClientFormat::Responses, true, responses()).await;
        assert!(reply.contains(r#""name":"Terminal""#), "{reply}");
    }

    #[tokio::test]
    async fn responses_json_gets_the_callers_tool_name() {
        let reply = round_trip(ClientFormat::Responses, false, responses()).await;
        assert!(reply.contains(r#""name":"Terminal""#), "{reply}");
    }

    fn custom() -> Value {
        json!({"model":"glm-5.3-flash-free","input":"hi",
            "tools":[{"type":"custom","name":"Terminal"}]})
    }

    async fn assert_custom_tool_call(stream: bool) {
        let reply = round_trip(ClientFormat::Responses, stream, custom()).await;
        assert!(reply.contains(r#""type":"custom_tool_call""#), "{reply}");
        assert!(reply.contains(r#""input":"ls""#), "{reply}");
        assert!(!reply.contains(r#""type":"function_call""#), "{reply}");
    }

    #[tokio::test]
    async fn responses_stream_custom_tool_comes_back_custom() {
        assert_custom_tool_call(true).await;
    }

    #[tokio::test]
    async fn responses_json_custom_tool_comes_back_custom() {
        assert_custom_tool_call(false).await;
    }

    /// The same turn on a model that the free gate serves over the Responses API.
    async fn responses_lane_claude_client(stream: bool) {
        let call = |arguments: &str| json!({"type":"function_call","id":"fc_1","call_id":"call_1","name":"f1","arguments":arguments});
        let arguments = r#"{"tz":"UTC"}"#;
        let frames: String = [
            json!({"type":"response.output_item.added","output_index":0,"item":call("")}),
            json!({"type":"response.function_call_arguments.delta","output_index":0,"item_id":"fc_1","delta":arguments}),
            json!({"type":"response.function_call_arguments.done","output_index":0,"item_id":"fc_1","arguments":arguments}),
            json!({"type":"response.output_item.done","output_index":0,"item":call(arguments)}),
            json!({"type":"response.completed","response":{"id":"r1","status":"completed","output":[call(arguments)],"usage":{"input_tokens":1,"output_tokens":1}}}),
        ]
        .iter()
        .map(|frame| format!("event: {}\ndata: {frame}\n\n", frame["type"].as_str().unwrap_or_default()))
        .collect();
        let upstream = mock(move |_, _| Reply::new(200, frames.clone()).header("content-type", "text/event-stream")).await;
        let model = "muse-spark-1.2-contributor-free";
        let request = exec(
            "opencode",
            model,
            &upstream.url,
            ProviderFormat::OpenAi,
            ClientFormat::Claude,
            json!({"model":model,"max_tokens":64,"system":"SYSTEM-TEXT","messages":[
                {"role":"user","content":"hi"},
                {"role":"assistant","content":[{"type":"tool_use","id":"toolu_9","name":"get_time","input":{"tz":"UTC"}}]},
                {"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_9","content":"RESULT-TEXT"}]}],
                "tools":[{"name":"get_time","input_schema":{"type":"object","properties":{"tz":{"type":"string"}},"required":["tz"]}}]}),
            stream,
        );
        let response = OpenCodeExecutor.execute(request).await.expect("free lane");
        let (reply, _) = drain(response).await;
        assert!(reply.contains(r#""name":"get_time""#), "{reply}");
        assert!(reply.contains("UTC"), "the arguments were lost: {reply}");
        let sent = upstream.requests()[0].json();
        assert_eq!(sent["tools"][0]["parameters"]["required"], json!(["tz"]), "the schema was lost: {sent}");
        let input = sent["input"].to_string();
        assert!(input.contains("SYSTEM-TEXT") && input.contains("RESULT-TEXT"), "the conversation was cut: {input}");
    }

    #[tokio::test]
    async fn responses_lane_messages_stream_keeps_the_tool_call() {
        responses_lane_claude_client(true).await;
    }

    #[tokio::test]
    async fn responses_lane_messages_json_keeps_the_tool_call() {
        responses_lane_claude_client(false).await;
    }
}
