use busbar_translator::gemini::{
    GeminiContext, ModelCaps, ThinkingPlan, ThinkingPlanner, stores::NoStores,
    translate_openai_to_gemini,
};
use serde_json::{Value, json};

struct Caps;
impl ModelCaps for Caps {
    fn supports_thinking(&self, _: &str, _: &str) -> bool {
        true
    }
    fn thinking_format(&self, _: &str, _: &str) -> Option<&str> {
        Some("level")
    }
    fn max_output_tokens(&self, _: &str, _: &str) -> Option<u64> {
        Some(100_000)
    }
    fn supported_thinking_levels(&self, _: &str, _: &str) -> &[String] {
        &[]
    }
}
struct HighPlanner;
impl ThinkingPlanner for HighPlanner {
    fn plan(&self, model: &str, body: &Value, _: &dyn ModelCaps) -> Option<ThinkingPlan> {
        let intent = busbar_translator::thinking::extract(body)?;
        let (format, supported) = if model.starts_with("gemini-3.8-flash")
            || model.starts_with("gemini-3.7-flash")
            || model.starts_with("gemini-3.6-flash")
        {
            (
                "gemini-level",
                vec!["low".into(), "medium".into(), "high".into()],
            )
        } else if model.contains("gemini-3") {
            (
                "gemini-level",
                vec![
                    "minimal".into(),
                    "low".into(),
                    "medium".into(),
                    "high".into(),
                ],
            )
        } else {
            ("gemini-budget", vec![])
        };
        let (config, floor) =
            busbar_translator::thinking::gemini_config(Some(&intent), format, None, &supported);
        Some(ThinkingPlan {
            config: config?,
            output_floor: floor.max(0) as u64,
        })
    }
}
fn translate(body: Value) -> Value {
    let caps = Caps;
    let planner = HighPlanner;
    let ctx = GeminiContext {
        stores: &NoStores,
        caps: &caps,
        thinking: &planner,
        session_id: "s",
        api_key_id: "k",
    };
    translate_openai_to_gemini(&body, &ctx).unwrap()
}
fn planned(body: Value) -> Value {
    let caps = Caps;
    let planner = HighPlanner;
    let ctx = GeminiContext {
        stores: &NoStores,
        caps: &caps,
        thinking: &planner,
        session_id: "s",
        api_key_id: "k",
    };
    translate_openai_to_gemini(&body, &ctx).unwrap()
}
fn request(messages: Value) -> Value {
    json!({"model":"gemini-2.5-flash","messages":messages})
}

#[test]
fn gemini38_flash_tiers_clamp_minimal_to_low() {
    for model in [
        "gemini-3.8-flash",
        "gemini-3.8-flash-low",
        "gemini-3.8-flash-medium",
        "gemini-3.8-flash-high",
        "gemini-3.7-flash",
        "gemini-3.7-flash-low",
        "gemini-3.6-flash",
        "gemini-3.6-flash-low",
    ] {
        for (effort, level) in [
            ("none", "low"),
            ("minimal", "low"),
            ("low", "low"),
            ("medium", "medium"),
            ("high", "high"),
        ] {
            let out = translate(
                json!({"model":model,"reasoning_effort":effort,"messages":[{"role":"user","content":"hi"}]}),
            );
            assert_eq!(
                out["generationConfig"]["thinkingConfig"]["thinkingLevel"], level,
                "{model} {effort}"
            );
            assert_eq!(
                out["generationConfig"]["thinkingConfig"]["includeThoughts"],
                true
            );
        }
    }
}

#[test]
fn gemini4_argon_sampling_params_stripped() {
    let out = translate(
        json!({"model":"gemini-4-argon","temperature":0.2,"top_p":0.7,"top_k":10,"messages":[{"role":"user","content":"hi"}]}),
    );
    assert!(out.get("generationConfig").is_none());
}
#[test]
fn normalize_gemini_contents_function_response_last() {
    let out = translate(request(
        json!([{"role":"user","content":"run"},{"role":"assistant","tool_calls":[{"id":"c","function":{"name":"f","arguments":"{}"}}]},{"role":"tool","tool_call_id":"c","content":"ok"}]),
    ));
    assert_eq!(
        out.pointer("/contents/1/parts/0/functionCall/name"),
        Some(&json!("f"))
    );
    assert_eq!(
        out.pointer("/contents/2/parts/0/functionResponse/name"),
        Some(&json!("f"))
    );
}
#[test]
fn multiple_system_messages_preserved() {
    let out = translate(request(
        json!([{"role":"system","content":"first"},{"role":"system","content":"second"},{"role":"user","content":"hi"}]),
    ));
    assert_eq!(out["systemInstruction"]["parts"][0]["text"], "first");
    assert_eq!(out["systemInstruction"]["parts"][1]["text"], "second");
}
#[test]
fn tool_choice_required_maps_to_any() {
    let out = translate(
        json!({"model":"m","messages":[{"role":"user","content":"go"}],"tool_choice":"required","tools":[{"type":"function","function":{"name":"f","parameters":{"type":"object"}}}]}),
    );
    assert_eq!(out["toolConfig"]["functionCallingConfig"]["mode"], "ANY");
}
#[test]
fn tool_choice_auto_maps_to_validated() {
    let out = translate(
        json!({"model":"m","messages":[{"role":"user","content":"go"}],"tool_choice":"auto","tools":[{"type":"function","function":{"name":"f","parameters":{"type":"object"}}}]}),
    );
    assert_eq!(
        out["toolConfig"]["functionCallingConfig"]["mode"],
        "VALIDATED"
    );
}
#[test]
fn tool_choice_none_disables_tools() {
    let out = translate(
        json!({"model":"m","messages":[{"role":"user","content":"go"}],"tool_choice":"none","tools":[{"type":"function","function":{"name":"f"}}]}),
    );
    assert_eq!(out["toolConfig"]["functionCallingConfig"]["mode"], "NONE");
    assert!(out.get("tools").is_none());
}
#[test]
fn tool_choice_object_does_not_break_translation() {
    let out = translate(
        json!({"model":"m","messages":[{"role":"user","content":"go"}],"tool_choice":{"type":"function","function":{"name":"f"}},"tools":[{"type":"function","function":{"name":"f","parameters":{"type":"object"}}}]}),
    );
    assert_eq!(out["tools"][0]["functionDeclarations"][0]["name"], "f");
}
#[test]
fn structured_response_format_json_object() {
    let out = translate(
        json!({"model":"m","messages":[{"role":"user","content":"json"}],"response_format":{"type":"json_object"}}),
    );
    assert_eq!(
        out["generationConfig"]["responseMimeType"],
        "application/json"
    );
    assert!(out["generationConfig"].get("responseJsonSchema").is_none());
}
#[test]
fn structured_response_format_lowercases_only_schema_type_values() {
    let out = translate(
        json!({"model":"m","messages":[{"role":"user","content":"json"}],"response_format":{"type":"json_schema","json_schema":{"schema":{"type":"OBJECT","properties":{"status":{"type":"STRING","enum":["OBJECT","active"]}}}}}}),
    );
    assert_eq!(
        out["generationConfig"]["responseJsonSchema"]["type"],
        "object"
    );
    assert_eq!(
        out["generationConfig"]["responseJsonSchema"]["properties"]["status"]["type"],
        "string"
    );
    assert_eq!(
        out["generationConfig"]["responseJsonSchema"]["properties"]["status"]["enum"],
        json!(["OBJECT", "active"])
    );
}
#[test]
fn max_output_tokens_survive_without_thinking_plan() {
    let out = translate(
        json!({"model":"m","max_tokens":128,"messages":[{"role":"user","content":"hi"}]}),
    );
    assert_eq!(out["generationConfig"]["maxOutputTokens"], 128);
}
#[test]
fn max_completion_tokens_used_when_max_tokens_missing() {
    let out = translate(
        json!({"model":"m","max_completion_tokens":55,"messages":[{"role":"user","content":"hi"}]}),
    );
    assert_eq!(out["generationConfig"]["maxOutputTokens"], 55);
}
#[test]
fn thinking_output_floor_raises_small_client_maximum() {
    let out = planned(
        json!({"model":"gemini-3.8-flash","reasoning_effort":"high","max_tokens":1000,"messages":[{"role":"user","content":"hi"}]}),
    );
    assert_eq!(
        out["generationConfig"]["thinkingConfig"]["thinkingLevel"],
        "high"
    );
    assert_eq!(out["generationConfig"]["maxOutputTokens"], 65535);
}
#[test]
fn response_format_absent_does_not_add_mime_type() {
    let out = translate(request(json!([{"role":"user","content":"plain"}])));
    assert!(out.get("generationConfig").is_none());
}
#[test]
fn malformed_openai_request_without_messages_fails() {
    let caps = Caps;
    let planner = HighPlanner;
    let ctx = GeminiContext {
        stores: &NoStores,
        caps: &caps,
        thinking: &planner,
        session_id: "s",
        api_key_id: "k",
    };
    assert!(translate_openai_to_gemini(&json!({"model":"m"}), &ctx).is_err());
}
#[test]
fn audio_content_becomes_inline_gemini_audio_part() {
    let out = translate(request(
        json!([{"role":"user","content":[{"type":"input_audio","input_audio":{"data":"AAAA","format":"wav"}}]}]),
    ));
    let parts = out
        .pointer("/contents/0/parts")
        .and_then(Value::as_array)
        .unwrap();
    assert!(!parts.is_empty());
}
