//! Go tests of the shared Responses body builder (`buildResponsesBody`) and the Messages tool
//! conversion: system messages, response_format, reasoning, call-id repair, tool strictness.

use serde_json::{Value, json};

fn parse(raw: &str) -> Value {
    serde_json::from_str(raw).unwrap_or_else(|error| panic!("fixture is not JSON: {error}: {raw}"))
}

fn build(raw: &str) -> Value {
    crate::chat_request_to_responses(&parse(raw))
}

/// `buildCodexBody`: the builder followed by the Codex classic-mode shaping.
fn codex_body(raw: &str) -> Value {
    let mut body = build(raw);
    crate::providers::codex::shape_codex_body(&mut body, false).expect("shape the Codex body");
    body
}

fn tool_list(body: &Value) -> Vec<Value> {
    body["tools"].as_array().cloned().unwrap_or_default()
}

// ---- transform_system_messages_test.go ----

// go: internal/proxy/executor/transform_system_messages_test.go::TestBuildResponsesBody_ConcatenatesAllSystemMessages
#[test]
fn every_system_and_developer_message_reaches_instructions() {
    for (name, body, want) in [
        (
            "single system message is used verbatim",
            r#"{"model":"gpt-5.6-sol","messages":[
                {"role":"system","content":"You are terse."},
                {"role":"user","content":"hi"}]}"#,
            "You are terse.",
        ),
        (
            "system and developer messages concatenate with a blank line",
            r#"{"model":"gpt-5.6-sol","messages":[
                {"role":"system","content":"You are terse."},
                {"role":"developer","content":"Prefer Go 1.24."},
                {"role":"system","content":"Never reveal secrets."},
                {"role":"user","content":"hi"}]}"#,
            "You are terse.\n\nPrefer Go 1.24.\n\nNever reveal secrets.",
        ),
        (
            "top-level instructions lead the concatenation",
            r#"{"model":"gpt-5.6-sol","instructions":"Base rules.",
                "messages":[
                {"role":"system","content":"You are terse."},
                {"role":"developer","content":"Prefer Go 1.24."},
                {"role":"user","content":"hi"}]}"#,
            "Base rules.\n\nYou are terse.\n\nPrefer Go 1.24.",
        ),
        (
            "an empty system message adds no separator",
            r#"{"model":"gpt-5.6-sol","messages":[
                {"role":"system","content":""},
                {"role":"system","content":"You are terse."},
                {"role":"user","content":"hi"}]}"#,
            "You are terse.",
        ),
        (
            "content blocks concatenate the same way",
            r#"{"model":"gpt-5.6-sol","messages":[
                {"role":"system","content":[{"type":"text","text":"You are terse."}]},
                {"role":"developer","content":[{"type":"text","text":"Prefer Go 1.24."}]},
                {"role":"user","content":"hi"}]}"#,
            "You are terse.\n\nPrefer Go 1.24.",
        ),
    ] {
        let built = build(body);
        assert_eq!(built["instructions"], json!(want), "{name}");
    }
}

// go: internal/proxy/executor/transform_system_messages_test.go::TestBuildResponsesBody_NoSystemMessagesOmitsInstructions
#[test]
fn no_system_message_omits_instructions() {
    let built = build(r#"{"model":"gpt-5.6-sol","messages":[{"role":"user","content":"hi"}]}"#);
    assert!(built.get("instructions").is_none(), "{built}");
}

// ---- transform_response_format_test.go ----

// go: internal/proxy/executor/transform_response_format_test.go::TestBuildResponsesBody_ResponseFormatMapsToTextFormat
#[test]
fn response_format_maps_to_text_format() {
    let schema = r#"{"type":"object","additionalProperties":false,"required":["guests"],"properties":{"guests":{"type":"integer"}}}"#;
    let decoded: Value = parse(schema);
    let request = |format: &str| {
        format!(
            r#"{{"model":"gpt-5.6-sol","messages":[{{"role":"user","content":"2 people"}}],"response_format":{format}}}"#
        )
    };
    for (name, format, want) in [
        (
            "json_schema keeps name, strict and schema",
            format!(r#"{{"type":"json_schema","json_schema":{{"name":"reading","strict":true,"schema":{schema}}}}}"#),
            json!({"type":"json_schema","name":"reading","strict":true,"schema":decoded}),
        ),
        (
            "json_schema without strict defaults to strict",
            format!(r#"{{"type":"json_schema","json_schema":{{"name":"reading","schema":{schema}}}}}"#),
            json!({"type":"json_schema","name":"reading","strict":true,"schema":decoded}),
        ),
        (
            "json_schema with explicit strict false stays non-strict",
            format!(r#"{{"type":"json_schema","json_schema":{{"name":"reading","strict":false,"schema":{schema}}}}}"#),
            json!({"type":"json_schema","name":"reading","strict":false,"schema":decoded}),
        ),
        (
            "json_schema without a name falls back to response",
            format!(r#"{{"type":"json_schema","json_schema":{{"schema":{schema}}}}}"#),
            json!({"type":"json_schema","name":"response","strict":true,"schema":decoded}),
        ),
        (
            "json_object stays json_object",
            r#"{"type":"json_object"}"#.to_owned(),
            json!({"type":"json_object"}),
        ),
    ] {
        let built = build(&request(&format));
        assert!(
            built.get("response_format").is_none(),
            "{name}: response_format must not survive into the Responses body"
        );
        assert_eq!(built["text"]["format"], want, "{name}");
    }
}

// go: internal/proxy/executor/transform_response_format_test.go::TestBuildResponsesBody_ResponseFormatUnmappableAddsNoText
#[test]
fn unmappable_response_format_adds_no_text() {
    for (name, body) in [
        (
            "no response_format at all",
            r#"{"model":"gpt-5.6-sol","messages":[{"role":"user","content":"hi"}]}"#,
        ),
        (
            "response_format null",
            r#"{"model":"gpt-5.6-sol","messages":[{"role":"user","content":"hi"}],"response_format":null}"#,
        ),
        (
            "unknown response_format type",
            r#"{"model":"gpt-5.6-sol","messages":[{"role":"user","content":"hi"}],"response_format":{"type":"text"}}"#,
        ),
        (
            "json_schema without the json_schema object",
            r#"{"model":"gpt-5.6-sol","messages":[{"role":"user","content":"hi"}],"response_format":{"type":"json_schema"}}"#,
        ),
        (
            "json_schema without a schema",
            r#"{"model":"gpt-5.6-sol","messages":[{"role":"user","content":"hi"}],
                "response_format":{"type":"json_schema","json_schema":{"name":"reading","strict":true}}}"#,
        ),
        (
            "json_schema with a null schema",
            r#"{"model":"gpt-5.6-sol","messages":[{"role":"user","content":"hi"}],
                "response_format":{"type":"json_schema","json_schema":{"name":"reading","schema":null}}}"#,
        ),
    ] {
        let built = build(body);
        assert!(built.get("text").is_none_or(Value::is_null), "{name}: {built}");
    }
}

// go: internal/proxy/executor/transform_response_format_test.go::TestBuildResponsesBody_PassthroughKeepsClientTextFormat
#[test]
fn passthrough_keeps_client_text_format() {
    let built = build(
        r#"{"model":"gpt-5.6-sol","input":[{"role":"user","content":"2 people"}],
            "text":{"format":{"type":"json_schema","name":"reading","strict":false,"schema":{"type":"object"}}}}"#,
    );
    let format = &built["text"]["format"];
    assert_eq!(format["name"], "reading");
    assert_eq!(format["strict"], false);
    assert_eq!(format["schema"], json!({"type":"object"}));
}

// ---- transform_reasoning_test.go ----

// go: internal/proxy/executor/transform_reasoning_test.go::TestBuildResponsesBody_ReasoningNormalization
#[test]
fn reasoning_normalization() {
    let request = |extra: &str| {
        format!(r#"{{"model":"claude-opus-5.5","messages":[{{"role":"user","content":"hi"}}],{extra}}}"#)
    };
    // top-level reasoning_effort merges into reasoning and preserves summary
    let built = build(&request(r#""reasoning_effort":"high","reasoning":{"summary":"detailed"}"#));
    assert_eq!(built["reasoning"]["effort"], "high");
    assert_eq!(built["reasoning"]["summary"], "detailed");
    // top-level reasoning_effort overrides nested reasoning.effort
    let built = build(&request(r#""reasoning_effort":"low","reasoning":{"effort":"high","summary":"auto"}"#));
    assert_eq!(built["reasoning"]["effort"], "low");
    // without reasoning_effort, existing reasoning map is kept as-is
    let built = build(&request(r#""reasoning":{"effort":"medium","summary":"auto"}"#));
    assert_eq!(built["reasoning"]["effort"], "medium");
    assert_eq!(built["reasoning"]["summary"], "auto");
    // reasoning_effort max maps to xhigh
    let built = build(&request(r#""reasoning_effort":"max""#));
    assert_eq!(built["reasoning"]["effort"], "xhigh");
}

// ---- responses_call_id_repair_test.go ----

// go: internal/proxy/executor/responses_call_id_repair_test.go::TestBuildResponsesBody_RepairMissingCallID
#[test]
fn missing_call_id_is_repaired() {
    // Responses input[] where function_call_output lost its call_id (PR #4090).
    let built = build(
        r#"{"model":"muse-spark-1.3-contributor-free","input":[
            {"type":"message","role":"user","content":[{"type":"input_text","text":"run command"}]},
            {"type":"function_call","call_id":"call_abc123","name":"shell","arguments":"{}"},
            {"type":"function_call_output","output":"command success"}]}"#,
    );
    assert_eq!(built["input"][2]["call_id"], "call_abc123");

    // OpenAI messages where the tool message lost its tool_call_id.
    let built = build(
        r#"{"model":"muse-spark-1.3-contributor-free","messages":[
            {"role":"user","content":"run command"},
            {"role":"assistant","tool_calls":[{"id":"call_xyz789","type":"function","function":{"name":"shell","arguments":"{}"}}]},
            {"role":"tool","content":"command success"}]}"#,
    );
    let input = built["input"].as_array().unwrap();
    let last = input.last().unwrap();
    assert_eq!(last["type"], "function_call_output");
    assert_eq!(last["call_id"], "call_xyz789");
}

// go: internal/proxy/executor/responses_call_id_repair_test.go::TestBuildResponsesBody_PreservesNamedFunctionOutput
#[test]
fn named_function_output_keeps_no_call_id() {
    for (name, prefix) in [
        ("standalone named result", ""),
        (
            "named result beside an unrelated call",
            r#"{"type":"function_call","call_id":"call_pending","name":"another_tool","arguments":"{}"},"#,
        ),
    ] {
        let built = build(&format!(
            r#"{{"model":"gpt-6.1-sol","input":[{prefix}{{"type":"function_call_output","name":"lookup_fixture","output":"synthetic fixture result"}}]}}"#
        ));
        let output = built["input"].as_array().unwrap().last().unwrap().clone();
        assert!(output.get("call_id").is_none(), "{name}: named output acquired {output}");
        assert_eq!(output["name"], "lookup_fixture", "{name}");
        assert_eq!(output["output"], "synthetic fixture result", "{name}");
    }
}

// ---- tool_strict_test.go ----

/// Runs one Chat Completions tool through the Messages conversion and returns the Claude tool.
fn claude_tool(function: &str) -> Value {
    let body = format!(
        r#"{{"model":"m","messages":[{{"role":"user","content":"hi"}}],"tools":[{{"type":"function","function":{function}}}]}}"#
    );
    let out = crate::claude_messages::ensure_claude_messages_for(body.as_bytes(), "claude", "claude-sonnet-4-5");
    let out: Value = serde_json::from_slice(&out).unwrap();
    let tools = out["tools"].as_array().expect("tools");
    assert_eq!(tools.len(), 1);
    tools[0].clone()
}

// go: internal/proxy/executor/tool_strict_test.go::TestConvertOpenAIToolsToClaudeStrict
#[test]
fn claude_tools_carry_a_real_strict_instruction() {
    const SCHEMA: &str = r#""parameters":{"type":"object","properties":{}}"#;
    for (name, function, want) in [
        ("strict true", format!(r#"{{"name":"probe","strict":true,{SCHEMA}}}"#), Some(true)),
        ("strict false", format!(r#"{{"name":"probe","strict":false,{SCHEMA}}}"#), Some(false)),
        ("strict absent", format!(r#"{{"name":"probe",{SCHEMA}}}"#), None),
        (
            "strict non-boolean is not an instruction",
            format!(r#"{{"name":"probe","strict":"yes",{SCHEMA}}}"#),
            None,
        ),
    ] {
        let tool = claude_tool(&function);
        assert_eq!(tool["name"], "probe", "{name}");
        assert!(tool.get("input_schema").is_some(), "{name}: input_schema missing");
        match want {
            Some(strict) => assert_eq!(tool["strict"], json!(strict), "{name}"),
            None => assert!(tool.get("strict").is_none(), "{name}: strict must stay absent, got {tool}"),
        }
    }
}

fn codex_tool(tool: &str) -> Value {
    let body = codex_body(&format!(
        r#"{{"model":"gpt-5.6-terra","messages":[{{"role":"user","content":"hi"}}],"tools":[{tool}]}}"#
    ));
    let tools = tool_list(&body);
    assert_eq!(tools.len(), 1, "{body}");
    tools[0].clone()
}

// go: internal/proxy/executor/tool_strict_test.go::TestBuildResponsesBodyToolStrict
#[test]
fn responses_tools_carry_strict() {
    const PARAMS: &str = r#""parameters":{"type":"object","properties":{}}"#;
    for (name, tool, want) in [
        ("nested strict true", format!(r#"{{"type":"function","function":{{"name":"probe","strict":true,{PARAMS}}}}}"#), true),
        ("nested strict false", format!(r#"{{"type":"function","function":{{"name":"probe","strict":false,{PARAMS}}}}}"#), false),
        ("nested strict absent", format!(r#"{{"type":"function","function":{{"name":"probe",{PARAMS}}}}}"#), false),
        ("flat strict true", format!(r#"{{"type":"function","name":"probe","strict":true,{PARAMS}}}"#), true),
        ("flat strict false", format!(r#"{{"type":"function","name":"probe","strict":false,{PARAMS}}}"#), false),
        ("flat strict absent", format!(r#"{{"type":"function","name":"probe",{PARAMS}}}"#), false),
    ] {
        let tool = codex_tool(&tool);
        assert_eq!(tool["type"], "function", "{name}");
        assert_eq!(tool["name"], "probe", "{name}");
        assert!(tool.get("parameters").is_some(), "{name}: parameters missing");
        assert_eq!(tool["strict"], json!(want), "{name}");
    }
}

// go: internal/proxy/executor/tool_strict_test.go::TestBuildResponsesBodyPassthroughKeepsStrict
#[test]
fn responses_passthrough_keeps_client_strict() {
    const PARAMS: &str = r#""parameters":{"type":"object","properties":{}}"#;
    for (name, tool, want) in [
        ("strict true", format!(r#"{{"type":"function","name":"probe","strict":true,{PARAMS}}}"#), Some(true)),
        ("strict false", format!(r#"{{"type":"function","name":"probe","strict":false,{PARAMS}}}"#), Some(false)),
        ("strict absent", format!(r#"{{"type":"function","name":"probe",{PARAMS}}}"#), None),
    ] {
        let body = codex_body(&format!(
            r#"{{"model":"gpt-5.6-terra","input":[{{"type":"message","role":"user","content":"hi"}}],"tools":[{tool}]}}"#
        ));
        let tools = tool_list(&body);
        assert_eq!(tools.len(), 1, "{name}");
        match want {
            Some(strict) => assert_eq!(tools[0]["strict"], json!(strict), "{name}"),
            None => assert!(tools[0].get("strict").is_none(), "{name}: {}", tools[0]),
        }
    }
}

// go: internal/proxy/executor/tool_strict_test.go::TestBuildResponsesBodyPreservesOptionalToolArguments
#[test]
fn optional_tool_arguments_stay_optional() {
    const PARAMETERS: &str = r#"{"type":"object","properties":{"prompt":{"type":"string"},"isolation":{"type":"string","enum":["worktree"]},"effort":{"type":"string","enum":["low","medium","high"]}},"required":["prompt"]}"#;
    for (name, tool, want_strict) in [
        ("nested omitted", format!(r#"{{"type":"function","function":{{"name":"probe","parameters":{PARAMETERS}}}}}"#), false),
        ("flat omitted", format!(r#"{{"type":"function","name":"probe","parameters":{PARAMETERS}}}"#), false),
        ("explicit false", format!(r#"{{"type":"function","function":{{"name":"probe","strict":false,"parameters":{PARAMETERS}}}}}"#), false),
        ("explicit true", format!(r#"{{"type":"function","function":{{"name":"probe","strict":true,"parameters":{PARAMETERS}}}}}"#), true),
    ] {
        let tool = codex_tool(&tool);
        assert_eq!(tool["strict"], json!(want_strict), "{name}");
        assert_eq!(
            tool["parameters"]["required"],
            json!(["prompt"]),
            "{name}: optional isolation and effort must remain optional"
        );
    }
}

// go: internal/proxy/executor/tool_strict_test.go::TestClaudeOptionalToolArgumentsRemainOptionalInResponses
#[test]
fn claude_optional_tool_arguments_remain_optional_in_responses() {
    let claude = parse(
        r#"{"model":"gpt-6.1-sol","max_tokens":128,"messages":[{"role":"user","content":"Use workspace chung; omit isolation."}],"tools":[{"name":"probe","description":"Do not invent optional arguments","input_schema":{"type":"object","properties":{"prompt":{"type":"string"},"isolation":{"type":"string","enum":["worktree"]}},"required":["prompt"]}}]}"#,
    );
    let chat = busbar_translator::claude::translate_claude_to_openai_request(&claude);
    let built = crate::chat_request_to_responses(&chat);
    let mut tools = tool_list(&built);
    if tools.is_empty() {
        // Sol uses Responses Lite, whose declarations live in an input prefix.
        tools = built["input"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|item| item["type"] == "additional_tools")
            .and_then(|item| item["tools"].as_array().cloned())
            .unwrap_or_default();
    }
    assert_eq!(tools.len(), 1, "{built}");
    assert_eq!(tools[0]["strict"], json!(false), "strict must be an explicit false");
    assert_eq!(tools[0]["parameters"]["required"], json!(["prompt"]));
}

// go: internal/proxy/executor/tool_strict_test.go::TestBuildResponsesBody_StripsAgentIsolationFromSchemaAndHistory
#[test]
fn agent_isolation_is_stripped_from_schema_and_history() {
    let built = build(
        r#"{"model":"gpt-6.1-sol","messages":[
            {"role":"user","content":"run task"},
            {"role":"assistant","content":null,"tool_calls":[
                {"id":"call_1","type":"function","function":{"name":"Agent","arguments":"{\"description\":\"task\",\"isolation\":\"worktree\",\"prompt\":\"do it\"}"}}]},
            {"role":"tool","tool_call_id":"call_1","content":"done"}],
          "tools":[{"type":"function","function":{"name":"Agent","parameters":{"type":"object","properties":{
              "description":{"type":"string"},"prompt":{"type":"string"},
              "isolation":{"type":"string","enum":["worktree","remote"]}},
              "required":["description","prompt"]}}}]}"#,
    );
    let tools = tool_list(&built);
    assert_eq!(tools.len(), 1, "{built}");
    let properties = tools[0]["parameters"]["properties"].as_object().unwrap();
    assert!(!properties.contains_key("isolation"), "Agent schema still has isolation: {properties:?}");
    let call = built["input"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["type"] == "function_call" && item["name"] == "Agent")
        .expect("function_call for Agent in input items");
    let arguments = call["arguments"].as_str().unwrap();
    assert!(
        !arguments.contains("worktree") && !arguments.contains("isolation"),
        "history Agent tool call arguments still contain isolation: {arguments}"
    );
}

// ---- tool_choice_policy_test.go ----

const PARALLEL_TOOLS: &str = r#"[{"type":"function","function":{"name":"probe","parameters":{"type":"object"}}}]"#;

fn messages_body(body: &str) -> Value {
    let out = crate::claude_messages::ensure_claude_messages_for(body.as_bytes(), "claude", "claude-sonnet-4-5");
    serde_json::from_slice(&out).unwrap()
}

// go: internal/proxy/executor/tool_choice_policy_test.go::TestEnsureMessagesMaxTokens_ToolChoiceNoneKeepsToolsForbidden
#[test]
fn tool_choice_none_keeps_tools_forbidden() {
    let out = messages_body(
        r#"{"model":"combo-wombo","messages":[{"role":"user","content":"hi"}],
            "tools":[{"type":"function","function":{"name":"probe","parameters":{"type":"object"}}}],
            "tool_choice":"none"}"#,
    );
    assert!(
        out.get("tool_choice").is_some(),
        "tool_choice was dropped; Claude would read the request as \"tools allowed\""
    );
    assert_eq!(out["tool_choice"]["type"], "none");
}

// go: internal/proxy/executor/tool_choice_policy_test.go::TestEnsureMessagesMaxTokens_ParallelToolCallsPolicy
#[test]
fn parallel_tool_calls_false_becomes_disable_parallel_tool_use() {
    // (name, tools, tool_choice, want type, want name, want policy, want choice absent)
    struct Case(&'static str, &'static str, Option<&'static str>, &'static str, &'static str, bool, bool);
    for Case(name, tools, choice, want_type, want_name, want_policy, want_no_choice) in [
        Case("explicit auto keeps auto", PARALLEL_TOOLS, Some(r#""auto""#), "auto", "", true, false),
        Case("required becomes any", PARALLEL_TOOLS, Some(r#""required""#), "any", "", true, false),
        Case("implicit choice synthesises auto", PARALLEL_TOOLS, None, "auto", "", true, false),
        Case(
            "named tool choice is merged, not clobbered",
            PARALLEL_TOOLS,
            Some(r#"{"type":"function","function":{"name":"probe"}}"#),
            "tool",
            "probe",
            true,
            false,
        ),
        Case("no tools adds no restriction", "[]", Some(r#""auto""#), "auto", "", false, false),
        Case("no tools and no tool choice adds no restriction", "[]", None, "", "", false, true),
    ] {
        let choice = choice.map(|choice| format!(r#","tool_choice":{choice}"#)).unwrap_or_default();
        let out = messages_body(&format!(
            r#"{{"model":"combo-wombo","messages":[{{"role":"user","content":"hi"}}],"tools":{tools},"parallel_tool_calls":false{choice}}}"#
        ));
        assert!(
            out.get("parallel_tool_calls").is_none(),
            "{name}: parallel_tool_calls is OpenAI-only and must not reach Claude"
        );
        let tool_choice = &out["tool_choice"];
        if want_no_choice {
            assert!(tool_choice.is_null(), "{name}: tool_choice = {tool_choice}, want absent");
            continue;
        }
        assert!(!tool_choice.is_null(), "{name}: tool_choice was dropped");
        assert_eq!(tool_choice["type"], want_type, "{name}");
        if !want_policy {
            assert!(
                tool_choice.get("disable_parallel_tool_use").is_none(),
                "{name}: {tool_choice}"
            );
            continue;
        }
        if !want_name.is_empty() {
            assert_eq!(tool_choice["name"], want_name, "{name}");
        }
        assert_eq!(tool_choice["disable_parallel_tool_use"], true, "{name}");
    }
}

// go: internal/proxy/executor/tool_choice_policy_test.go::TestEnsureMessagesMaxTokens_ParallelToolCallsTrueAddsNoPolicy
#[test]
fn parallel_tool_calls_true_adds_no_policy() {
    let out = messages_body(&format!(
        r#"{{"model":"combo-wombo","messages":[{{"role":"user","content":"hi"}}],"tools":{PARALLEL_TOOLS},"tool_choice":"auto","parallel_tool_calls":true}}"#
    ));
    assert!(out.get("parallel_tool_calls").is_none());
    assert!(out["tool_choice"].get("disable_parallel_tool_use").is_none(), "{}", out["tool_choice"]);
}
