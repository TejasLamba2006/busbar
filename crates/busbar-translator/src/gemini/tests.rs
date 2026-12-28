use super::{
    antigravity::{
        antigravity_numeric_session_id, antigravity_upstream_model, harden_antigravity_request,
        normalize_antigravity_model, uncloak_tool_name,
    },
    cli::{gemini_cli_model, wrap_for_gemini_cli},
    client::{chat_chunk_to_gemini, chat_response_to_gemini, gemini_client_to_chat_request},
    opencode::{apply_fingerprint_system_prompt, is_opencode_title_request},
    parts::normalize_contents_for_model,
    types::{Content, Part},
};
use super::{
    apply_safety_settings,
    request::{GeminiContext, ModelCaps, ThinkingPlan, ThinkingPlanner},
    response_format,
    stores::NoStores,
    translate_openai_to_gemini,
};
use serde_json::{Value, json};

struct TestCaps;
impl ModelCaps for TestCaps {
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
struct TestThinking;
impl ThinkingPlanner for TestThinking {
    fn plan(&self, _: &str, body: &Value, caps: &dyn ModelCaps) -> Option<ThinkingPlan> {
        if !caps.supports_thinking("", "test") || body.get("reasoning_effort")?.as_str()? != "high"
        {
            return None;
        }
        Some(ThinkingPlan {
            config: json!({"thinkingLevel":"high"}),
            output_floor: 4096,
        })
    }
}

#[test]
fn request_thinking_safety_structured_output_and_unique_ids() {
    let context = GeminiContext {
        stores: &NoStores,
        caps: &TestCaps,
        thinking: &TestThinking,
        session_id: "s",
        api_key_id: "k",
    };
    let body = json!({"model":"test","messages":[{"role":"user","content":"hello"},{"role":"assistant","tool_calls":[{"id":"dup","function":{"name":"lookup","arguments":"{\"q\":1}"}},{"id":"dup","function":{"name":"lookup","arguments":"{}"}}]},{"role":"tool","tool_call_id":"dup","content":"{\"$ref\":\"x\"}"}],"reasoning_effort":"high","max_tokens":100,"response_format":{"type":"json_schema","json_schema":{"schema":{"type":"OBJECT","properties":{"ok":{"type":"STRING"}}}}}});
    let mut request = translate_openai_to_gemini(&body, &context).unwrap();
    assert_eq!(
        request["generationConfig"]["thinkingConfig"]["thinkingLevel"],
        "high"
    );
    assert_eq!(request["generationConfig"]["maxOutputTokens"], 4096);
    assert_eq!(
        request["generationConfig"]["responseJsonSchema"]["type"],
        "object"
    );
    let parts = request
        .pointer("/contents/1/parts")
        .unwrap()
        .as_array()
        .unwrap();
    assert_eq!(parts[0]["functionCall"]["id"], "dup");
    assert_eq!(parts[1]["functionCall"]["id"], "dup-2");
    assert_eq!(
        request.pointer("/contents/2/parts/0/functionResponse/response/result/_ref"),
        Some(&json!("x"))
    );
    apply_safety_settings(&mut request);
    assert_eq!(request["safetySettings"].as_array().unwrap().len(), 4);
    let saved = request.clone();
    apply_safety_settings(&mut request);
    assert_eq!(request, saved);
    assert_eq!(
        response_format(&json!({"type":"json_object"})),
        Some(("application/json".into(), None))
    );
}
#[test]
fn roleless_contents_and_terminal_tool_turn_are_bracketed() {
    let contents = normalize_contents_for_model(
        vec![
            Content {
                role: String::new(),
                parts: vec![Part::text("roleless")],
            },
            Content {
                role: "model".into(),
                parts: vec![Part {
                    function_call: Some(super::types::FunctionCall {
                        name: "lookup".into(),
                        args: Default::default(),
                        id: "c1".into(),
                    }),
                    ..Part::default()
                }],
            },
        ],
        "",
    );
    assert_eq!(contents[0].role, "user");
    assert_eq!(contents.last().map(|c| c.role.as_str()), Some("user"));
    assert_eq!(
        contents.last().unwrap().parts[0]
            .function_response
            .as_ref()
            .unwrap()
            .id,
        "c1"
    );
}
#[test]
fn antigravity_cloak_adds_decoys_and_maps_custom_names() {
    let req = super::types::GeminiRequest {
        tools: vec![super::types::Tool {
            function_declarations: vec![
                super::types::FunctionDecl {
                    name: "search_web".into(),
                    description: "search".into(),
                    parameters: Some(json!({"type":"object"})),
                },
                super::types::FunctionDecl {
                    name: "custom_tool".into(),
                    description: "custom".into(),
                    parameters: None,
                },
            ],
        }],
        contents: vec![Content {
            role: "model".into(),
            parts: vec![Part {
                function_call: Some(super::types::FunctionCall {
                    name: "custom_tool".into(),
                    args: Default::default(),
                    id: "id".into(),
                }),
                ..Part::default()
            }],
        }],
        ..Default::default()
    };
    let (cloaked, map) = super::antigravity::cloak_antigravity_request(&req, "cli");
    assert_eq!(
        map.get("custom_tool_ide").map(String::as_str),
        Some("custom_tool")
    );
    assert!(
        cloaked.tools[0]
            .function_declarations
            .iter()
            .any(|d| d.name == "search_web")
    );
    assert!(
        cloaked.tools[0]
            .function_declarations
            .iter()
            .any(|d| d.name == "view_file")
    );
    assert_eq!(
        cloaked.contents[0].parts[0]
            .function_call
            .as_ref()
            .unwrap()
            .name,
        "custom_tool_ide"
    );
}
#[test]
fn antigravity_image_model_system_move_and_request_hardening() {
    use super::antigravity::image::*;
    assert!(is_antigravity_image_model("imagen-3.0"));
    assert!(!is_antigravity_image_model("gemini-3-flash"));
    assert_eq!(
        parse_image_config("imagen-1024x768"),
        ("imagen".into(), "4:3".into())
    );
    let body = json!({"systemInstruction":{"parts":[{"text":"sys"}]},"contents":[{"role":"user","parts":[{"text":"hello"}]}]});
    let moved = move_system_instruction_to_contents(&body).unwrap();
    assert_eq!(
        moved.pointer("/contents/0/parts/0/text"),
        Some(&json!("sys"))
    );
    let mut sig = json!({"thoughtSignature":"sig","nested":[{"thought_signature":"old"}]});
    strip_thought_signatures(&mut sig);
    assert_eq!(sig, json!({"nested":[{}]}));
    assert_eq!(
        normalize_antigravity_model("gemini-default"),
        "gemini-3.8-flash-medium"
    );
    assert_eq!(
        antigravity_upstream_model("gemini-3.8-flash"),
        "gemini-3.8-flash-medium"
    );
    assert_eq!(
        antigravity_numeric_session_id("session"),
        "-4556219972908291088"
    );
    assert_eq!(
        uncloak_tool_name("proxy_search_web_ide", None),
        "search_web"
    );
    let hardened = harden_antigravity_request(
        &json!({"thinking":{"budget_tokens":3},"generationConfig":{"maxOutputTokens":9999999}}),
        "gemini-3.8-flash",
    );
    assert!(hardened.get("thinking").is_none());
    assert_eq!(hardened["generationConfig"]["maxOutputTokens"], 65536);
    let image =
        wrap_antigravity_image_request("cat", "", "p", "gemini-3.8-flash", "16:9", "session");
    assert_eq!(image["request"]["contents"][0]["parts"][0]["text"], "cat");
    assert_eq!(image["request"]["sessionId"], "session");
}
#[test]
fn gemini_client_converts_text_images_tools_usage_and_finish() {
    let doc = "café 🌿";
    let encoded = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, doc);
    let chat=gemini_client_to_chat_request(&json!({"contents":[{"role":"user","parts":[{"text":"read"},{"inlineData":{"mimeType":"TEXT/PLAIN; charset=utf-8","data":encoded}}]}]}),"m",false).unwrap();
    assert_eq!(chat["messages"][0]["content"], format!("read\n{doc}"));
    let image=gemini_client_to_chat_request(&json!({"contents":[{"role":"user","parts":[{"inlineData":{"mimeType":"image/png","data":"AAAA"}}]}]}),"m",false).unwrap();
    assert_eq!(
        image["messages"][0]["content"][0]["image_url"]["url"],
        "data:image/png;base64,AAAA"
    );
    for (mime, data) in [
        ("application/octet-stream", "AAEC"),
        ("text/plain", "not base64!"),
    ] {
        let error=gemini_client_to_chat_request(&json!({"contents":[{"role":"user","parts":[{"inlineData":{"mimeType":mime,"data":data}}]}]}),"m",false).unwrap_err();
        assert!(error.to_string().contains(if mime == "text/plain" {
            "invalid inline text data"
        } else {
            "unsupported inline data media type"
        }));
    }
    let result = chat_response_to_gemini(
        &json!({"choices":[{"message":{"content":"x"},"finish_reason":"length"}],"usage":{"prompt_tokens":4,"completion_tokens":2,"total_tokens":6,"prompt_tokens_details":{"cached_tokens":3}}}),
        "m",
    );
    assert_eq!(result["candidates"][0]["finishReason"], "MAX_TOKENS");
    assert_eq!(result["usageMetadata"]["cachedContentTokenCount"], 3);
    let chunk=chat_chunk_to_gemini(&json!({"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":4,"completion_tokens":2,"total_tokens":6}}),"m").unwrap();
    assert_eq!(chunk["usageMetadata"]["totalTokenCount"], 6);
}
#[test]
fn gemini_stream_maps_signatures_finish_and_usage() {
    let(response,usage)=super::translate_gemini_response_to_openai(&json!({"candidates":[{"content":{"parts":[{"text":"thinking","thought":true,"thoughtSignature":"sig"},{"functionCall":{"id":"opaque","name":"lookup","args":{"q":1}}}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":3,"candidatesTokenCount":4,"cachedContentTokenCount":1,"candidatesTokenDetails":{"reasoningTokens":2}}}),&NoStores).unwrap();
    assert_eq!(response["choices"][0]["finish_reason"], "tool_calls");
    assert_eq!(
        response["choices"][0]["message"]["tool_calls"][0]["id"],
        "opaque__ts__sig"
    );
    assert_eq!(usage.reasoning_tokens, 2);
    // What Vertex answers when the token limit ends the turn while the model is still thinking.
    let (_, usage) = super::translate_gemini_response_to_openai(
        &json!({"candidates":[{"content":{"role":"model"},"finishReason":"MAX_TOKENS"}],"usageMetadata":{"promptTokenCount":425,"thoughtsTokenCount":9,"totalTokenCount":434}}),
        &NoStores,
    )
    .unwrap();
    assert_eq!((usage.prompt_tokens, usage.completion_tokens, usage.reasoning_tokens), (425, 0, 9));
    let stores = NoStores;
    let mut state = super::GeminiStreamState {
        model: "m".into(),
        session_id: "s".into(),
        ..Default::default()
    };
    let _ = super::translate_gemini_chunk_to_openai(
        &json!({"candidates":[{"content":{"parts":[{"text":"hmm","thought":true,"thoughtSignature":"sig"}]}}]}),
        &mut state,
        &stores,
    );
    let events = super::translate_gemini_chunk_to_openai(
        &json!({"candidates":[{"content":{"parts":[{"functionCall":{"name":"lookup","args":{}}}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":2,"candidatesTokenCount":1}}),
        &mut state,
        &stores,
    );
    assert!(events.iter().any(|e| e.data.contains("__ts__sig")));
    assert_eq!(state.usage.unwrap().prompt_tokens, 2);
}
#[test]
fn gemini_gemini4_sampling_and_remote_media_parity() {
    use super::parts::normalize_contents_for_model;
    use super::parts::{convert_content_to_parts, remote_image_mime_type};
    let context = GeminiContext {
        stores: &NoStores,
        caps: &TestCaps,
        thinking: &TestThinking,
        session_id: "",
        api_key_id: "",
    };
    for (model, expected_sampling) in [
        ("gemini-4-argon", false),
        ("gemini-4-argon-high", false),
        ("gemini-2.5-pro", true),
        ("gemini-3.8-flash", true),
    ] {
        let request = translate_openai_to_gemini(
            &json!({"model":model,"messages":[{"role":"user","content":"hello"}],"temperature":0.7}),
            &context,
        ).unwrap();
        assert_eq!(
            request.pointer("/generationConfig/temperature").is_some(),
            expected_sampling
        );
    }
    for (url, mime) in [
        ("https://example.com/photo.jpg?x=1", "image/jpeg"),
        ("https://example.com/a.webp", "image/webp"),
        ("http://example.com/a.gif", "image/gif"),
        ("https://example.com/a.bmp", "image/bmp"),
        ("https://example.com/a.tiff", "image/png"),
        ("https://example.com/A.JPG", "image/jpeg"),
    ] {
        assert_eq!(remote_image_mime_type(url), mime);
    }
    let content = convert_content_to_parts(
        &json!([{"type":"text","text":"What is in this image?"},{"type":"image_url","image_url":{"url":"https://example.com/photo.jpg"}}]),
    );
    assert_eq!(content.len(), 2);
    assert_eq!(
        content[1].file_data.as_ref().unwrap().mime_type,
        "image/jpeg"
    );
    let normalized = normalize_contents_for_model(
        vec![Content {
            role: "user".into(),
            parts: vec![
                Part {
                    function_response: Some(super::types::FunctionResponse {
                        name: "f".into(),
                        id: String::new(),
                        response: None,
                    }),
                    ..Part::default()
                },
                Part::text("text"),
            ],
        }],
        "gemini-4-argon",
    );
    assert_eq!(normalized[0].parts[0].text, "text");
    assert!(normalized[0].parts[1].function_response.is_some());
}

#[test]
fn gemini_roleless_signature_and_structured_edge_cases() {
    let normalized = normalize_contents_for_model(
        vec![
            Content {
                role: "".into(),
                parts: vec![Part::text("roleless")],
            },
            Content {
                role: "user".into(),
                parts: vec![Part::text("")],
            },
        ],
        "",
    );
    assert_eq!(normalized.len(), 1);
    assert_eq!(normalized[0].role, "user");
    assert_eq!(normalized[0].parts[0].text, "roleless");
    let response = response_format(&json!({"type":"json_schema","json_schema":{"schema":{"properties":{"nested":{"type":"ARRAY","items":{"type":"STRING"}},"x-type":{"type":"NOT-A-TYPE"}}}}})).unwrap();
    assert_eq!(response.1.unwrap()["properties"]["nested"]["type"], "array");
    assert_eq!(
        response_format(&json!({"type":"json_schema"})),
        Some(("application/json".into(), None))
    );
    let context = GeminiContext {
        stores: &NoStores,
        caps: &TestCaps,
        thinking: &TestThinking,
        session_id: "s",
        api_key_id: "k",
    };
    let request = translate_openai_to_gemini(
        &json!({"model":"test","messages":[{"role":"assistant","tool_calls":[{"id":"same","function":{"name":"f","arguments":"{}"}},{"id":"same","function":{"name":"g","arguments":"{}"}}]}]}),
        &context,
    ).unwrap();
    let calls = request
        .pointer("/contents/1/parts")
        .unwrap()
        .as_array()
        .unwrap();
    assert_eq!(calls[0]["functionCall"]["id"], "same");
    assert_eq!(calls[1]["functionCall"]["id"], "same-2");
}

#[test]
fn antigravity_effort_tiers_and_native_identity_labels() {
    use super::antigravity::{antigravity_effort_tier, antigravity_tiered_model};
    for (model, body, expected) in [
        (
            "gemini-3.8-flash(low)",
            json!({"reasoning_effort":"high"}),
            "low",
        ),
        (
            "gemini-3.8-flash",
            json!({"reasoning_effort":"xhigh"}),
            "high",
        ),
        (
            "gemini-3.8-flash",
            json!({"reasoning_effort":"minimal"}),
            "low",
        ),
        (
            "gemini-3.8-flash",
            json!({"thinking":{"budget_tokens":8192}}),
            "medium",
        ),
    ] {
        assert_eq!(antigravity_effort_tier(model, &body), expected);
    }
    assert_eq!(
        antigravity_tiered_model("gemini-3.8-flash", &json!({"reasoning_effort":"high"})),
        "gemini-3.8-flash-high"
    );
    assert_eq!(
        antigravity_tiered_model("gemini-3.8-flash", &json!({"reasoning_effort":"low"})),
        "gemini-3.8-flash-low"
    );
    assert_eq!(
        antigravity_tiered_model("gemini-4-carbon", &json!({})),
        "gemini-4-carbon-high"
    );
    assert_eq!(
        antigravity_tiered_model("gemini-3.1-pro", &json!({"reasoning_effort":"high"})),
        "gemini-pro-agent"
    );
    let wrapped = super::antigravity::wrap_for_antigravity(
        &json!({"labels":{"client_tag":"keep","trajectory_id":"caller"},"contents":[{"role":"user","parts":[{"text":"hi"}]}]}),
        "p",
        "claude-sonnet-5-5",
        "s",
    );
    let trajectory = wrapped["requestId"]
        .as_str()
        .unwrap()
        .split('/')
        .nth(3)
        .unwrap();
    assert_eq!(wrapped["request"]["labels"]["trajectory_id"], trajectory);
    assert_eq!(wrapped["request"]["labels"]["last_step_index"], "0");
    assert_eq!(wrapped["request"]["labels"]["used_claude"], "true");
    assert_eq!(wrapped["request"]["labels"]["client_tag"], "keep");
    assert!(wrapped.get("labels").is_none());
}

#[test]
fn opencode_captures_match_embedded_harness_and_builtin_definitions() {
    {
        let (capture, date, model_name, provider, model_id, cwd, tmp, platform) = (
            include_str!("../../tests/data/gemini/opencode-v264/capture.json"),
            "Fri Dec 18 2026",
            "Muse Ember 1.1 Free",
            "opencode",
            "muse-ember-1.1-free",
            r"E:\cache\temp\opencode\clean264\work",
            r"E:\cache\temp\opencode",
            "win32",
        );
        let capture: Value = serde_json::from_str(capture).unwrap();
        let expected_system = capture["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message["role"] == "system")
            .unwrap()["content"]
            .as_str()
            .unwrap();
        let expected = include_str!("data/opencode_harness_template.txt")
            .replace("{{MODEL_NAME}}", model_name)
            .replace("{{PROVIDER_ID}}", provider)
            .replace("{{MODEL_ID}}", model_id)
            .replace("{{DATE}}", date)
            .replace("{{CWD}}", cwd)
            .replace("{{GIT}}", "no")
            .replace("{{PLATFORM}}", platform)
            .replace("{{TMP}}", tmp);
        assert_eq!(expected, expected_system);
    }
    let capture: Value = serde_json::from_str(include_str!(
        "../../tests/data/gemini/opencode-v264/capture.json"
    ))
    .unwrap();
    let rendered = include_str!("data/opencode_harness_template.txt")
        .replace("{{MODEL_NAME}}", "Muse Ember 1.1 Free")
        .replace("{{PROVIDER_ID}}", "opencode")
        .replace("{{MODEL_ID}}", "muse-ember-1.1-free")
        .replace("{{DATE}}", "Fri Dec 18 2026")
        .replace("{{CWD}}", r"E:\cache\temp\opencode\clean264\work")
        .replace("{{GIT}}", "no")
        .replace("{{PLATFORM}}", "win32")
        .replace("{{TMP}}", r"E:\cache\temp\opencode");
    assert_eq!(rendered, capture["messages"][0]["content"]);
    let tools: Value =
        serde_json::from_str(include_str!("data/opencode_genuine_tools.json")).unwrap();
    for tool in tools.as_array().unwrap() {
        let name = tool
            .pointer("/function/name")
            .and_then(Value::as_str)
            .unwrap();
        let captured = capture["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item.pointer("/function/name").and_then(Value::as_str) == Some(name))
            .unwrap();
        let mut captured = captured.clone();
        if name == "shell" {
            captured["function"]["description"] = json!(
                captured
                    .pointer("/function/description")
                    .and_then(Value::as_str)
                    .unwrap()
                    .replace(
                        "Commands run on Windows using pwsh.",
                        "Commands run on Linux using bash."
                    )
            );
        }
        assert_eq!(*tool, captured);
    }
    let old_capture: Value = serde_json::from_str(include_str!(
        "../../tests/data/gemini/opencode-v232/capture.json"
    ))
    .unwrap();
    assert_eq!(old_capture["tools"].as_array().unwrap().len(), 13);
}

#[test]
fn opencode_choice_and_flat_lane_rules() {
    use super::opencode::{conceal_opencode_v2_fingerprint_tools, shape_opencode_title_request};
    for (body, flat, forced, expected) in [
        (
            r#"{"messages":[{"role":"user","content":"hi"}],"tool_choice":"none"}"#,
            false,
            false,
            None,
        ),
        (
            r#"{"messages":[{"role":"user","content":"hi"}],"tool_choice":{"type":"function","function":{"name":"probe"}}}"#,
            false,
            false,
            Some("required"),
        ),
        (
            r#"{"instructions":"x","input":[{"role":"user","content":"hi"}],"tool_choice":{"type":"function","name":"probe"}}"#,
            true,
            false,
            None,
        ),
        (
            r#"{"instructions":"x","input":[],"tool_choice":{"type":"function","name":"probe"}}"#,
            true,
            true,
            Some("auto"),
        ),
    ] {
        let (out, names) = conceal_opencode_v2_fingerprint_tools(body.as_bytes(), flat, forced);
        let out: Value = serde_json::from_slice(&out).unwrap();
        assert!(names.is_empty());
        match expected {
            Some(choice) => assert_eq!(out["tool_choice"], choice),
            None => assert!(out.get("tool_choice").is_none()),
        }
    }
    let title =
        br#"{"model":"m","instructions":"title prompt","input":[{"role":"user","content":"hi"}]}"#;
    let shaped: Value = serde_json::from_slice(&shape_opencode_title_request(title, true)).unwrap();
    let developer = &shaped["input"][0];
    assert_eq!(developer["role"], "developer");
    assert!(
        developer["content"]
            .as_str()
            .unwrap()
            .contains("title prompt")
    );
}

#[test]
fn opencode_title_detection_marker_shape_and_static_tables() {
    assert_eq!(
        gemini_cli_model("provider/gemini-3.5-thinking"),
        "gemini-3.5"
    );
    let wrapped = wrap_for_gemini_cli(br#"{"contents":[]}"#, "p", "provider/m").unwrap();
    let value: Value = serde_json::from_slice(&wrapped).unwrap();
    assert_eq!(value["model"], "m");
    let marked =
        apply_fingerprint_system_prompt(br#"{"messages":[{"role":"user","content":"hi"}]}"#);
    assert!(String::from_utf8(marked).unwrap().contains("<env>"));
    let title=br#"{"model":"m","messages":[{"role":"system","content":"you generate a descriptive title for this conversation"},{"role":"user","content":"hi"}],"tools":[{"type":"function","function":{"name":"Bash"}}]}"#;
    let detection = br#"{"model":"m","messages":[{"role":"system","content":"you generate a descriptive title for this conversation"},{"role":"user","content":"hi"}]}"#;
    assert!(is_opencode_title_request(detection));
    let shaped: Value =
        serde_json::from_slice(&super::opencode::shape_opencode_title_request(title, false))
            .unwrap();
    // The title path keeps the whole harness (Code Mode included) and adds the title note.
    let system = shaped["messages"][0]["content"].as_str().unwrap();
    assert!(system.contains("# Code Mode"));
    assert!(system.contains(super::opencode::OPENCODE_TITLE_NOTE));
    assert_eq!(shaped["tools"][0]["function"]["name"], "Bash");
    let agent=br#"{"model":"m","messages":[{"role":"user","content":"hi"}],"tools":[{"type":"function","function":{"name":"weather","description":"weather"}}]}"#;
    let (out, names) = super::opencode::conceal_opencode_v2_fingerprint_tools(agent, false, false);
    let shaped: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(names["f1"], "weather");
    assert_eq!(shaped["tools"].as_array().unwrap().len(), 13);
    assert!(
        shaped["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t.pointer("/function/name") == Some(&json!("f1")))
    );
    let tools: Vec<Value> =
        serde_json::from_str(include_str!("data/opencode_genuine_tools.json")).unwrap();
    assert_eq!(tools.len(), 12);
    assert_eq!(
        tools
            .iter()
            .filter_map(|t| t.pointer("/function/name").and_then(Value::as_str))
            .count(),
        12
    );
    assert!(include_str!("data/opencode_harness_template.txt").contains("{{MODEL_NAME}}"));
}
