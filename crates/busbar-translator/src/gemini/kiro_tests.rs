use super::kiro::{KiroTranslateOptions, openai_to_kiro};
use serde_json::json;

fn opts() -> KiroTranslateOptions {
    KiroTranslateOptions {
        model: "m".into(),
        profile_arn: String::new(),
        content_prefix: String::new(),
    }
}
#[test]
fn kiro_envelope_keeps_system_context_images_and_origin() {
    let body = json!({"messages":[{"role":"system","content":"rules"},{"role":"user","content":[{"type":"text","text":"inspect"},{"type":"image_url","image_url":{"url":"data:image/png;base64,AAAA"}}]}]});
    let out = openai_to_kiro(&body, &opts()).unwrap();
    let user = &out["conversationState"]["currentMessage"]["userInputMessage"];
    let content = user["content"].as_str().unwrap();
    assert!(content.contains("<instructions>"));
    assert!(content.contains("inspect"));
    assert!(content.contains("[Context: Current time is"));
    assert_eq!(user["origin"], "AI_EDITOR");
    assert_eq!(user["images"][0]["format"], "png");
    assert_eq!(user["images"][0]["source"]["bytes"], "AAAA");
}
#[test]
fn kiro_tool_pairing_adds_error_for_missing_result_and_filters_strays() {
    let body = json!({"messages":[{"role":"user","content":"start"},{"role":"assistant","tool_calls":[{"id":"c1","function":{"name":"one","arguments":"{}"}},{"id":"c2","function":{"name":"two","arguments":"{}"}}]},{"role":"user","content":"next"}]});
    let out = openai_to_kiro(&body, &opts()).unwrap();
    let result = out["conversationState"]["currentMessage"]
        .pointer("/userInputMessage/userInputMessageContext/toolResults")
        .unwrap()
        .as_array()
        .unwrap();
    assert_eq!(result.len(), 2);
    assert_eq!(result[0]["status"], "error");
    let stray = json!({"messages":[{"role":"tool","tool_call_id":"stray","content":"bad"},{"role":"user","content":"next"}]});
    let out = openai_to_kiro(&stray, &opts()).unwrap();
    let current = &out["conversationState"]["currentMessage"]["userInputMessage"];
    assert!(current.get("userInputMessageContext").is_none());
}
#[test]
fn kiro_tool_catalog_sanitizes_names_schema_and_deduplicates() {
    let body = json!({"messages":[{"role":"user","content":"run"}],"tools":[{"type":"function","function":{"name":"bad name","description":"tool","parameters":{"type":"array","additionalProperties":false,"properties":{"x":{"type":"string","additionalProperties":false}},"required":["x","ghost","x"]}}}]});
    let out = openai_to_kiro(&body, &opts()).unwrap();
    let spec=out.pointer("/conversationState/currentMessage/userInputMessage/userInputMessageContext/tools/0/toolSpecification").unwrap();
    assert_eq!(spec["name"], "bad_name");
    assert_eq!(spec["inputSchema"]["json"]["type"], "object");
    assert_eq!(spec["inputSchema"]["json"]["required"], json!(["x"]));
    assert!(
        spec["inputSchema"]["json"]
            .get("additionalProperties")
            .is_none()
    );
}

use super::kiro::{EMPTY_USER_PLACEHOLDER, TOOL_RESULTS_PLACEHOLDER, repair_tool_pairing};
use super::kiro_content::{merge_consecutive_users, new_uuid};
use super::kiro_tools::{TOOL_NAME_MAX_LENGTH, normalize_root_schema, unique_tool_name};
use serde_json::Value;
use std::collections::HashSet;

fn model_opts(model: &str) -> KiroTranslateOptions {
    KiroTranslateOptions {
        model: model.into(),
        ..Default::default()
    }
}

fn translate(body: Value, model: &str) -> Value {
    openai_to_kiro(&body, &model_opts(model)).expect("kiro translation")
}

fn current(out: &Value) -> &Value {
    &out["conversationState"]["currentMessage"]["userInputMessage"]
}

// go: internal/translator/kiro_test.go::TestOpenAIToKiro_BuildsConversationState
#[test]
fn builds_conversation_state() {
    let out = translate(
        json!({"model":"kr/claude-sonnet-4.5","messages":[{"role":"user","content":"hi"}],"max_tokens":1024,"stream":false}),
        "claude-sonnet-4.5",
    );
    assert!(
        out.get("systemPrompt").is_none(),
        "top-level systemPrompt must not be present"
    );
    let state = &out["conversationState"];
    assert_eq!(state["chatTriggerType"], "MANUAL");
    assert!(state["conversationId"].is_string());
    let input = current(&out);
    assert_eq!(input["modelId"], "claude-sonnet-4.5");
    assert_eq!(input["origin"], "AI_EDITOR");
    let content = input["content"].as_str().unwrap();
    assert!(content.contains("hi"), "{content}");
    assert!(
        content.contains("[Context: Current time is"),
        "time context must sit inside the user turn: {content}"
    );
    assert_eq!(out["inferenceConfig"]["maxTokens"], 32000);
}

// go: internal/translator/kiro_test.go::TestOpenAIToKiro_SystemBecomesInstructionsInUserTurn
#[test]
fn system_becomes_instructions_in_user_turn() {
    let out = translate(
        json!({"messages":[{"role":"system","content":"You are terse."},{"role":"user","content":"hello"}]}),
        "claude-sonnet-4.5",
    );
    let content = current(&out)["content"].as_str().unwrap();
    assert!(
        content.contains("<instructions>") && content.contains("You are terse."),
        "{content}"
    );
}

// go: internal/translator/kiro_test.go::TestOpenAIToKiro_MultiTurnHistoryAlternates
#[test]
fn multi_turn_history_alternates() {
    let out = translate(
        json!({"messages":[
            {"role":"system","content":"sys"},{"role":"user","content":"first"},
            {"role":"assistant","content":"answer1"},{"role":"user","content":"second"}]}),
        "m",
    );
    let history = out["conversationState"]["history"].as_array().unwrap();
    assert!(!history.is_empty(), "expected history turns");
    assert!(
        current(&out)["content"]
            .as_str()
            .unwrap()
            .contains("second")
    );
    let mut previous_user = false;
    for turn in history {
        let is_user = turn.get("userInputMessage").is_some();
        assert!(
            !(is_user && previous_user),
            "history has consecutive user turns"
        );
        previous_user = is_user;
        if is_user {
            assert_eq!(turn["userInputMessage"]["modelId"], "m");
        }
    }
}

// go: internal/translator/kiro_test.go::TestOpenAIToKiro_ToolCallsAndResults
#[test]
fn tool_calls_and_results() {
    let out = translate(
        json!({"messages":[
            {"role":"user","content":"weather?"},
            {"role":"assistant","content":"","tool_calls":[{"id":"call_1","type":"function","function":{"name":"get_weather","arguments":"{\"city\":\"NYC\"}"}}]},
            {"role":"tool","tool_call_id":"call_1","content":"sunny"}]}),
        "m",
    );
    let uses = out["conversationState"]["history"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|h| {
            h.pointer("/assistantResponseMessage/toolUses")
                .and_then(Value::as_array)
                .filter(|u| !u.is_empty())
        })
        .expect("an assistant turn carrying toolUses in history");
    assert_eq!(uses[0]["name"], "get_weather");
    assert_eq!(uses[0]["toolUseId"], "call_1");
    assert_eq!(
        uses[0]["input"]["city"], "NYC",
        "tool input must be parsed from the arguments JSON"
    );
    let results = current(&out)["userInputMessageContext"]["toolResults"]
        .as_array()
        .unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["toolUseId"], "call_1");
}

// go: internal/translator/kiro_test.go::TestOpenAIToKiro_ImageBecomesKiroBlock
#[test]
fn image_becomes_kiro_block() {
    let out = translate(
        json!({"messages":[{"role":"user","content":[
            {"type":"text","text":"what is this?"},
            {"type":"image_url","image_url":{"url":"data:image/png;base64,AAAA"}}]}]}),
        "m",
    );
    let images = current(&out)["images"].as_array().unwrap();
    assert_eq!(images.len(), 1);
    assert_eq!(images[0]["format"], "png");
    assert_eq!(images[0]["source"]["bytes"], "AAAA");
}

// go: internal/translator/kiro_test.go::TestOpenAIToKiro_ProfileArnOnlyWhenProvided
#[test]
fn profile_arn_only_when_provided() {
    let body = json!({"messages":[{"role":"user","content":"hi"}]});
    let arn = "arn:aws:codewhisperer:us-east-1:1:profile/p";
    let with = openai_to_kiro(
        &body,
        &KiroTranslateOptions {
            model: "m".into(),
            profile_arn: arn.into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(with["profileArn"], arn);
    let without = translate(body, "m");
    assert!(
        without.get("profileArn").is_none(),
        "the default ARN is resolved by the executor"
    );
}

// go: internal/translator/kiro_test.go::TestOpenAIToKiro_TrailingAssistantKeepsToolPairing
#[test]
fn trailing_assistant_keeps_tool_pairing() {
    let out = translate(
        json!({"messages":[
            {"role":"user","content":"weather?"},
            {"role":"assistant","content":"","tool_calls":[{"id":"call_1","type":"function","function":{"name":"get_weather","arguments":"{}"}}]},
            {"role":"tool","tool_call_id":"call_1","content":"sunny"},
            {"role":"assistant","content":"all done"}]}),
        "m",
    );
    let mut turns: Vec<Value> = out["conversationState"]["history"]
        .as_array()
        .unwrap()
        .clone();
    turns.push(json!({"userInputMessage": current(&out).clone()}));
    let ids = |value: Option<&Value>, key: &str| -> Vec<String> {
        value
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|u| u[key].as_str().map(str::to_owned))
            .collect()
    };
    for (i, turn) in turns.iter().enumerate() {
        for id in ids(
            turn.pointer("/assistantResponseMessage/toolUses"),
            "toolUseId",
        ) {
            let next = turns
                .get(i + 1)
                .and_then(|t| t.pointer("/userInputMessage/userInputMessageContext/toolResults"));
            assert!(
                ids(next, "toolUseId").contains(&id),
                "turn {i} tool_use {id} has no tool_result in the next turn"
            );
        }
    }
}

// go: internal/translator/kiro_test.go::TestOpenAIToKiro_UnansweredToolCallGetsErrorResult
#[test]
fn unanswered_tool_call_gets_error_result() {
    let out = translate(
        json!({"messages":[
            {"role":"user","content":"weather?"},
            {"role":"assistant","content":"","tool_calls":[{"id":"call_1","type":"function","function":{"name":"get_weather","arguments":"{}"}}]},
            {"role":"user","content":"never mind"}]}),
        "m",
    );
    let mut turns: Vec<Value> = out["conversationState"]["history"]
        .as_array()
        .unwrap()
        .clone();
    turns.push(json!({"userInputMessage": current(&out).clone()}));
    let mut checked = false;
    for (i, turn) in turns.iter().enumerate() {
        let uses = turn
            .pointer("/assistantResponseMessage/toolUses")
            .and_then(Value::as_array);
        let Some(uses) = uses.filter(|u| !u.is_empty()) else {
            continue;
        };
        let results = turns[i + 1]
            .pointer("/userInputMessage/userInputMessageContext/toolResults")
            .and_then(Value::as_array)
            .unwrap();
        assert_eq!(results.len(), uses.len(), "turn {i}");
        assert_eq!(
            (&results[0]["toolUseId"], &results[0]["status"]),
            (&json!("call_1"), &json!("error"))
        );
        checked = true;
    }
    assert!(checked, "no assistant turn carried toolUses");
}

// go: internal/translator/kiro_test.go::TestRepairKiroToolPairing
#[test]
fn repair_kiro_tool_pairing() {
    let asst = |content: &str, uses: &[&str]| {
        let mut arm = json!({"content": content});
        if !uses.is_empty() {
            arm["toolUses"] = uses
                .iter()
                .map(|id| json!({"toolUseId": id, "name": "T", "input": {}}))
                .collect();
        }
        json!({"assistantResponseMessage": arm})
    };
    let user = |content: &str, results: &[&str]| {
        let mut input = json!({"content": content, "modelId": "m"});
        if !results.is_empty() {
            input["userInputMessageContext"] = json!({"toolResults": results.iter().map(|id| json!({"toolUseId": id, "status": "success"})).collect::<Vec<_>>()});
        }
        json!({"userInputMessage": input})
    };
    let result_ids = |turn: &Value| -> Vec<String> {
        turn.pointer("/userInputMessage/userInputMessageContext/toolResults")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|r| r["toolUseId"].as_str().unwrap().to_owned())
            .collect()
    };
    let turns = vec![
        user("hi", &[]),
        asst("", &["a1", "a2"]),
        asst("assistant again", &[]), // no user turn in between
        user("thanks", &["ghost"]),   // result that answers nothing
        asst("", &["b1"]),
        user("ok", &["b1", "stray"]),
    ];
    let got = repair_tool_pairing(turns.clone());
    assert_eq!(
        got.len(),
        turns.len() + 1,
        "expected one inserted user turn"
    );
    let inserted = result_ids(&got[2]);
    assert!(
        inserted.len() == 2 && inserted.iter().all(|id| !id.is_empty()),
        "{inserted:?}"
    );
    assert_eq!(
        got[2]["userInputMessage"]["content"],
        TOOL_RESULTS_PLACEHOLDER
    );
    assert!(
        result_ids(&got[4]).is_empty(),
        "a toolResult answering nothing must be dropped"
    );
    assert_eq!(
        result_ids(&got[6]),
        ["b1"],
        "stray result must be dropped and b1 kept"
    );
    assert_eq!(got[0]["userInputMessage"]["content"], "hi");
}

// go: internal/translator/kiro_test.go::TestOpenAIToKiro_EmptyUserTurnGetsPlaceholder
#[test]
fn empty_user_turn_gets_placeholder() {
    let out = translate(json!({"messages":[{"role":"user","content":""}]}), "m");
    let content = current(&out)["content"].as_str().unwrap();
    assert!(content.contains(EMPTY_USER_PLACEHOLDER), "{content}");
}

// go: internal/translator/kiro_thinking_test.go::TestOpenAIToKiro_CarriesThinkingFields
#[test]
fn carries_thinking_fields() {
    let out = translate(
        json!({"model":"claude-opus-5","messages":[{"role":"user","content":"hi"}],
               "additionalModelRequestFields":{"thinking":{"type":"enabled","budget_tokens":24576}}}),
        "claude-opus-5",
    );
    let thinking = &out["additionalModelRequestFields"]["thinking"];
    assert_eq!(
        (&thinking["type"], &thinking["budget_tokens"]),
        (&json!("enabled"), &json!(24576))
    );
    let untouched = translate(
        json!({"model":"claude-opus-5","messages":[{"role":"user","content":"hi"}]}),
        "claude-opus-5",
    );
    assert!(
        untouched.get("additionalModelRequestFields").is_none(),
        "no client effort, no key"
    );
}

fn tool_specs(out: &Value) -> Option<&Vec<Value>> {
    current(out)
        .pointer("/userInputMessageContext/tools")
        .and_then(Value::as_array)
}

// go: internal/translator/kiro_tools_test.go::TestOpenAIToKiro_AttachesToolSpecsToLastUserTurn
#[test]
fn attaches_tool_specs_to_last_user_turn() {
    let out = translate(
        json!({"model":"claude-sonnet-4.5",
            "messages":[{"role":"system","content":"be brief"},{"role":"user","content":"weather in Jakarta?"}],
            "tools":[{"type":"function","function":{"name":"get_weather","description":"Get current weather",
                "parameters":{"type":"object","properties":{"city":{"type":"string"},"unit":{"type":"string"}},
                    "required":["city"],"additionalProperties":false}}}]}),
        "claude-sonnet-4.5",
    );
    let specs = tool_specs(&out).expect("tool specs on the last user turn");
    assert_eq!(specs.len(), 1);
    let spec = &specs[0]["toolSpecification"];
    assert_eq!(spec["name"], "get_weather");
    assert_eq!(spec["description"], "Get current weather");
    let schema = &spec["inputSchema"]["json"];
    assert_eq!(schema["type"], "object");
    assert!(schema["properties"].get("city").is_some(), "{schema}");
    assert!(
        schema.get("additionalProperties").is_none(),
        "additionalProperties must be stripped: {schema}"
    );
    assert_eq!(schema["required"], json!(["city"]));
}

// go: internal/translator/kiro_tools_test.go::TestOpenAIToKiro_ToolResultsStillTravel
#[test]
fn tool_results_still_travel() {
    let out = translate(
        json!({"model":"claude-sonnet-4.5","messages":[
            {"role":"user","content":"weather?"},
            {"role":"assistant","content":"","tool_calls":[{"id":"call_1","type":"function","function":{"name":"get_weather","arguments":"{\"city\":\"Jakarta\"}"}}]},
            {"role":"tool","tool_call_id":"call_1","content":"31C, humid"}],
            "tools":[{"type":"function","function":{"name":"get_weather","parameters":{"type":"object","properties":{"city":{"type":"string"}}}}}]}),
        "claude-sonnet-4.5",
    );
    assert_eq!(
        tool_specs(&out).map(Vec::len),
        Some(1),
        "catalogue missing from the last user turn"
    );
    let results = current(&out)["userInputMessageContext"]["toolResults"]
        .as_array()
        .unwrap();
    assert!(
        !results.is_empty(),
        "tool results were dropped when the catalogue was attached"
    );
}

// go: internal/translator/kiro_tools_test.go::TestOpenAIToKiro_NoToolsNoContext
#[test]
fn no_tools_no_context() {
    let out = translate(
        json!({"model":"claude-sonnet-4.5","messages":[{"role":"user","content":"hi"}]}),
        "claude-sonnet-4.5",
    );
    assert!(
        tool_specs(&out).is_none(),
        "a body without tools must not grow an empty catalogue"
    );
}

// go: internal/translator/kiro_tools_test.go::TestKiroNormalizeRootSchema
#[test]
fn kiro_normalize_root_schema() {
    let schema = json!({"type":"object","properties":{"a":{"type":"string"}},"required":["a","ghost","a"],"additionalProperties":false});
    let got = normalize_root_schema(schema.as_object());
    assert_eq!(got["type"], "object");
    assert!(got.get("additionalProperties").is_none());
    assert_eq!(
        got["required"],
        json!(["a"]),
        "only declared, de-duplicated names survive"
    );

    let empty = normalize_root_schema(json!({"required":[]}).as_object());
    assert!(
        empty["properties"].is_object(),
        "properties must be defaulted: {empty}"
    );
    assert!(
        empty.get("required").is_none(),
        "empty required must be dropped: {empty}"
    );
}

// go: internal/translator/kiro_tools_test.go::TestKiroUniqueToolName
#[test]
fn kiro_unique_tool_name() {
    let mut used = HashSet::new();
    assert_eq!(unique_tool_name("weird name!", 0, &mut used), "weird_name");
    assert_eq!(
        unique_tool_name("weird name!", 0, &mut used),
        "weird_name_2"
    );
    assert_eq!(unique_tool_name("__", 3, &mut used), "tool_4");
    assert_eq!(
        unique_tool_name(&"a".repeat(80), 0, &mut used).len(),
        TOOL_NAME_MAX_LENGTH
    );
}

// go: internal/translator/tool_schema_test.go::TestMergeKiroConsecutiveUsers_AndUUID
#[test]
fn merge_kiro_consecutive_users_and_uuid() {
    assert_eq!(new_uuid().len(), 36);
    let history = vec![
        json!({"userInputMessage":{"content":"first","userInputMessageContext":{"tools":["t1"]}}}),
        json!({"userInputMessage":{"content":"second","userInputMessageContext":{"tools":["t2"]}}}),
    ];
    let merged = merge_consecutive_users(history);
    assert_eq!(merged.len(), 1, "expected 1 merged user turn");
    assert_eq!(merged[0]["userInputMessage"]["content"], "first\n\nsecond");
    assert_eq!(
        merged[0]["userInputMessage"]["userInputMessageContext"]["tools"],
        json!(["t1", "t2"])
    );
}
