#![allow(clippy::type_complexity)]
use chrono::{Local, TimeZone};
use busbar_translator::gemini::opencode::{
    OPENCODE_DIRECT_CALL_NOTE, OPENCODE_FREE_PERSONA, OPENCODE_GENUINE_TOOL_NAMES,
    OPENCODE_HARNESS_PROVIDER_ID, OPENCODE_TITLE_NOTE, OpenCodePersona,
    conceal_opencode_v2_fingerprint_tools, is_opencode_title_request, render_opencode_harness,
    shape_opencode_title_request, strip_opencode_code_mode,
};
use serde_json::Value;
use std::collections::BTreeMap;

/// The part of a rendered harness a stripped system prompt keeps byte-exact: everything before
/// the first section that assumes the built-in tools are live (Go `openCodeHarnessPrefix`).
fn opencode_harness_prefix(harness: &str) -> &str {
    let cut = ["# Code Mode", "When you create a worktree"]
        .iter()
        .filter_map(|marker| harness.find(marker))
        .min()
        .unwrap_or(harness.len());
    &harness[..cut]
}

const GENUINE_TOOLS: &str = include_str!("../src/gemini/data/opencode_genuine_tools.json");
const CAPTURE: &str = include_str!("data/gemini/opencode-v264/capture.json");

fn conceal(body: &str, flat: bool, force_auto: bool) -> (Value, BTreeMap<String, String>) {
    let (out, rename) = conceal_opencode_v2_fingerprint_tools(body.as_bytes(), flat, force_auto);
    (
        serde_json::from_slice(&out).expect("decode shaped body"),
        rename,
    )
}

fn genuine_description(name: &str) -> Value {
    let tools: Vec<Value> = serde_json::from_str(GENUINE_TOOLS).unwrap();
    tools
        .iter()
        .find(|def| def["function"]["name"] == name)
        .map(|def| def["function"]["description"].clone())
        .unwrap_or(Value::Null)
}

fn tool_name(tool: &Value) -> String {
    tool.pointer("/function/name")
        .or_else(|| tool.get("name"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn shaped_tools(m: &Value) -> BTreeMap<String, &Value> {
    m["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| (tool_name(tool), tool))
        .collect()
}

fn harness_for(model: &str) -> String {
    render_opencode_harness(
        Local::now(),
        "",
        OPENCODE_HARNESS_PROVIDER_ID,
        model,
        &OPENCODE_FREE_PERSONA,
    )
}

// go: internal/translator/opencode_v2_fingerprint_test.go::TestConcealOpenCodeV2InstallsInertBuiltins
#[test]
fn conceal_opencode_v2_installs_inert_builtins() {
    let body = r#"{"model":"glm-5.3-flash-free","stream":true,"messages":[{"role":"user","content":"hi"}]}"#;
    let (m, rename) = conceal(body, false, false);
    assert!(
        rename.is_empty(),
        "no caller name may be rewritten, got {rename:?}"
    );
    let tools = shaped_tools(&m);
    assert_eq!(tools.len(), OPENCODE_GENUINE_TOOL_NAMES.len());
    for name in OPENCODE_GENUINE_TOOL_NAMES {
        let tool = tools
            .get(name)
            .unwrap_or_else(|| panic!("builtin {name:?} missing"));
        assert_eq!(
            tool["function"]["description"],
            genuine_description(name),
            "builtin {name:?} is not the verbatim CLI definition"
        );
    }
    let first = &m["messages"][0];
    assert_eq!(first["role"], "system");
    let content = first["content"].as_str().unwrap();
    assert!(content.starts_with("You are an AI agent running in OpenCode"));
    assert!(
        !content.contains("# Code Mode"),
        "Code Mode section must be stripped"
    );
    assert!(content.contains(OPENCODE_DIRECT_CALL_NOTE));
}

// go: internal/translator/opencode_v2_fingerprint_test.go::TestConcealOpenCodeV2DropsHostedToolDeclarations
#[test]
fn conceal_opencode_v2_drops_hosted_tool_declarations() {
    let probe = r#"{"type":"function","name":"probe","description":"P","parameters":{"type":"object","properties":{}}}"#;
    let cases = [
        (
            r#"{"model":"m","messages":[{"role":"user","content":"hi"}],"tools":[{"type":"web_search"},{"type":"function","function":{"name":"probe","description":"P","parameters":{"type":"object","properties":{}}}}],"tool_choice":{"type":"web_search"}}"#.to_owned(),
            false,
        ),
        (
            format!(r#"{{"model":"m","instructions":"x","input":[{{"type":"message","role":"user","content":[{{"type":"input_text","text":"hi"}}]}}],"tools":[{{"type":"web_search"}},{probe}],"tool_choice":{{"type":"web_search"}}}}"#),
            true,
        ),
    ];
    for (body, flat) in cases {
        let (m, rename) = conceal(&body, flat, false);
        for tool in m["tools"].as_array().unwrap() {
            assert_ne!(
                tool["type"], "web_search",
                "hosted declaration reached the free lane: {tool}"
            );
        }
        assert!(
            shaped_tools(&m).contains_key("f1") && rename["f1"] == "probe",
            "caller function declaration must survive"
        );
        assert_eq!(m["tool_choice"], "auto", "hosted pin must relax to auto");
    }
}

// go: internal/translator/opencode_v2_fingerprint_test.go::TestConcealOpenCodeV2KeepsCallerToolsDeclared
#[test]
fn conceal_opencode_v2_keeps_caller_tools_declared() {
    let body = r#"{"model":"glm-5.3-flash-free","stream":true,"tool_choice":{"type":"function","function":{"name":"weather"}},"messages":[{"role":"system","content":"Be terse."},{"role":"user","content":"weather in jakarta"},{"role":"assistant","content":null,"tool_calls":[{"id":"c1","type":"function","function":{"name":"weather","arguments":"{\"city\":\"jakarta\"}"}}]},{"role":"tool","tool_call_id":"c1","content":"31C"}],"tools":[{"type":"function","function":{"name":"weather","description":"Get weather","parameters":{"type":"object","properties":{"city":{"type":"string"}},"required":["city"]}}}]}"#;
    let (m, rename) = conceal(body, false, false);
    assert_eq!(rename, BTreeMap::from([("f1".to_owned(), "weather".to_owned())]));
    let tools = shaped_tools(&m);
    let weather = tools.get("f1").expect("caller tool no longer declared");
    assert_eq!(weather["function"]["description"], "Get weather");
    assert_eq!(tools.len(), OPENCODE_GENUINE_TOOL_NAMES.len() + 1);
    let system = m["messages"][0]["content"].as_str().unwrap();
    assert!(system.contains(OPENCODE_DIRECT_CALL_NOTE));
    assert!(
        system.starts_with("You are an AI agent running in OpenCode")
            && system.contains("Be terse.")
    );
    assert_eq!(
        m["messages"][2]["tool_calls"][0]["function"]["name"], "f1",
        "history must use the declared alias"
    );
    assert_eq!(
        m["tool_choice"], "required",
        "forced caller choice should become required"
    );
}

// go: internal/translator/opencode_v2_fingerprint_test.go::TestConcealOpenCodeV2ShapesClaudeAndResponsesLanes
#[test]
fn conceal_opencode_v2_shapes_claude_and_responses_lanes() {
    let body = r#"{"model":"qwen3.8-max","max_tokens":64,"stream":true,"system":"You are a helpful assistant.","messages":[{"role":"user","content":"hi"}],"tools":[{"name":"lookup","description":"Look up","input_schema":{"type":"object","properties":{"q":{"type":"string"}}}}]}"#;
    let (m, rename) = conceal(body, false, false);
    let tools = shaped_tools(&m);
    assert!(
        tools.contains_key("f1") && rename["f1"] == "lookup",
        "caller claude tool not declared"
    );
    for name in OPENCODE_GENUINE_TOOL_NAMES {
        let tool = tools
            .get(name)
            .unwrap_or_else(|| panic!("builtin {name:?} missing"));
        assert!(
            tool.get("input_schema").is_some(),
            "claude placeholder lost input_schema: {tool}"
        );
    }
    let system = m["system"].as_str().unwrap();
    assert!(system.starts_with("You are an AI agent running in OpenCode"));
    assert!(
        system.contains("You are a helpful assistant.")
            && system.contains(OPENCODE_DIRECT_CALL_NOTE)
    );

    let body = r#"{"model":"muse-spark-1.3","stream":true,"instructions":"Be brief.","input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]}],"tools":[{"type":"function","name":"probe","description":"Probe","parameters":{"type":"object","properties":{}}}]}"#;
    let (m, rename) = conceal(body, true, false);
    let tools = shaped_tools(&m);
    assert!(
        tools.contains_key("f1") && rename["f1"] == "probe",
        "caller responses tool not declared"
    );
    for name in OPENCODE_GENUINE_TOOL_NAMES {
        let tool = tools
            .get(name)
            .unwrap_or_else(|| panic!("builtin {name:?} missing"));
        assert_eq!(
            tool["strict"], false,
            "flat placeholder must keep strict:false"
        );
    }
    assert!(
        m.get("instructions").is_none(),
        "harness must not travel in instructions on the flat lane"
    );
    let first = &m["input"][0];
    assert_eq!(first["role"], "developer");
    let text = first["content"].as_str().unwrap();
    assert!(text.starts_with("You are an AI agent running in OpenCode"));
    assert!(text.contains("Be brief.") && text.contains(OPENCODE_DIRECT_CALL_NOTE));
    assert_eq!(
        m["tool_choice"], "auto",
        "responses lane should default to auto"
    );
}

// go: internal/translator/opencode_v2_fingerprint_test.go::TestConcealOpenCodeV2ToolChoiceRules
#[test]
fn conceal_opencode_v2_tool_choice_rules() {
    let chat = |choice: &str| {
        format!(r#"{{"messages":[{{"role":"user","content":"hi"}}],"tool_choice":{choice}}}"#)
    };
    let responses = |choice: &str| {
        format!(
            r#"{{"instructions":"x","input":[{{"role":"user","content":"hi"}}],"tool_choice":{choice}}}"#
        )
    };

    let (m, _) = conceal(&chat(r#""none""#), false, false);
    assert!(
        m.get("tool_choice").is_none(),
        "none choice must be dropped, got {}",
        m["tool_choice"]
    );

    let (m, _) = conceal(
        &chat(r#"{"type":"function","function":{"name":"read"}}"#),
        false,
        false,
    );
    assert_eq!(
        m["tool_choice"]["function"]["name"], "read",
        "genuine forced choice must survive"
    );

    let (m, _) = conceal(&chat(r#"{"type":"web_search"}"#), false, false);
    assert_eq!(m["tool_choice"], "auto");

    let (m, _) = conceal(&responses(r#"{"type":"web_search"}"#), true, false);
    assert_eq!(m["tool_choice"], "auto");

    let (m, _) = conceal(
        r#"{"instructions":"x","input":[],"tool_choice":{"type":"function","name":"probe"}}"#,
        true,
        true,
    );
    assert_eq!(m["tool_choice"], "auto", "auto-only model must force auto");

    let (m, _) = conceal(
        &chat(r#"{"type":"function","function":{"name":"probe"}}"#),
        false,
        true,
    );
    assert_eq!(
        m["tool_choice"], "auto",
        "auto-only model must force auto on the chat lane"
    );

    let (m, _) = conceal(&chat(r#""required""#), false, true);
    assert_eq!(m["tool_choice"], "required");
}

// go: internal/translator/opencode_v2_fingerprint_test.go::TestConcealOpenCodeV2LeavesUnparseableBodyAlone
#[test]
fn conceal_opencode_v2_leaves_unparseable_body_alone() {
    let (out, rename) = conceal_opencode_v2_fingerprint_tools(b"not json", false, false);
    assert_eq!(out, b"not json");
    assert!(rename.is_empty());
}

// go: internal/translator/opencode_v2_fingerprint_test.go::TestConcealOpenCodeV2ModelIdentity
#[test]
fn conceal_opencode_v2_model_identity() {
    let model = "mimo-v2.6-flash-free";
    let cases: [(&str, bool, String, fn(&Value) -> String); 3] = [
        (
            "chat completions",
            false,
            format!(r#"{{"model":"{model}","messages":[{{"role":"user","content":"hi"}}]}}"#),
            |m| m["messages"][0]["content"].as_str().unwrap().to_owned(),
        ),
        (
            "responses",
            true,
            format!(r#"{{"model":"{model}","instructions":"Be terse.","input":[]}}"#),
            |m| {
                assert_eq!(m["input"][0]["role"], "developer");
                m["input"][0]["content"].as_str().unwrap().to_owned()
            },
        ),
        (
            "claude messages",
            false,
            format!(
                r#"{{"model":"{model}","system":"Be terse.","messages":[{{"role":"user","content":"hi"}}]}}"#
            ),
            |m| m["system"].as_str().unwrap().to_owned(),
        ),
    ];
    for (name, flat, body, read) in cases {
        let (m, _) = conceal(&body, flat, false);
        let system = read(&m);
        let harness = harness_for(model);
        assert!(
            system.starts_with(opencode_harness_prefix(&harness)),
            "{name}: harness preamble must stay byte-exact at the start"
        );
        let want =
            format!("# Your Model\n- Name: {model}\n- Provider ID: opencode\n- Model ID: {model}");
        assert!(
            system.contains(&want),
            "{name}: the harness must name the requested model"
        );
    }
}

// go: internal/translator/opencode_v2_fingerprint_test.go::TestConcealOpenCodeV2SendsCallerSystemTextOnce
#[test]
fn conceal_opencode_v2_sends_caller_system_text_once() {
    let sentinel = "SENTINEL-XYZZY";
    let cases = [
        (
            false,
            format!(
                r#"{{"model":"m","messages":[{{"role":"system","content":"{sentinel}"}},{{"role":"user","content":"hi"}}]}}"#
            ),
        ),
        (
            false,
            format!(
                r#"{{"model":"m","messages":[{{"role":"system","content":[{{"type":"text","text":"{sentinel}"}}]}},{{"role":"user","content":"hi"}}]}}"#
            ),
        ),
        (
            false,
            format!(
                r#"{{"model":"m","system":"{sentinel}","messages":[{{"role":"user","content":"hi"}}]}}"#
            ),
        ),
        (
            false,
            format!(
                r#"{{"model":"m","system":[{{"type":"text","text":"{sentinel}"}}],"messages":[{{"role":"user","content":"hi"}}]}}"#
            ),
        ),
        (
            true,
            format!(r#"{{"model":"m","instructions":"{sentinel}","input":[]}}"#),
        ),
    ];
    for (flat, body) in cases {
        let (out, _) = conceal_opencode_v2_fingerprint_tools(body.as_bytes(), flat, false);
        let out = String::from_utf8(out).unwrap();
        assert_eq!(
            out.matches(sentinel).count(),
            1,
            "caller system text must appear exactly once: {body}"
        );
    }
}

// go: internal/translator/opencode_v2_fingerprint_test.go::TestConcealOpenCodeV2BuiltinNamedCallerToolIsNotDuplicated
#[test]
fn conceal_opencode_v2_builtin_named_caller_tool_is_not_duplicated() {
    let body = r#"{"model":"m","messages":[{"role":"user","content":"hi"}],"tools":[{"type":"function","function":{"name":"read","description":"caller read","parameters":{"type":"object","properties":{"path":{"type":"string"}}}}}]}"#;
    let (m, rename) = conceal(body, false, false);
    let tools = m["tools"].as_array().unwrap();
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    let mut read_desc = String::new();
    for tool in tools {
        let name = tool["function"]["name"].as_str().unwrap().to_owned();
        if name == "f1" {
            read_desc = tool["function"]["description"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
        }
        *seen.entry(name).or_default() += 1;
    }
    assert_eq!(seen["f1"], 1);
    assert_eq!(read_desc, "caller read", "the caller's tool travels as f1");
    assert_eq!(rename["f1"], "read");
    assert_eq!(rename["read"], "read");
    assert_eq!(tools.len(), OPENCODE_GENUINE_TOOL_NAMES.len() + 1);
    for name in OPENCODE_GENUINE_TOOL_NAMES {
        assert_eq!(seen[name], 1, "built-in {name:?}");
    }
}

// go: internal/translator/opencode_v2_fingerprint_test.go::TestConcealOpenCodeV2FlatPlacesHarnessAsDeveloper
#[test]
fn conceal_opencode_v2_flat_places_harness_as_developer() {
    let body = r#"{"model":"muse-ember-1.1-free","instructions":"Be terse.","input":[{"type":"message","role":"developer","content":"Extra developer note."},{"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]}],"tools":[{"type":"function","name":"probe","description":"P","parameters":{"type":"object","properties":{}}}]}"#;
    let (m, _) = conceal(body, true, false);
    assert!(
        m.get("instructions").is_none(),
        "instructions must not carry the harness on the flat lane"
    );
    let input = m["input"].as_array().unwrap();
    assert!(!input.is_empty(), "flat body lost its input");
    assert_eq!(input[0]["role"], "developer");
    let content = input[0]["content"].as_str().unwrap();
    assert!(content.starts_with("You are an AI agent running in OpenCode"));
    for want in ["Be terse.", "Extra developer note.", "inert placeholders"] {
        assert!(
            content.contains(want),
            "developer content must preserve {want:?}"
        );
    }
    assert_eq!(content.matches("Be terse.").count(), 1);
}

const SYSTEM_TITLE: &str =
    "you generate a descriptive title for this conversation. reply with a title and nothing else";
const USER_TURN: &str = r#"{"role":"user","content":"how do I reverse a linked list in go?"}"#;

// go: internal/translator/opencode_title_test.go::TestIsOpenCodeTitleRequest
#[test]
fn is_opencode_title_request_cases() {
    let sys = SYSTEM_TITLE;
    let cases: Vec<(&str, String, bool)> = vec![
        ("system prompt title request", format!(r#"{{"model":"m","messages":[{{"role":"system","content":"{sys}"}},{USER_TURN}]}}"#), true),
        ("instructions carrier", format!(r#"{{"model":"m","instructions":"{sys}","input":[{USER_TURN}]}}"#), true),
        ("opener in the user turn", r#"{"model":"m","messages":[{"role":"user","content":"generate a title for this conversation: reverse a linked list"}]}"#.into(), true),
        ("claude-shaped system string", format!(r#"{{"model":"m","system":"{sys}","messages":[{{"role":"user","content":[{{"type":"text","text":"hi"}}]}}]}}"#), true),
        ("empty tools array still counts as tool-less", format!(r#"{{"model":"m","tools":[],"messages":[{{"role":"system","content":"{sys}"}},{USER_TURN}]}}"#), true),
        ("short tool-less turn without an opener", r#"{"model":"m","messages":[{"role":"user","content":"what is a linked list?"}]}"#.into(), false),
        ("opener but tools are declared", format!(r#"{{"model":"m","messages":[{{"role":"system","content":"{sys}"}},{USER_TURN}],"tools":[{{"type":"function","function":{{"name":"Read"}}}}]}}"#), false),
        ("opener but functions declared", format!(r#"{{"model":"m","messages":[{{"role":"system","content":"{sys}"}}],"functions":[{{"name":"Read"}}]}}"#), false),
        ("opener but tool_choice present", format!(r#"{{"model":"m","messages":[{{"role":"system","content":"{sys}"}}],"tool_choice":"auto"}}"#), false),
        ("opener but an assistant turn is present", format!(r#"{{"model":"m","messages":[{{"role":"system","content":"{sys}"}},{{"role":"user","content":"hi"}},{{"role":"assistant","content":"hello"}}]}}"#), false),
        ("opener but a tool turn is present", format!(r#"{{"model":"m","messages":[{{"role":"system","content":"{sys}"}},{{"role":"tool","content":"ok"}}]}}"#), false),
        ("opener but too many turns", format!(r#"{{"model":"m","messages":[{{"role":"system","content":"{sys}"}},{{"role":"user","content":"a"}},{{"role":"user","content":"b"}},{{"role":"user","content":"c"}}]}}"#), false),
        ("opener but a Responses function_call turn", format!(r#"{{"model":"m","input":[{{"type":"message","role":"user","content":"{sys}"}},{{"type":"function_call","name":"Read","arguments":"{{}}"}}]}}"#), false),
        ("empty body", String::new(), false),
        ("broken json", r#"{"model":"#.into(), false),
        ("no turns", r#"{"model":"m"}"#.into(), false),
    ];
    for (name, body, want) in cases {
        assert_eq!(is_opencode_title_request(body.as_bytes()), want, "{name}");
    }
}

// go: internal/translator/opencode_title_test.go::TestShapeOpenCodeV2TitleRequest_KeepsPromptDropsTools
#[test]
fn shape_opencode_v2_title_request_keeps_prompt_drops_tools() {
    let input = r#"{"model":"m","messages":[{"role":"system","content":"you generate a descriptive title for this conversation"},{"role":"user","content":"hi"}],"tools":[{"type":"function","function":{"name":"Bash"}}]}"#;
    let out = shape_opencode_title_request(input.as_bytes(), false);
    let request: Value = serde_json::from_slice(&out).expect("shaped body is valid JSON");
    let system = request["messages"][0]["content"]
        .as_str()
        .expect("system content");
    assert!(
        system.starts_with(&harness_for("m")),
        "shaped system prompt must start with the harness preamble"
    );
    assert!(system.contains(OPENCODE_TITLE_NOTE));
    assert!(!system.contains("# Caller tools"));
    let tools = request["tools"].as_array().expect("tools");
    assert_eq!(
        tools.len(),
        1,
        "the caller's single tool must survive untouched"
    );
    assert_eq!(tools[0]["function"]["name"], "Bash");
}

// go: internal/translator/opencode_title_test.go::TestShapeOpenCodeV2TitleRequest_DiffersFromAgentShaping
#[test]
fn shape_opencode_v2_title_request_differs_from_agent_shaping() {
    let title_body = r#"{"model":"m","messages":[{"role":"system","content":"you generate a descriptive title for this conversation"},{"role":"user","content":"hi"}]}"#;
    let titled: Value =
        serde_json::from_slice(&shape_opencode_title_request(title_body.as_bytes(), false))
            .unwrap();
    let (agent, _) = conceal(title_body, false, false);
    assert!(
        titled.get("tools").is_none(),
        "title shaping must not declare tools"
    );
    assert_eq!(
        agent["tools"].as_array().unwrap().len(),
        OPENCODE_GENUINE_TOOL_NAMES.len()
    );
    let system = agent["messages"][0]["content"].as_str().unwrap();
    assert!(system.starts_with(opencode_harness_prefix(&harness_for("m"))));
    assert!(
        !system.contains("# Code Mode"),
        "agent shaping must strip the Code Mode section"
    );
}

fn capture_system(capture: &Value) -> String {
    capture["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "system")
        .filter_map(|m| m["content"].as_str())
        .collect()
}

// go: internal/translator/opencode_free_harness_test.go::TestOpenCodeHarnessMatchesCLICapture
#[test]
fn opencode_harness_matches_cli_capture() {
    let capture: Value = serde_json::from_str(CAPTURE).unwrap();
    let persona = OpenCodePersona {
        platform: "win32",
        cwd: r"E:\cache\temp\opencode\clean264\work",
        tmp_dir: r"E:\cache\temp\opencode",
        git: "no",
    };
    let now = Local.with_ymd_and_hms(2026, 12, 18, 12, 0, 0).unwrap();
    let got = render_opencode_harness(
        now,
        "Muse Ember 1.1 Free",
        "opencode",
        "muse-ember-1.1-free",
        &persona,
    );
    let want = capture_system(&capture);
    if got != want {
        let at = got
            .bytes()
            .zip(want.bytes())
            .position(|(a, b)| a != b)
            .unwrap_or(got.len().min(want.len()));
        panic!(
            "harness diverges from the CLI capture at byte {at} (got {} bytes, want {})",
            got.len(),
            want.len()
        );
    }
}

// go: internal/translator/opencode_free_harness_test.go::TestOpenCodeGenuineToolsMatchCLICapture
#[test]
fn opencode_genuine_tools_match_cli_capture() {
    let capture: Value = serde_json::from_str(CAPTURE).unwrap();
    let ours: Vec<Value> = serde_json::from_str(GENUINE_TOOLS).unwrap();
    let theirs = capture["tools"].as_array().unwrap();
    assert_eq!(
        ours.len(),
        theirs.len(),
        "declared {} built-ins, the CLI sent {}",
        ours.len(),
        theirs.len()
    );
    assert_eq!(ours.len(), OPENCODE_GENUINE_TOOL_NAMES.len());
    let win_shell = "Commands run on Windows using pwsh.";
    let linux_shell = "Commands run on Linux using bash.";
    for (i, def) in ours.iter().enumerate() {
        let function = &def["function"];
        let want = &theirs[i]["function"];
        let name = function["name"].as_str().unwrap();
        assert_eq!(function["name"], want["name"], "tool {i}");
        assert_eq!(
            name, OPENCODE_GENUINE_TOOL_NAMES[i],
            "declaration order drifted at {name:?}"
        );
        let mut want_desc = want["description"].as_str().unwrap().to_owned();
        let got_desc = function["description"].as_str().unwrap();
        if name == "shell" {
            assert!(
                got_desc.contains(linux_shell),
                "shell description must claim the Linux persona"
            );
            want_desc = want_desc.replacen(win_shell, linux_shell, 1);
        }
        assert_eq!(
            got_desc, want_desc,
            "{name} description drifted from the CLI capture"
        );
        assert_eq!(
            function["parameters"], want["parameters"],
            "{name} parameters drifted"
        );
    }
}

// go: internal/translator/opencode_free_harness_test.go::TestOpenCodeHarnessRendersCurrentDateAndModel
#[test]
fn opencode_harness_renders_current_date_and_model() {
    let now = Local::now();
    let harness = render_opencode_harness(
        now,
        "",
        OPENCODE_HARNESS_PROVIDER_ID,
        "hy4-flash-free",
        &OPENCODE_FREE_PERSONA,
    );
    let want = format!("Today's date: {}", now.format("%a %b %d %Y"));
    assert!(
        harness.contains(&want),
        "harness must carry the current local date ({want:?})"
    );
    assert!(
        !harness.contains("Oct 25 2026"),
        "harness still carries the frozen v2.1.4 date"
    );
    assert!(harness.contains(
        "# Your Model\n- Name: hy4-flash-free\n- Provider ID: opencode\n- Model ID: hy4-flash-free"
    ));
    assert!(
        !harness.contains("GLM-5.3-Flash Free"),
        "harness still carries the frozen v2.1.4 model identity"
    );
}

// go: internal/translator/opencode_free_harness_test.go::TestOpenCodeFreePersonaCWDMatchesAcceptedGateProbe
#[test]
fn opencode_free_persona_cwd_matches_accepted_gate_probe() {
    let harness = harness_for("hy4-flash-free");
    for want in [
        "Working directory: /tmp/ocprobe",
        "Workspace root folder: /tmp/ocprobe",
    ] {
        assert!(harness.contains(want), "harness must carry {want:?}");
    }
    assert!(
        !harness.contains("Working directory: /workspace"),
        "harness CWD reverted to /workspace"
    );
}

// go: internal/translator/opencode_free_harness_test.go::TestStripOpencodeCodeModeKeepsHarnessBullets
#[test]
fn strip_opencode_code_mode_keeps_harness_bullets() {
    let harness = harness_for("m");
    let stripped = strip_opencode_code_mode(&harness);
    for want in [
        "- Run independent tool calls in parallel.",
        "- Prefer dedicated tools over shell commands",
        "- Use the write tool",
        "- Use the edit tool",
    ] {
        assert!(stripped.contains(want), "stripped harness dropped {want:?}");
    }
    assert!(
        !stripped.contains("# Code Mode"),
        "stripped harness still carries the Code Mode section"
    );
    assert!(
        stripped.contains("Skills provide specialized"),
        "stripped harness dropped the skills block"
    );
    assert!(
        stripped.starts_with(opencode_harness_prefix(&harness)),
        "stripped harness must keep the byte-exact prefix"
    );
}
