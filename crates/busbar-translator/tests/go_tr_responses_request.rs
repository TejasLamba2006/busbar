use busbar_translator::responses::responses_to_chat_request;
use serde_json::{Value, json};

// go: internal/jsonfence/jsonfence_test.go::TestWants
#[test]
fn jsonfence_wants_cases() {
    use busbar_translator::thinking::wants_json;
    for (body, expected) in [
        (r#"{"response_format":{"type":"json_object"}}"#, true),
        (
            r#"{"response_format":{"type":"json_schema","json_schema":{}}}"#,
            true,
        ),
        (r#"{"response_format":"json_object"}"#, true),
        (r#"{"response_format":"json_schema"}"#, true),
        (r#"{"response_format":{"type":"text"}}"#, false),
        (r#"{"response_format":"text"}"#, false),
    ] {
        assert_eq!(wants_json(body.as_bytes()), expected, "{body}");
    }
}

// go: internal/jsonfence/jsonfence_test.go::TestStrip
#[test]
fn jsonfence_strip_cases() {
    use busbar_translator::thinking::{apply_contents, strip_json_fence};
    for (body, expected) in [
        (
            "```json\n{\"city\":\"Bandung\"}\n```",
            r#"{"city":"Bandung"}"#,
        ),
        ("```\n[1,2,3]\n```", "[1,2,3]"),
        ("````json\n{\"a\":1}\n````", r#"{"a":1}"#),
        (
            "```json\nnot json at all\n```",
            "```json\nnot json at all\n```",
        ),
    ] {
        assert_eq!(
            String::from_utf8(strip_json_fence(body.as_bytes())).unwrap(),
            expected
        );
    }
    let request = br#"{"response_format":{"type":"json_object"}}"#;
    let response = br#"{"choices":[{"message":{"content":"```json\n{\"a\":1}\n```"}}]}"#;
    let applied: Value = serde_json::from_slice(&apply_contents(request, response)).unwrap();
    assert_eq!(applied["choices"][0]["message"]["content"], r#"{"a":1}"#);
}

// go: internal/jsonfence/jsonfence_test.go::TestStripDoesNotMutateInput
#[test]
fn jsonfence_strip_does_not_mutate_input() {
    let body = b"```json\n{\"a\":1}\n```";
    let before = body.to_vec();
    let _ = busbar_translator::thinking::strip_json_fence(body);
    assert_eq!(body.as_slice(), before.as_slice());
}

fn convert(body: &str) -> (bool, Value, Vec<String>) {
    let result = responses_to_chat_request(body.as_bytes()).unwrap();
    let converted = result.converted;
    let value = serde_json::from_slice(&result.body).unwrap();
    (converted, value, result.custom_tool_names)
}

fn messages(body: &str) -> Vec<Value> {
    let (converted, value, _) = convert(body);
    assert!(converted, "request should convert");
    value["messages"].as_array().unwrap().clone()
}

// go: internal/translator/responses_request_test.go::TestResponsesToChatRequest_StringInput
#[test]
fn responses_string_input() {
    let messages = messages(r#"{"input":"hello there"}"#);
    assert_eq!(
        messages,
        json!([{"role":"user","content":[{"type":"text","text":"hello there"}]}])
            .as_array()
            .unwrap()
            .clone()
    );
}

// go: internal/translator/responses_request_test.go::TestResponsesToChatRequest_BlankInputGetsPlaceholder
#[test]
fn responses_blank_input_placeholder() {
    for body in [r#"{"input":""}"#, r#"{"input":"   "}"#, r#"{"input":[]}"#] {
        assert_eq!(messages(body)[0]["content"][0]["text"], "...");
    }
}

// go: internal/translator/responses_request_test.go::TestResponsesToChatRequest_NotConvertedWithoutInput
#[test]
fn responses_without_input_unchanged() {
    let (converted, value, _) = convert(r#"{"model":"gpt-5","stream":true}"#);
    assert!(!converted);
    assert_eq!(value, json!({"model":"gpt-5","stream":true}));
}

// go: internal/translator/responses_request_test.go::TestResponsesToChatRequest_InstructionsBecomeSystemMessage
#[test]
fn responses_instructions_become_system_message() {
    assert_eq!(
        messages(r#"{"instructions":"be terse","input":"hi"}"#)[0],
        json!({"role":"system","content":"be terse"})
    );
}

// go: internal/translator/responses_request_test.go::TestResponsesToChatRequest_StripsResponsesOnlyFields
#[test]
fn responses_only_fields_are_stripped() {
    let (_, value, _) = convert(
        r#"{"input":"hi","instructions":"be terse","include":["reasoning.encrypted_content"],"store":false,"prompt_cache_key":"abc","client_metadata":{"a":1},"max_output_tokens":512,"reasoning":{"effort":"high","summary":"auto"}}"#,
    );
    for key in [
        "input",
        "instructions",
        "include",
        "store",
        "prompt_cache_key",
        "client_metadata",
        "max_output_tokens",
        "reasoning",
    ] {
        assert!(value.get(key).is_none(), "{key} leaked");
    }
    assert_eq!(value["max_tokens"], 512);
    assert_eq!(value["reasoning_effort"], "high");
}

// go: internal/translator/responses_request_test.go::TestResponsesToChatRequest_MaxTokensNotOverwritten
#[test]
fn responses_explicit_max_tokens_wins() {
    assert_eq!(
        convert(r#"{"input":"hi","max_output_tokens":512,"max_tokens":64}"#).1["max_tokens"],
        64
    );
}

// go: internal/translator/responses_request_test.go::TestResponsesToChatRequest_ContentBlockMapping
#[test]
fn responses_content_block_mapping() {
    let parts = &messages(
        r#"{"input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"describe"},{"type":"output_text","text":"(echo)"},{"type":"input_image","image_url":"https://example.com/a.png","detail":"high"},{"type":"input_audio","input_audio":{"data":"zzz"}}]}]}"#,
    )[0]["content"];
    assert_eq!(parts[0], json!({"type":"text","text":"describe"}));
    assert_eq!(parts[1], json!({"type":"text","text":"(echo)"}));
    assert_eq!(
        parts[2],
        json!({"type":"image_url","image_url":{"url":"https://example.com/a.png","detail":"high"}})
    );
    assert_eq!(parts[3]["type"], "input_audio");
}

// go: internal/translator/responses_request_test.go::TestResponsesToChatRequest_ImageDetailDefaultsToAuto
#[test]
fn responses_image_detail_defaults_to_auto() {
    let image = &messages(
        r#"{"input":[{"type":"message","role":"user","content":[{"type":"input_image","file_id":"file_123"}]}]}"#,
    )[0]["content"][0]["image_url"];
    assert_eq!(image["url"], "file_123");
    assert_eq!(image["detail"], "auto");
}

// go: internal/translator/responses_request_test.go::TestResponsesToChatRequest_StringContentPassesThrough
#[test]
fn responses_string_content_passes_through() {
    assert_eq!(
        messages(r#"{"input":[{"type":"message","role":"user","content":"plain"}]}"#)[0]["content"],
        "plain"
    );
}

// go: internal/translator/responses_request_test.go::TestResponsesToChatRequest_ConsecutiveToolCallsShareOneMessage
#[test]
fn responses_consecutive_tool_calls_share_message() {
    let msg = &messages(
        r#"{"input":[{"type":"function_call","call_id":"c1","name":"alpha","arguments":"{}"},{"type":"function_call","call_id":"c2","name":"beta","arguments":"{\"x\":1}"}]}"#,
    )[0];
    assert_eq!(msg["role"], "assistant");
    assert_eq!(msg["tool_calls"].as_array().unwrap().len(), 2);
    assert_eq!(
        msg["tool_calls"][0],
        json!({"id":"c1","type":"function","function":{"name":"alpha","arguments":"{}"}})
    );
}

// go: internal/translator/responses_request_test.go::TestResponsesToChatRequest_NamelessToolCallSkipped
#[test]
fn responses_nameless_tool_call_skipped() {
    let calls = &messages(
        r#"{"input":[{"type":"function_call","call_id":"c1","name":"  ","arguments":"{}"}]}"#,
    )[0]["tool_calls"];
    assert!(calls.as_array().unwrap().is_empty());
}

// go: internal/translator/responses_request_test.go::TestResponsesToChatRequest_ToolResultBecomesToolMessage
#[test]
fn responses_tool_result_becomes_tool_message() {
    let msg = &messages(
        r#"{"input":[{"type":"function_call","call_id":"c1","name":"alpha","arguments":"{}"},{"type":"function_call_output","call_id":"c1","output":"42"}]}"#,
    )[1];
    assert_eq!(
        msg,
        &json!({"role":"tool","tool_call_id":"c1","content":"42"})
    );
}

// go: internal/translator/responses_request_test.go::TestResponsesToChatRequest_ObjectToolOutputIsStringified
#[test]
fn responses_object_tool_output_stringified() {
    assert_eq!(
        messages(
            r#"{"input":[{"type":"function_call_output","call_id":"c1","output":{"ok":true}}]}"#
        )[0]["content"],
        "{\"ok\":true}"
    );
}

// go: internal/translator/responses_request_test.go::TestResponsesToChatRequest_CustomToolCallIsRecorded
#[test]
fn responses_custom_tool_call_recorded() {
    let (_, value, custom) = convert(
        r#"{"input":[{"type":"custom_tool_call","call_id":"c1","name":"exec","input":"ls -la"}]}"#,
    );
    assert_eq!(custom, ["exec"]);
    assert!(value.get("_customToolNames").is_none());
    assert_eq!(
        value["messages"][0]["tool_calls"][0]["function"]["arguments"],
        "{\"input\":\"ls -la\"}"
    );
}

// go: internal/translator/responses_request_test.go::TestResponsesToChatRequest_ReasoningAttachesToFollowingAssistant
#[test]
fn responses_reasoning_attaches_to_following_assistant() {
    let msg = &messages(
        r#"{"input":[{"type":"reasoning","summary":[{"type":"summary_text","text":"thinking hard"}],"encrypted_content":"blob"},{"type":"function_call","call_id":"c1","name":"alpha","arguments":"{}"}]}"#,
    )[0];
    assert_eq!(msg["reasoning_content"], "thinking hard");
    assert_eq!(msg["encrypted_content"], "blob");
}

// go: internal/translator/responses_request_test.go::TestResponsesToChatRequest_ReasoningTextDoesNotLeakIntoUserTurn
#[test]
fn responses_reasoning_does_not_leak_into_user_turn() {
    let msg = &messages(
        r#"{"input":[{"type":"reasoning","summary":[{"type":"summary_text","text":"thinking"}]},{"type":"message","role":"user","content":"next question"}]}"#,
    )[0];
    assert_eq!(msg["role"], "user");
    assert!(msg.get("reasoning_content").is_none());
}

// go: internal/translator/responses_request_test.go::TestResponsesToChatRequest_EncryptedContentAloneIsNotVisibleText
#[test]
fn responses_encrypted_content_is_not_visible_reasoning() {
    let msg = &messages(
        r#"{"input":[{"type":"reasoning","encrypted_content":"blob"},{"type":"message","role":"assistant","content":"answer"}]}"#,
    )[0];
    assert!(msg.get("reasoning_content").is_none());
    assert_eq!(msg["encrypted_content"], "blob");
}

// go: internal/translator/responses_request_test.go::TestResponsesToChatRequest_MultipleReasoningItemsJoin
#[test]
fn responses_multiple_reasoning_items_join() {
    assert_eq!(
        messages(
            r#"{"input":[{"type":"reasoning","summary":[{"type":"summary_text","text":"first"}]},{"type":"reasoning","summary":[{"type":"summary_text","text":"second"}]},{"type":"message","role":"assistant","content":"answer"}]}"#
        )[0]["reasoning_content"],
        "first\nsecond"
    );
}

// go: internal/translator/responses_request_test.go::TestResponsesToChatRequest_FunctionToolConverted
#[test]
fn responses_function_tool_converted() {
    let (_, value, _) = convert(
        r#"{"input":"hi","tools":[{"type":"function","name":"get_weather","description":"look it up","parameters":{"type":"object","properties":{"city":{"type":"string"}}},"strict":true}]}"#,
    );
    let function = &value["tools"][0]["function"];
    assert_eq!(function["name"], "get_weather");
    assert_eq!(function["description"], "look it up");
    assert_eq!(function["strict"], true);
}

// go: internal/translator/responses_request_test.go::TestResponsesToChatRequest_HostedToolWithoutNameDropped
#[test]
fn responses_hosted_tool_without_name_dropped() {
    let (_, value, _) = convert(
        r#"{"input":"hi","tools":[{"type":"request_user_input"},{"type":"function","name":"alpha","parameters":{"type":"object"}}]}"#,
    );
    assert_eq!(value["tools"].as_array().unwrap().len(), 1);
}

// go: internal/translator/responses_request_test.go::TestResponsesToChatRequest_ObjectSchemaGainsProperties
#[test]
fn responses_object_schema_gains_properties() {
    let (_, value, _) = convert(
        r#"{"input":"hi","tools":[{"type":"function","name":"alpha","parameters":{"type":"object"}}]}"#,
    );
    assert_eq!(
        value["tools"][0]["function"]["parameters"]["properties"],
        json!({})
    );
}

// go: internal/translator/responses_request_test.go::TestResponsesToChatRequest_CustomToolBecomesInputFunction
#[test]
fn responses_custom_tool_becomes_input_function() {
    let (_, value, custom) = convert(
        r#"{"input":"hi","tools":[{"type":"custom","name":"exec","description":"run a program","format":{"syntax":"js","definition":"// js"}}]}"#,
    );
    assert_eq!(custom, ["exec"]);
    let function = &value["tools"][0]["function"];
    assert_eq!(function["name"], "exec");
    assert!(function.get("type").is_none());
    assert_eq!(function["description"], "run a program\n\njs\n// js");
    assert!(function["parameters"]["properties"]["input"].is_object());
}

// go: internal/translator/responses_request_test.go::TestResponsesToChatRequest_AlreadyChatToolPassedThrough
#[test]
fn responses_already_chat_tool_passed_through() {
    let (_, value, _) = convert(
        r#"{"input":"hi","tools":[{"type":"function","function":{"name":"alpha","description":"already chat shaped"}}]}"#,
    );
    assert_eq!(
        value["tools"][0],
        json!({"type":"function","function":{"name":"alpha","description":"already chat shaped"}})
    );
}

// go: internal/translator/responses_request_test.go::TestResponsesToChatRequest_AdditionalToolsMerged
#[test]
fn responses_additional_tools_merged() {
    let (_, value, _) = convert(
        r#"{"input":[{"type":"additional_tools","tools":[{"type":"function","name":"from_input","parameters":{"type":"object"}}]},{"type":"message","role":"user","content":"hi"}],"tools":[{"type":"function","name":"from_body","parameters":{"type":"object"}}]}"#,
    );
    assert_eq!(value["tools"][0]["function"]["name"], "from_body");
    assert_eq!(value["tools"][1]["function"]["name"], "from_input");
}

// go: internal/translator/responses_request_test.go::TestResponsesToChatRequest_NoToolsLeavesFieldAbsent
#[test]
fn responses_no_tools_leaves_field_absent() {
    assert!(convert(r#"{"input":"hi"}"#).1.get("tools").is_none());
}

// go: internal/translator/responses_request_test.go::TestResponsesToChatRequest_HostedWebSearchChoiceRelaxesToAuto
#[test]
fn responses_hosted_web_search_choice_relaxes_to_auto() {
    let (_, value, _) = convert(
        r#"{"input":"hi","tools":[{"type":"web_search"},{"type":"function","name":"get_weather","parameters":{"type":"object"}}],"tool_choice":{"type":"web_search"}}"#,
    );
    assert_eq!(value["tool_choice"], "auto");
    assert_eq!(value["tools"].as_array().unwrap().len(), 1);
}

// go: internal/translator/responses_request_test.go::TestResponsesToChatRequest_FunctionChoicePassesThrough
#[test]
fn responses_function_choice_passes_through() {
    let (_, value, _) = convert(
        r#"{"input":"hi","tools":[{"type":"function","name":"get_weather","parameters":{"type":"object"}}],"tool_choice":{"type":"function","name":"get_weather"}}"#,
    );
    assert_eq!(
        value["tool_choice"],
        json!({"type":"function","name":"get_weather"})
    );
}
