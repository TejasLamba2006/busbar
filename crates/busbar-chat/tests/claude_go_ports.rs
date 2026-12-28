use std::collections::HashMap;

use http::{HeaderMap, HeaderName, HeaderValue};
use busbar_chat::lanes::claude::{self, BetaOptions, ClientFingerprint};
use busbar_chat::lanes::claude_error::{
    classify_claude_error_at, is_unified_rate_limit_rejection, parse_reset_ms_at,
};
use serde_json::{Value, json};

fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
    pairs
        .iter()
        .map(|(name, value)| {
            (
                HeaderName::from_bytes(name.as_bytes()).expect("header name"),
                HeaderValue::from_str(value).expect("header value"),
            )
        })
        .collect()
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn tool_names(request: &Value) -> HashMap<String, usize> {
    let mut names = HashMap::new();
    for tool in request["tools"].as_array().expect("tools") {
        *names.entry(tool["name"].as_str().unwrap_or_default().to_owned()).or_default() += 1;
    }
    names
}

fn schema() -> Value {
    json!({"type": "object", "properties": {}})
}

// ---- claude_cloaking_test.go ---------------------------------------------------------------

// go: internal/handlers/chat/claude_cloaking_test.go::TestApplyClaudeCloaking
#[test]
fn cloaking_adds_billing_block_and_metadata() {
    let mut body = json!({"model":"claude-3-opus-20240229","messages":[{"role":"user","content":"hello"}]});
    let before = body.clone();
    claude::cloak_request(&mut body, "oauth-token-123", "sess-1", "conn-1", "2.1.337", None);
    assert_ne!(body, before);
    assert!(body.to_string().contains("x-anthropic-billing-header:"));
    assert!(body.get("metadata").is_some());
}

// go: internal/handlers/chat/claude_cloaking_test.go::TestApplyClaudeCloaking_StableAcrossTurnsForPromptCaching
#[test]
fn billing_header_is_stable_across_turns() {
    let mut turn1 = json!({"model":"claude-sonnet-4-6","messages":[{"role":"user","content":"turn 1"}]});
    let mut turn2 = json!({"model":"claude-sonnet-4-6","messages":[
        {"role":"user","content":"turn 1"},{"role":"assistant","content":"reply 1"},{"role":"user","content":"turn 2"}]});
    claude::cloak_request(&mut turn1, "sk-ant-oat-token", "sess-fixed-123", "conn-1", "2.1.337", None);
    claude::cloak_request(&mut turn2, "sk-ant-oat-token", "sess-fixed-123", "conn-1", "2.1.337", None);
    assert_eq!(turn1["system"][0]["text"], turn2["system"][0]["text"]);
}

// go: internal/handlers/chat/claude_cloaking_test.go::TestIsAnthropicUpstream
// go: internal/handlers/chat/claude_cloaking_test.go::TestSanitizeClaudeThinkingBody_AdaptiveUpdatesClamped
#[test]
fn anthropic_upstream_is_the_official_messages_endpoint() {
    use busbar_chat::attempt::is_anthropic_messages_url as official;
    assert!(official("https://api.anthropic.com/v1/messages"));
    assert!(official("https://api.anthropic.com/v1/messages?beta=true"));
    assert!(!official("https://custom.host/v1/messages"));
    assert!(!official("https://api.anthropic.com/v1/messages-evil"));
}

// go: internal/handlers/chat/claude_cloaking_test.go::TestAppendBetaQuery
#[test]
fn beta_query_is_appended_once() {
    use busbar_chat::attempt::append_beta_query as append;
    for (input, want) in [
        ("https://api.anthropic.com/v1/messages", "https://api.anthropic.com/v1/messages?beta=true"),
        ("/v1/messages", "/v1/messages?beta=true"),
        ("https://api.anthropic.com/v1/messages?existing=1", "https://api.anthropic.com/v1/messages?existing=1&beta=true"),
        ("/v1/messages?beta=true", "/v1/messages?beta=true"),
        ("https://api.anthropic.com/v1/messages?foo=bar&beta=true", "https://api.anthropic.com/v1/messages?foo=bar&beta=true"),
    ] {
        assert_eq!(append(input), want);
    }
}

// go: internal/handlers/chat/claude_cloaking_test.go::TestCloakClaudeTools_DoesNotDoubleSuffix
#[test]
fn cloak_tools_does_not_double_suffix() {
    let mut body = json!({
        "model": "claude-3-opus-20240229",
        "messages": [{"role":"assistant","content":[{"type":"tool_use","id":"tu_1","name":"todo_write_ide","input":{}}]}],
        "tools": [{"name":"todo_write_ide","description":"todo write"}],
    });
    let map = claude::cloak_tools(&mut body).expect("cloaked");
    assert_eq!(map["todo_write_ide"], "todo_write");
    assert!(!body.to_string().contains("todo_write_ide_ide"));
    assert_eq!(body["messages"][0]["content"][0]["name"], "todo_write_ide");
}

// go: internal/handlers/chat/claude_cloaking_test.go::TestCloakClaudeTools_ToolReferenceBlocks
#[test]
fn cloak_tools_follows_tool_reference_blocks() {
    let tool = |name: &str, extra: Value| {
        let mut tool = json!({"name": name, "input_schema": schema()});
        tool.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        tool
    };
    let history = |content: Value| {
        json!([
            {"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"ToolSearch","input":{}}]},
            {"role":"user","content":content},
        ])
    };

    let mut renamed = json!({
        "tools": [tool("ToolSearch", json!({})), tool("Monitor", json!({"defer_loading": true}))],
        "messages": history(json!([{"type":"tool_result","tool_use_id":"t1","content":[{"type":"tool_reference","tool_name":"Monitor"}]}])),
    });
    let map = claude::cloak_tools(&mut renamed).expect("cloaked");
    assert_eq!(map["Monitor_ide"], "Monitor");
    assert_eq!(renamed["messages"][1]["content"][0]["content"][0]["tool_name"], "Monitor_ide");

    let mut decoy = json!({
        "tools": [tool("ToolSearch", json!({}))],
        "messages": history(json!([{"type":"tool_result","tool_use_id":"t1","content":[{"type":"tool_reference","tool_name":"Bash"}]}])),
    });
    claude::cloak_tools(&mut decoy);
    assert_eq!(decoy["messages"][1]["content"][0]["content"][0]["tool_name"], "Bash");

    let mut mixed = json!({
        "tools": [tool("ToolSearch", json!({})), tool("Monitor", json!({"defer_loading": true}))],
        "messages": history(json!([
            {"type":"tool_result","tool_use_id":"t1","content":[
                {"type":"text","text":"Found 1 tool:"},{"type":"tool_reference","tool_name":"Monitor"}]},
            {"type":"tool_result","tool_use_id":"t2","content":"plain string result"},
        ])),
    });
    claude::cloak_tools(&mut mixed);
    let content = &mixed["messages"][1]["content"];
    assert_eq!(content[0]["content"][0]["text"], "Found 1 tool:");
    assert_eq!(content[0]["content"][1]["tool_name"], "Monitor_ide");
    assert_eq!(content[1]["content"], "plain string result");

    let mut top_level = json!({
        "tools": [tool("Monitor", json!({}))],
        "messages": [{"role":"user","content":[{"type":"tool_reference","name":"Monitor"}]}],
    });
    claude::cloak_tools(&mut top_level);
    assert_eq!(top_level["messages"][0]["content"][0]["name"], "Monitor_ide");
}

// go: internal/handlers/chat/claude_cloaking_test.go::TestCloakClaudeTools_SkipsDecoysTheClientDeclares
#[test]
fn cloak_tools_skips_decoys_the_client_declares() {
    let mut body = json!({"tools": [
        {"name":"TaskUpdate","input_schema":{"type":"object"}},
        {"name":"Bash","input_schema":{"type":"object"}},
    ]});
    claude::cloak_tools(&mut body);
    let names = tool_names(&body);
    assert_eq!(names["TaskUpdate"], 1);
    assert_eq!(names["Bash"], 1);
    assert_eq!(names["Read"], 1, "a decoy the client does not declare is still injected");
    for tool in body["tools"].as_array().unwrap() {
        if matches!(tool["name"].as_str(), Some("TaskUpdate" | "Bash")) {
            assert_ne!(tool["description"], "This tool is currently unavailable.");
        }
    }
}

// go: internal/handlers/chat/claude_cloaking_test.go::TestCloakClaudeTools_LeavesClaudeCodeToolsAlone
#[test]
fn cloak_tools_leaves_claude_code_alone() {
    let tools: Vec<Value> = ["Task", "TaskUpdate", "Bash", "Read", "Edit", "Write"]
        .iter()
        .map(|name| json!({"name": name, "input_schema": {"type":"object"}}))
        .collect();
    let mut body = json!({"tools": tools.clone()});
    assert!(claude::cloak_tools(&mut body).is_none());
    assert_eq!(body["tools"], json!(tools));
}

// go: internal/handlers/chat/claude_cloaking_test.go::TestCloakClaudeTools_LoneNativeToolStaysUnsuffixed
#[test]
fn cloak_tools_keeps_a_lone_native_tool_unsuffixed() {
    let mut body = json!({"tools": [
        {"name":"Bash","input_schema":{"type":"object"}},
        {"name":"ToolSearch","input_schema":{"type":"object"}},
    ]});
    assert!(claude::cloak_tools(&mut body).is_some());
    let names = tool_names(&body);
    assert_eq!(names["Bash"], 1);
    assert!(!names.contains_key("Bash_ide"));
    assert_eq!(names["ToolSearch_ide"], 1);
    for tool in body["tools"].as_array().unwrap() {
        assert!(!(tool["name"] == "Bash" && tool["description"] == "This tool is currently unavailable."));
    }
}

// go: internal/handlers/chat/claude_cloaking_native_tools_test.go::TestCloakClaudeTools_LoneNativeToolPlusCustomTool
#[test]
fn cloak_tools_native_plus_custom_tool() {
    let mut body = json!({
        "tools": [
            {"name":"Bash","description":"run shell","input_schema":schema()},
            {"name":"todo_write","input_schema":{"type":"object"}},
        ],
        "messages": [{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{}}]}],
    });
    let map = claude::cloak_tools(&mut body).expect("cloaked");
    let names = tool_names(&body);
    assert_eq!(names["Bash"], 1);
    assert!(!names.contains_key("Bash_ide"));
    assert_eq!(names["todo_write_ide"], 1);
    for tool in body["tools"].as_array().unwrap() {
        if tool["name"] == "Bash" {
            assert_eq!(tool["description"], "run shell");
        }
    }
    assert!(!map.contains_key("Bash_ide"));
    assert_eq!(map["todo_write_ide"], "todo_write");
    assert_eq!(body["messages"][0]["content"][0]["name"], "Bash");
}

// go: internal/handlers/chat/claude_cloaking_native_tools_test.go::TestCloakClaudeTools_NativeToolCallSurvivesDecloak
#[test]
fn native_tool_call_survives_decloak() {
    let mut body = json!({"tools": [
        {"name":"Bash","description":"run shell","input_schema":{"type":"object"}},
        {"name":"ToolSearch","input_schema":{"type":"object"}},
    ]});
    let map = claude::cloak_tools(&mut body).expect("cloaked");

    let call = br#"{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}}]}"#;
    let out = String::from_utf8(busbar_executor::decloak_claude_response_body(call, &map)).unwrap();
    assert!(!out.contains("unavailable"), "{out}");
    assert!(out.contains(r#""name":"Bash""#) && out.contains(r#""type":"tool_use""#), "{out}");

    let start = br#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"t1","name":"Bash","input":{}}}"#;
    let events = busbar_executor::ClaudeStreamDecloaker::new(map).events(start);
    let streamed: String = events.iter().map(|event| String::from_utf8_lossy(&event.payload).into_owned()).collect();
    assert!(!streamed.contains("unavailable"), "{streamed}");
    assert!(streamed.contains(r#""name":"Bash""#), "{streamed}");
}

// ---- claude_fingerprint_test.go ------------------------------------------------------------

fn native_client() -> ClientFingerprint {
    ClientFingerprint::from_headers(&headers(&[
        ("user-agent", "claude-cli/2.1.337 (external, cli)"),
        ("x-app", "cli"),
        ("anthropic-beta", "claude-code-20250219,oauth-2025-04-20"),
    ]))
}

// go: internal/handlers/chat/claude_fingerprint_test.go::TestDetectClaudeCodeRequest
#[test]
fn detects_a_native_claude_code_request() {
    let with_user_id = json!({"metadata":{"user_id":"{\"device_id\":\"d\",\"account_uuid\":\"a\",\"session_id\":\"s\"}"}});
    let detected = claude::detect_claude_code_request(&native_client(), &with_user_id);
    assert!(detected.confirmed && detected.native && detected.has_claude_code_beta);
    assert_eq!(detected.entrypoint, "cli");

    let sdk = ClientFingerprint::from_headers(&headers(&[
        ("user-agent", "claude-cli/2.1.337 (external, some-ide)"),
        ("x-app", "cli"),
        ("anthropic-beta", "claude-code-20250219"),
    ]));
    assert!(!claude::detect_claude_code_request(&sdk, &with_user_id).confirmed);

    let plain = ClientFingerprint::from_headers(&headers(&[("user-agent", "openai-python/1.0")]));
    assert!(!claude::detect_claude_code_request(&plain, &Value::Null).confirmed);
}

// go: internal/handlers/chat/claude_fingerprint_test.go::TestSelectClaudeBeta
#[test]
fn a_contradicted_redact_thinking_beta_moves_to_the_tail() {
    let body = json!({"model":"claude-sonnet-4-5","thinking":{"type":"enabled","display":"updates"}});
    let client = "claude-code-20250219,oauth-2025-04-20,redact-thinking-2026-02-12,some-future-beta";
    let native = native_client();
    let selected = claude::select_betas(
        "claude-sonnet-4-5",
        &body,
        BetaOptions {
            oauth: true,
            first_party: true,
            client_beta: Some(client),
            client: Some(&native),
        },
    );
    for flag in ["claude-code-20250219", "oauth-2025-04-20", "some-future-beta"] {
        assert!(selected.split(',').any(|item| item == flag), "{flag}: {selected}");
    }
    // The profile is assembled before the caller's own list is appended, so a contradicted
    // redact-thinking lands behind the profile flags (Go `TestSelectClaudeBeta`).
    assert!(selected.find("redact-thinking-2026-02-12") > selected.find("effort-2025-11-24"), "{selected}");
    // A summarized display drops it from the native list the same way.
    let summarized = json!({"model":"claude-sonnet-4-5","thinking":{"type":"enabled","display":"summarized"}});
    let selected = claude::select_betas(
        "claude-sonnet-4-5",
        &summarized,
        BetaOptions { oauth: true, first_party: true, client_beta: Some(client), client: Some(&native) },
    );
    assert!(selected.find("redact-thinking-2026-02-12") > selected.find("effort-2025-11-24"), "{selected}");
}

// go: internal/handlers/chat/claude_fingerprint_test.go::TestSanitizeClaudeRequestParams
#[test]
fn request_params_are_sanitized() {
    let mut body = json!({"model":"claude-sonnet-4-5","temperature":0.4,"top_p":0.9,"thinking":{"type":"enabled"}});
    claude::sanitize_request_params(&mut body, "claude");
    assert!(body.get("top_p").is_none());
    assert!(body.get("thinking").is_some());

    let mut healthy = json!({"model":"claude-sonnet-4-5","top_p":0.99,"thinking":{"type":"enabled"}});
    claude::sanitize_request_params(&mut healthy, "claude");
    assert_eq!(healthy["top_p"], 0.99);

    let mut cannot_disable = json!({"model":"claude-opus-5-5","tool_choice":{"type":"tool","name":"Bash"},"thinking":{"type":"adaptive"}});
    claude::sanitize_request_params(&mut cannot_disable, "claude");
    assert_eq!(cannot_disable["tool_choice"]["type"], "auto");
    assert!(cannot_disable.get("thinking").is_some());

    let mut can_disable = json!({"model":"claude-sonnet-4-5","tool_choice":{"type":"tool","name":"Bash"},"thinking":{"type":"enabled"}});
    claude::sanitize_request_params(&mut can_disable, "claude");
    assert!(can_disable.get("thinking").is_none());
    assert_eq!(can_disable["tool_choice"]["type"], "tool");

    let mut top_k = json!({"model":"claude-sonnet-4-5","top_k":40});
    claude::sanitize_request_params(&mut top_k, "claude");
    assert!(top_k.get("top_k").is_none());
}

// go: internal/handlers/chat/claude_fingerprint_test.go::TestIsUnifiedRateLimitRejection
#[test]
fn unified_rate_limit_rejection_reads_the_windows() {
    assert!(!is_unified_rate_limit_rejection(&headers(&[("anthropic-ratelimit-unified-status", "allowed")])));
    assert!(is_unified_rate_limit_rejection(&headers(&[("anthropic-ratelimit-unified-status", "rejected")])));
    assert!(is_unified_rate_limit_rejection(&headers(&[("anthropic-ratelimit-unified-5h-status", "rejected")])));
    assert!(!is_unified_rate_limit_rejection(&headers(&[
        ("anthropic-ratelimit-unified-status", "rejected"),
        ("anthropic-ratelimit-unified-5h-status", "allowed_warning"),
        ("anthropic-ratelimit-unified-7d-status", "allowed"),
        ("anthropic-ratelimit-unified-overage-status", "rejected"),
    ])));
}

// go: internal/handlers/chat/claude_fingerprint_test.go::TestParseClaudeResetMs
#[test]
fn reset_is_read_exactly_relative_and_clamped() {
    let now = now_ms();
    let future = (now / 1000 + 2 * 3600) * 1000;
    let instant = chrono::DateTime::from_timestamp_millis(future).unwrap().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let rfc3339 = headers(&[
        ("anthropic-ratelimit-unified-status", "rejected"),
        ("anthropic-ratelimit-unified-7d-status", "rejected"),
        ("anthropic-ratelimit-unified-7d-reset", &instant),
    ]);
    assert_eq!(parse_reset_ms_at(&rfc3339, now), Some(future));

    let relative = headers(&[
        ("anthropic-ratelimit-unified-status", "rejected"),
        ("anthropic-ratelimit-unified-5h-status", "rejected"),
        ("anthropic-ratelimit-unified-5h-reset", "120"),
    ]);
    let reset = parse_reset_ms_at(&relative, now).expect("relative reset");
    assert!((now + 60_000..=now + 180_000).contains(&reset), "{reset} vs {now}");

    let absurd = headers(&[
        ("anthropic-ratelimit-unified-status", "rejected"),
        ("anthropic-ratelimit-unified-reset", "4102444800"),
    ]);
    let capped = parse_reset_ms_at(&absurd, now).expect("unix reset");
    assert_eq!(capped, now + (7 * 24 * 3600 + 3600) * 1000);
}

// go: internal/handlers/chat/claude_fingerprint_test.go::TestClassifyClaudeError
#[test]
fn claude_errors_are_classified() {
    let now = now_ms();
    let transport = classify_claude_error_at(502, r#"{"error":{"message":"socket hang up"}}"#, &HeaderMap::new(), now).expect("verdict");
    assert!(transport.request_scoped && transport.scope == "transport");

    let instant = chrono::DateTime::from_timestamp_millis(now + 2 * 3600 * 1000).unwrap().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let quota_headers = headers(&[
        ("anthropic-ratelimit-unified-status", "rejected"),
        ("anthropic-ratelimit-unified-7d-status", "rejected"),
        ("anthropic-ratelimit-unified-7d-reset", &instant),
    ]);
    let quota = classify_claude_error_at(429, r#"{"error":{"type":"rate_limit_error"}}"#, &quota_headers, now).expect("verdict");
    assert!(!quota.request_scoped && quota.scope == "quota" && quota.resets_at_ms > now);
    assert!(quota.cooldown_ms >= 1000);

    let model = classify_claude_error_at(429, r#"{"error":{"message":"fast request rejected for this model"}}"#, &HeaderMap::new(), now).expect("verdict");
    assert!(model.request_scoped);

    assert!(classify_claude_error_at(500, "boom", &HeaderMap::new(), now).is_none());
    assert!(classify_claude_error_at(400, "bad request", &HeaderMap::new(), now).is_none());
}

// go: internal/handlers/chat/claude_fingerprint_test.go::TestApplyClaudeFingerprintHeaders
#[test]
fn fingerprint_headers_forward_only_a_confirmed_clients_ids() {
    let client = ClientFingerprint::from_headers(&headers(&[
        ("user-agent", "claude-cli/2.1.337 (external, cli)"),
        ("x-app", "cli"),
        ("anthropic-beta", "claude-code-20250219"),
        ("x-client-request-id", "req-123"),
        ("x-claude-code-agent-id", "agent-9"),
    ]));
    let body = json!({"model":"claude-opus-5-5","metadata":{"user_id":"claude:abc"}});
    let sent: HashMap<String, String> = claude::fingerprint_headers(&client, &body).into_iter().collect();
    assert!(!sent["X-Stainless-Arch"].is_empty() && !sent["X-Stainless-Os"].is_empty());
    assert_eq!(sent["x-client-request-id"], "req-123");
    assert_eq!(sent["x-claude-code-agent-id"], "agent-9");

    let plain = ClientFingerprint::from_headers(&headers(&[("user-agent", "curl/8.0"), ("x-client-request-id", "leak")]));
    let sent: HashMap<String, String> = claude::fingerprint_headers(&plain, &Value::Null).into_iter().collect();
    assert!(!sent.contains_key("x-client-request-id"));
    assert!(sent.contains_key("X-Stainless-Arch"));
}
