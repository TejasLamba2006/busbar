//! internal/proxy/executor/claude_*_test.go: the OpenAI to Claude Messages conversion.

use serde_json::{Map, Value, json};

use crate::claude_messages::{
    apply_claude_thinking_display, claude_image_block,
    convert_claude_image_parts, emptied_by_image_drop, enforce_claude_thinking_sampling,
    ensure_claude_messages_for, openai_thinking_display,
    sanitize_claude_thinking,
};

fn parse(out: &[u8]) -> Value {
    serde_json::from_slice(out).unwrap_or_else(|error| {
        panic!(
            "body is not JSON: {error}: {}",
            String::from_utf8_lossy(out)
        )
    })
}

/// Go `EnsureClaudeMessages`: the Anthropic lane (the production caller passes its own provider).
fn ensure_claude_messages(body: &[u8], model: &str) -> Vec<u8> {
    ensure_claude_messages_for(body, "claude", model)
}

fn wants_thinking_summaries(body: &[u8]) -> bool {
    parse(body).pointer("/thinking/display").and_then(Value::as_str) == Some("summarized")
}

fn text(out: &[u8]) -> String {
    String::from_utf8_lossy(out).into_owned()
}

fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        other => panic!("not an object: {other}"),
    }
}

#[test]
fn billing_header_is_stripped_from_system_only() {
    // go: internal/proxy/executor/claude_billing_header_system_test.go::TestEnsureClaudeMessages_StripsClientBillingHeaderFromSystem
    const HEADER: &str = "x-anthropic-billing-header: cc_version=2.1.322; cc_entrypoint=cli;";
    const INSTRUCTIONS: &str = "Follow the project instructions.\nKeep answers concise.";
    let user_text = format!("{HEADER}\nExplain this header.");
    let cases: Vec<(&str, Value, String)> = vec![
        (
            "string system text",
            json!(format!("{HEADER}\n{INSTRUCTIONS}")),
            INSTRUCTIONS.into(),
        ),
        (
            "CRLF mixed-case header",
            json!(format!(
                "X-ANTHROPIC-BILLING-HEADER: cc_version=2.1.322;\r\n{INSTRUCTIONS}"
            )),
            INSTRUCTIONS.into(),
        ),
        (
            "separate text blocks, billing-only block omitted",
            json!([{"type":"text","text":HEADER},{"type":"text","text":INSTRUCTIONS}]),
            INSTRUCTIONS.into(),
        ),
        (
            "header inside an otherwise stable block",
            json!([{"type":"text","text":"Stable prefix"},{"type":"text","text":format!("{HEADER}\n{INSTRUCTIONS}")}]),
            format!("Stable prefix\n\n{INSTRUCTIONS}"),
        ),
        (
            "billing header mentioned after real instructions",
            json!(format!("Document {HEADER}\n{HEADER}\n{INSTRUCTIONS}")),
            format!("Document {HEADER}\n{HEADER}\n{INSTRUCTIONS}"),
        ),
        ("billing-only system message", json!(HEADER), String::new()),
    ];
    for (name, system, want) in cases {
        let body = json!({"messages":[{"role":"system","content":system},{"role":"user","content":user_text}]});
        let out = parse(&ensure_claude_messages(
            &serde_json::to_vec(&body).unwrap(),
            "claude-sonnet-4",
        ));
        let got = out
            .get("system")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert_eq!(got, want, "{name}");
        assert_eq!(out["messages"].as_array().unwrap().len(), 1, "{name}");
        assert_eq!(
            out["messages"][0]["content"],
            user_text.as_str(),
            "{name}: user content must not be stripped"
        );
    }
}

#[test]
fn developer_role_becomes_system() {
    // go: internal/proxy/executor/claude_developer_role_test.go::TestEnsureClaudeMessages_DeveloperRoleBecomesSystem
    let input = br#"{"messages":[{"role":"developer","content":"be terse"},{"role":"user","content":"hi"}]}"#;
    let out = text(&ensure_claude_messages(input, "claude-sonnet-5"));
    assert!(
        !out.contains("\"developer\""),
        "developer role leaked to Claude: {out}"
    );
    assert!(
        out.contains("\"system\":\"be terse\""),
        "developer text not in system: {out}"
    );
}

fn every_turn_has_content(turns: &[Value]) {
    for (index, turn) in turns.iter().enumerate() {
        match &turn["content"] {
            Value::String(content) => assert!(
                !content.trim().is_empty(),
                "messages[{index}] carries a blank string"
            ),
            Value::Array(content) => assert!(
                !content.is_empty(),
                "messages[{index}] carries an empty array"
            ),
            _ => {}
        }
    }
}

#[test]
fn empty_turn_cleanup() {
    // go: internal/proxy/executor/claude_empty_content_test.go::TestEnsureClaudeMessagesFor_EmptyTurnCleanup
    let cases: [(&str, &str, &str, &[&str], &str); 7] = [
        (
            "empty assistant turn mid-conversation is dropped",
            "minimax-code",
            r#"{"model":"m","messages":[{"role":"user","content":"hi"},{"role":"assistant","content":[]},{"role":"user","content":"again"}]}"#,
            &["user", "user"],
            "",
        ),
        (
            "whitespace-only assistant turn is dropped",
            "minimax-code",
            r#"{"model":"m","messages":[{"role":"user","content":"hi"},{"role":"assistant","content":"   "},{"role":"user","content":"again"}]}"#,
            &["user", "user"],
            "",
        ),
        (
            "same cleanup on the zen messages lane",
            "opencode-zen",
            r#"{"model":"m","messages":[{"role":"user","content":"hi"},{"role":"assistant","content":[]},{"role":"user","content":"again"}]}"#,
            &["user", "user"],
            "",
        ),
        (
            "emptied trailing user turn is replaced by the placeholder",
            "minimax-code",
            r#"{"model":"m","messages":[{"role":"user","content":"hi"},{"role":"assistant","content":"yo"},{"role":"user","content":[]}]}"#,
            &["user", "assistant", "user"],
            "Continue.",
        ),
        (
            "contentful conversation is left alone",
            "minimax-code",
            r#"{"model":"m","messages":[{"role":"user","content":"hi"},{"role":"assistant","content":"yo"},{"role":"user","content":"again"}]}"#,
            &["user", "assistant", "user"],
            "",
        ),
        (
            "container_upload-only turn counts as content",
            "minimax-code",
            r#"{"model":"m","messages":[{"role":"user","content":[{"type":"container_upload","file_id":"file_1"}]}]}"#,
            &["user"],
            "",
        ),
        (
            "tool loop survives the cleanup",
            "minimax-code",
            r#"{"model":"m","messages":[{"role":"user","content":"hi"},{"role":"assistant","content":"","tool_calls":[{"id":"call_1","type":"function","function":{"name":"f","arguments":"{}"}}]},{"role":"tool","tool_call_id":"call_1","content":"42"}]}"#,
            &["user", "assistant", "user"],
            "",
        ),
    ];
    for (name, provider, body, want_roles, want_tail) in cases {
        let out = ensure_claude_messages_for(body.as_bytes(), provider, "m");
        let turns = parse(&out)["messages"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let roles: Vec<&str> = turns
            .iter()
            .map(|turn| turn["role"].as_str().unwrap_or_default())
            .collect();
        assert_eq!(roles, want_roles, "{name}: {}", text(&out));
        every_turn_has_content(&turns);
        if !want_tail.is_empty() {
            let tail = turns.last().unwrap()["content"].to_string();
            assert!(
                tail.contains(want_tail),
                "{name}: trailing turn = {tail}, want it to carry {want_tail:?}"
            );
        }
    }
}

#[test]
fn fully_emptied_conversation_keeps_its_turns() {
    // go: internal/proxy/executor/claude_empty_content_test.go::TestEnsureClaudeMessagesFor_FullyEmptiedConversationKeepsItsTurns
    let out = ensure_claude_messages_for(
        br#"{"model":"m","messages":[{"role":"user","content":[]}]}"#,
        "minimax-code",
        "m",
    );
    let turns = parse(&out)["messages"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(
        turns.len(),
        1,
        "messages = {}, want the single caller turn kept",
        text(&out)
    );
    assert_eq!(turns[0]["role"], "user");
}

const PNG_B64: &str = "iVBORw0KGgo=";

fn claude_messages_of(input: &str) -> Vec<Value> {
    let out = ensure_claude_messages_for(input.as_bytes(), "claude", "claude-sonnet-5-5");
    parse(&out)["messages"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

fn assert_no_image_url(value: &impl serde::Serialize) {
    let rendered = serde_json::to_string(value).unwrap();
    assert!(
        !rendered.contains("image_url"),
        "OpenAI image_url leaked into the Claude body: {rendered}"
    );
}

fn content_blocks(message: &Value) -> Vec<Value> {
    message["content"]
        .as_array()
        .unwrap_or_else(|| panic!("content is not an array: {message}"))
        .clone()
}

fn assert_base64_image(block: &Value) {
    let source = &block["source"];
    assert!(
        block["type"] == "image"
            && source["type"] == "base64"
            && source["media_type"] == "image/png"
            && source["data"] == PNG_B64,
        "not a Claude base64 image block: {block}"
    );
}

#[test]
fn user_image_url_becomes_image_block() {
    // go: internal/proxy/executor/claude_images_test.go::TestEnsureClaudeMessages_UserImageURLBecomesImageBlock
    let messages = claude_messages_of(&format!(
        r#"{{"model":"claude-sonnet-5-5","messages":[{{"role":"user","content":[{{"type":"text","text":"what colour?"}},{{"type":"image_url","image_url":{{"url":"data:image/png;base64,{PNG_B64}"}}}}]}}]}}"#
    ));
    assert_no_image_url(&messages);
    let blocks = content_blocks(&messages[0]);
    assert_eq!(blocks[0]["type"], "text", "text part must survive");
    assert_base64_image(&blocks[1]);
}

#[test]
fn remote_image_url_becomes_url_source() {
    // go: internal/proxy/executor/claude_images_test.go::TestEnsureClaudeMessages_RemoteImageURLBecomesURLSource
    let messages = claude_messages_of(
        r#"{"model":"claude-sonnet-5-5","messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"https://example.com/a.png"}}]}]}"#,
    );
    assert_no_image_url(&messages);
    let source = &content_blocks(&messages[0])[0]["source"];
    assert!(
        source["type"] == "url" && source["url"] == "https://example.com/a.png",
        "remote image must become a url source: {source}"
    );
}

#[test]
fn bare_string_image_url() {
    // go: internal/proxy/executor/claude_images_test.go::TestEnsureClaudeMessages_BareStringImageURL
    let messages = claude_messages_of(&format!(
        r#"{{"model":"claude-sonnet-5-5","messages":[{{"role":"user","content":[{{"type":"image_url","image_url":"data:image/png;base64,{PNG_B64}"}}]}}]}}"#
    ));
    assert_no_image_url(&messages);
    assert_base64_image(&content_blocks(&messages[0])[0]);
}

#[test]
fn tool_result_image_turn() {
    // go: internal/proxy/executor/claude_images_test.go::TestEnsureClaudeMessages_ToolResultImageTurn
    let messages = claude_messages_of(&format!(
        r#"{{"model":"claude-sonnet-5-5","messages":[
        {{"role":"user","content":"screenshot it"}},
        {{"role":"assistant","content":null,"tool_calls":[{{"id":"c1","type":"function","function":{{"name":"shot","arguments":"{{}}"}}}}]}},
        {{"role":"tool","tool_call_id":"c1","content":"(see attached image)"}},
        {{"role":"user","content":[{{"type":"text","text":"Attached image(s) from tool result:"}},
            {{"type":"image_url","image_url":{{"url":"data:image/png;base64,{PNG_B64}"}}}}]}}]}}"#
    ));
    assert_no_image_url(&messages);
    let blocks = content_blocks(&messages[2]);
    assert_eq!(
        blocks[0]["type"], "tool_result",
        "tool_result must stay first"
    );
    assert_base64_image(&blocks[2]);
}

#[test]
fn tool_result_content_image() {
    // go: internal/proxy/executor/claude_images_test.go::TestEnsureClaudeMessages_ToolResultContentImage
    let messages = claude_messages_of(&format!(
        r#"{{"model":"claude-sonnet-5-5","messages":[
        {{"role":"user","content":"go"}},
        {{"role":"assistant","content":null,"tool_calls":[{{"id":"c1","type":"function","function":{{"name":"shot","arguments":"{{}}"}}}}]}},
        {{"role":"tool","tool_call_id":"c1","content":[{{"type":"text","text":"shot"}},
            {{"type":"image_url","image_url":{{"url":"data:image/png;base64,{PNG_B64}"}}}}]}}]}}"#
    ));
    assert_no_image_url(&messages);
    let result = &content_blocks(&messages[2])[0];
    assert!(
        result["type"] == "tool_result" && result["tool_use_id"] == "c1",
        "tool_result lost: {result}"
    );
    let inner = result["content"].as_array().unwrap();
    assert_eq!(inner[0]["type"], "text", "tool_result text lost");
    assert_base64_image(&inner[1]);
}

#[test]
fn assistant_tool_calls_keeps_images() {
    // go: internal/proxy/executor/claude_images_test.go::TestEnsureClaudeMessages_AssistantToolCallsKeepsImages
    let messages = claude_messages_of(&format!(
        r#"{{"model":"claude-sonnet-5-5","messages":[
        {{"role":"user","content":"go"}},
        {{"role":"assistant","content":[{{"type":"image_url","image_url":{{"url":"data:image/png;base64,{PNG_B64}"}}}}],
            "tool_calls":[{{"id":"c1","type":"function","function":{{"name":"x","arguments":"{{}}"}}}}]}},
        {{"role":"tool","tool_call_id":"c1","content":"ok"}}]}}"#
    ));
    assert_no_image_url(&messages);
    assert_base64_image(&content_blocks(&messages[1])[0]);
}

#[test]
fn unrepresentable_image_dropped() {
    // go: internal/proxy/executor/claude_images_test.go::TestEnsureClaudeMessages_UnrepresentableImageDropped
    let messages = claude_messages_of(
        r#"{"model":"claude-sonnet-5-5","messages":[{"role":"user","content":[{"type":"text","text":"hi"},
            {"type":"image_url","image_url":{"url":"file:///etc/passwd"}},
            {"type":"image_url","image_url":{"url":"data:image/png,notbase64"}}]}]}"#,
    );
    assert_no_image_url(&messages);
    let blocks = content_blocks(&messages[0]);
    assert!(
        blocks.len() == 1 && blocks[0]["type"] == "text",
        "only the text part must remain: {blocks:?}"
    );
}

#[test]
fn convert_claude_image_parts_no_image_is_untouched() {
    // go: internal/proxy/executor/claude_images_test.go::TestConvertClaudeImageParts_NoImageIsUntouched
    let input = json!([{"type":"text","text":"hi"}]);
    assert!(
        matches!(convert_claude_image_parts(&input), std::borrow::Cow::Borrowed(borrowed) if std::ptr::eq(borrowed, &input)),
        "a content array without images must be returned as-is"
    );
    let plain = json!("plain");
    assert_eq!(
        convert_claude_image_parts(&plain).as_ref(),
        &plain,
        "string content must be returned as-is"
    );
}

#[test]
fn convert_claude_image_parts_does_not_mutate_input() {
    // go: internal/proxy/executor/claude_images_test.go::TestConvertClaudeImageParts_DoesNotMutateInput
    let input = json!([{"type":"image_url","image_url":{"url":format!("data:image/png;base64,{PNG_B64}")}}]);
    let converted = convert_claude_image_parts(&input).into_owned();
    assert_eq!(input[0]["type"], "image_url", "input was mutated: {input}");
    assert_eq!(converted[0]["type"], "image");
}

const UNREPRESENTABLE_IMG: &str = r#"{"type":"image_url","image_url":{"url":"file:///tmp/a.png"}}"#;

#[test]
fn all_dropped_user_turn_is_removed() {
    // go: internal/proxy/executor/claude_images_test.go::TestEnsureClaudeMessages_AllDroppedUserTurnIsRemoved
    let messages = claude_messages_of(&format!(
        r#"{{"model":"claude-sonnet-5-5","messages":[
        {{"role":"user","content":"hello"}},
        {{"role":"assistant","content":"ok"}},
        {{"role":"user","content":[{UNREPRESENTABLE_IMG}]}},
        {{"role":"assistant","content":"saw it"}},
        {{"role":"user","content":"again"}}]}}"#
    ));
    for (index, message) in messages.iter().enumerate() {
        assert!(
            !message["content"].as_array().is_some_and(Vec::is_empty),
            "message {index} still has empty content: {messages:?}"
        );
        assert!(
            message
                .as_object()
                .unwrap()
                .keys()
                .all(|key| key == "role" || key == "content"),
            "internal marker leaked into message {index}: {message}"
        );
    }
    let roles: Vec<&str> = messages
        .iter()
        .map(|message| message["role"].as_str().unwrap())
        .collect();
    assert_eq!(
        roles,
        ["user", "assistant", "user"],
        "want 3 messages after the drop and same-role merge: {messages:?}"
    );
}

#[test]
fn all_dropped_only_turn_is_kept() {
    // go: internal/proxy/executor/claude_images_test.go::TestEnsureClaudeMessages_AllDroppedOnlyTurnIsKept
    let messages = claude_messages_of(&format!(
        r#"{{"model":"claude-sonnet-5-5","messages":[{{"role":"user","content":[{UNREPRESENTABLE_IMG}]}}]}}"#
    ));
    assert_eq!(
        messages.len(),
        1,
        "an emptied-only conversation must keep its turn, got {messages:?}"
    );
    assert!(
        messages[0]
            .as_object()
            .unwrap()
            .keys()
            .all(|key| key == "role" || key == "content"),
        "internal marker leaked: {}",
        messages[0]
    );
}

#[test]
fn partially_dropped_turn_survives() {
    // go: internal/proxy/executor/claude_images_test.go::TestEnsureClaudeMessages_PartiallyDroppedTurnSurvives
    let messages = claude_messages_of(&format!(
        r#"{{"model":"claude-sonnet-5-5","messages":[{{"role":"user","content":[{{"type":"text","text":"look"}},{UNREPRESENTABLE_IMG}]}}]}}"#
    ));
    assert!(
        messages.len() == 1 && content_blocks(&messages[0]).len() == 1,
        "the text part must survive: {messages:?}"
    );
}

#[test]
fn emptied_by_image_drop_client_empty_array_is_not_reported() {
    // go: internal/proxy/executor/claude_images_test.go::TestEmptiedByImageDrop_ClientEmptyArrayIsNotReported
    assert!(
        !emptied_by_image_drop(&json!([]), &json!([])),
        "a client-sent empty array must not be reported as emptied by the drop"
    );
    assert!(
        !emptied_by_image_drop(&json!("plain"), &json!("plain")),
        "string content must not be reported"
    );
    assert!(
        emptied_by_image_drop(&json!([{"type":"image_url"}]), &json!([])),
        "an array reduced to nothing must be reported"
    );
}

#[test]
fn claude_image_block_data_uri_media_type() {
    // go: internal/proxy/executor/claude_images_test.go::TestClaudeImageBlock_DataURIMediaType
    let cases = [
        ("data:image/png;base64,AAAA", Some("image/png")),
        ("data:image/svg+xml;base64,AAAA", Some("image/svg+xml")),
        ("data:image/png;charset=utf-8;base64,AAAA", None),
        ("data:image/png;name=a.png;base64,AAAA", None),
        ("data:image/png;base64,", None),
        ("data:;base64,AAAA", None),
        ("data:image/png,AAAA", None),
        ("data:image/png;BASE64,AAAA", None),
    ];
    for (url, want) in cases {
        let block = claude_image_block(&json!({"image_url":{"url":url}}));
        match (block, want) {
            (None, None) => {}
            (Some(block), Some(media)) => assert_eq!(block["source"]["media_type"], media, "{url}"),
            (block, want) => panic!("{url}: kept={:?}, want {want:?}", block.is_some()),
        }
    }
}

#[test]
fn drops_replayed_reasoning_content() {
    // go: internal/proxy/executor/claude_reasoning_replay_test.go::TestEnsureClaudeMessages_DropsReplayedReasoningContent
    let body = br#"{"model":"cc/claude-sonnet-5-5","max_tokens":2048,"messages":[
        {"role":"user","content":"list the files"},
        {"role":"assistant","content":"","reasoning_content":"I should call bash",
         "tool_calls":[{"id":"toolu_1","type":"function","function":{"name":"bash","arguments":"{\"command\":\"ls\"}"}}]},
        {"role":"tool","tool_call_id":"toolu_1","content":"PROJETO.md"},
        {"role":"assistant","content":"done","reasoning_content":"no tool call here","refusal":null}]}"#;
    let out = text(&ensure_claude_messages(body, "cc/claude-sonnet-5-5"));
    for key in ["reasoning_content", "refusal", "tool_calls"] {
        assert!(
            !out.contains(&format!("\"{key}\"")),
            "{key:?} reached the Claude body: {out}"
        );
    }
    for want in [
        r#""type":"tool_use""#,
        r#""tool_use_id":"toolu_1""#,
        r#""content":"done""#,
    ] {
        assert!(out.contains(want), "conversion lost {want}: {out}");
    }
}

#[test]
fn message_keys_are_allowlisted() {
    // go: internal/proxy/executor/claude_reasoning_replay_test.go::TestEnsureClaudeMessages_MessageKeysAreAllowlisted
    let body = br#"{"messages":[{"role":"assistant","content":"hi","reasoning":{"effort":"high"},"reasoning_details":[{"type":"reasoning.text"}],"annotations":[],"audio":{"id":"a_1"}}]}"#;
    let out = text(&ensure_claude_messages(body, "m"));
    for key in ["reasoning", "reasoning_details", "annotations", "audio"] {
        assert!(
            !out.contains(&format!("\"{key}\"")),
            "{key:?} survived: {out}"
        );
    }
    assert!(
        out.contains(r#""content":"hi""#),
        "the assistant text was dropped: {out}"
    );
}

#[test]
fn thinking_display_survives_the_cleanup() {
    // go: internal/proxy/executor/claude_reasoning_replay_test.go::TestEnsureClaudeMessages_ThinkingDisplaySurvivesTheCleanup
    let out = ensure_claude_messages(
        br#"{"reasoning_effort":"high","messages":[{"role":"assistant","content":"hi","reasoning_content":"x"}]}"#,
        "claude-haiku-4-5",
    );
    assert!(
        !text(&out).contains("\"reasoning_content\""),
        "reasoning_content survived: {}",
        text(&out)
    );
    assert!(
        wants_thinking_summaries(&out),
        "the thinking request was lost with the messages rebuild: {}",
        text(&out)
    );
}

#[test]
fn structured_output() {
    // go: internal/proxy/executor/claude_structured_output_test.go::TestEnsureClaudeMessages_StructuredOutput
    let cases = [
        (
            "json_schema without tools becomes forced tool",
            r#"{"model":"claude-sonnet-4-5","messages":[{"role":"user","content":"hi"}],"response_format":{"type":"json_schema","json_schema":{"name":"Answer","schema":{"type":"object","properties":{"answer":{"type":"string"}},"required":["answer"]}}}}"#,
            true,
            "",
        ),
        (
            "json_object becomes system instruction",
            r#"{"model":"claude-sonnet-4-5","messages":[{"role":"user","content":"hi"}],"response_format":"json_object"}"#,
            false,
            "single valid JSON object",
        ),
        (
            "client tools keep the system-instruction fallback",
            r#"{"model":"claude-sonnet-4-5","messages":[{"role":"user","content":"hi"}],"tools":[{"type":"function","function":{"name":"get_weather","parameters":{"type":"object"}}}],"response_format":{"type":"json_schema","json_schema":{"name":"Answer","schema":{"type":"object","properties":{"answer":{"type":"string"}}}}}}"#,
            false,
            "JSON schema",
        ),
        (
            "no response_format passes through",
            r#"{"model":"claude-sonnet-4-5","messages":[{"role":"user","content":"hi"}]}"#,
            false,
            "",
        ),
    ];
    for (name, body, want_forced, want_system) in cases {
        let out = parse(&ensure_claude_messages(
            body.as_bytes(),
            "claude-sonnet-4-5",
        ));
        assert!(
            out.get("response_format").is_none(),
            "{name}: response_format must be removed, got {}",
            out["response_format"]
        );
        if want_forced {
            let tools = out["tools"]
                .as_array()
                .unwrap_or_else(|| panic!("{name}: expected one forced tool"));
            assert_eq!(tools.len(), 1, "{name}");
            assert_eq!(tools[0]["name"], "busbar_structured_output", "{name}");
            assert!(
                tools[0].get("input_schema").is_some(),
                "{name}: forced tool missing input_schema"
            );
            assert!(
                out["tool_choice"]["type"] == "tool"
                    && out["tool_choice"]["name"] == "busbar_structured_output",
                "{name}: tool_choice = {}, want pinned to the forced tool",
                out["tool_choice"]
            );
            continue;
        }
        if !want_system.is_empty() {
            let system = out["system"].as_str().unwrap_or_default();
            assert!(
                system.contains(want_system),
                "{name}: system = {system:?}, want it to contain {want_system:?}"
            );
        }
    }
}

#[test]
fn structured_output_thinking_on() {
    // go: internal/proxy/executor/claude_structured_output_test.go::TestEnsureClaudeMessages_StructuredOutput_ThinkingOn
    let body = br#"{"model":"claude-sonnet-4-5","messages":[{"role":"user","content":"hi"}],"thinking":{"type":"enabled","budget_tokens":2048},"response_format":{"type":"json_schema","json_schema":{"name":"Answer","schema":{"type":"object","properties":{"answer":{"type":"string"}}}}}}"#;
    let out = parse(&ensure_claude_messages(body, "claude-sonnet-4-5"));
    assert!(
        out.get("tool_choice").is_none(),
        "thinking on must not pin a tool_choice, got {}",
        out["tool_choice"]
    );
    let system = out["system"].as_str().unwrap_or_default();
    assert!(
        system.contains("JSON schema"),
        "system = {system:?}, want the schema instruction"
    );
}

#[test]
fn enforce_thinking_sampling() {
    // go: internal/proxy/executor/claude_thinking_sampling_test.go::TestEnforceClaudeThinkingSampling
    let cases = [
        (
            r#"{"model":"claude-3-7-sonnet","thinking":{"type":"enabled","budget_tokens":2048},"temperature":0.7}"#,
            Some(1.0),
            false,
        ),
        (
            r#"{"model":"claude-3-7-sonnet","thinking":{"type":"enabled","budget_tokens":2048},"top_p":0.9}"#,
            Some(1.0),
            false,
        ),
        (
            r#"{"model":"claude-3-7-sonnet","thinking":{"type":"adaptive"},"temperature":0.5,"top_p":0.8}"#,
            Some(1.0),
            false,
        ),
        (
            r#"{"model":"claude-3-7-sonnet","thinking":{"type":"enabled","budget_tokens":2048}}"#,
            None,
            false,
        ),
        (
            r#"{"model":"claude-3-7-sonnet","thinking":{"type":"disabled"},"temperature":0.7}"#,
            Some(0.7),
            false,
        ),
    ];
    for (input, want_temp, want_top_p) in cases {
        let mut map = object(serde_json::from_str(input).unwrap());
        enforce_claude_thinking_sampling(&mut map);
        assert_eq!(
            map.get("temperature").and_then(Value::as_f64),
            want_temp,
            "{input}"
        );
        assert_eq!(map.contains_key("top_p"), want_top_p, "{input}");
    }
}

#[test]
fn thinking_temperature_sampling() {
    // go: internal/proxy/executor/claude_thinking_sampling_test.go::TestEnsureClaudeMessagesFor_ThinkingTemperatureSampling
    let without = r#"{"model":"claude-3-7-sonnet","messages":[{"role":"user","content":"hi"}],"reasoning_effort":"high"}"#;
    let out = parse(&ensure_claude_messages_for(
        without.as_bytes(),
        "claude",
        "claude-3-7-sonnet",
    ));
    assert!(
        out.get("temperature").is_none(),
        "expected no temperature injected when omitted, got {}",
        out["temperature"]
    );
    let with = r#"{"model":"claude-3-7-sonnet","messages":[{"role":"user","content":"hi"}],"reasoning_effort":"high","temperature":0.3}"#;
    let out = parse(&ensure_claude_messages_for(
        with.as_bytes(),
        "claude",
        "claude-3-7-sonnet",
    ));
    assert_eq!(
        out["temperature"].as_f64(),
        Some(1.0),
        "expected temperature=1.0, got {}",
        out["temperature"]
    );
}

#[test]
fn thinking_display() {
    // go: internal/proxy/executor/claude_thinking_test.go::TestEnsureClaudeMessages_ThinkingDisplay
    let cases = [
        (
            r#"{"model":"m","reasoning_effort":"high","messages":[{"role":"user","content":"hi"}]}"#,
            "summarized",
        ),
        (
            r#"{"model":"m","reasoning_effort":"minimal","messages":[{"role":"user","content":"hi"}]}"#,
            "summarized",
        ),
        (
            r#"{"model":"m","reasoning":{"summary":"auto"},"messages":[{"role":"user","content":"hi"}]}"#,
            "summarized",
        ),
        (
            r#"{"model":"m","messages":[{"role":"user","content":"hi"}]}"#,
            "",
        ),
        (
            r#"{"model":"m","reasoning_effort":"none","messages":[{"role":"user","content":"hi"}]}"#,
            "",
        ),
        (
            r#"{"model":"m","reasoning":{"summary":"none"},"messages":[{"role":"user","content":"hi"}]}"#,
            "",
        ),
        (
            r#"{"model":"m","thinking":{"display":"summarized"},"messages":[{"role":"user","content":"hi"}]}"#,
            "summarized",
        ),
        (
            r#"{"model":"m","thinking":{"display":"none"},"reasoning_effort":"high","messages":[{"role":"user","content":"hi"}]}"#,
            "none",
        ),
    ];
    for (body, want) in cases {
        let out = ensure_claude_messages(body.as_bytes(), "m");
        assert_eq!(
            wants_thinking_summaries(&out),
            want == "summarized",
            "{body} -> {}",
            text(&out)
        );
        if !want.is_empty() {
            assert_eq!(parse(&out)["thinking"]["display"], want, "{body}");
        }
    }
}

#[test]
fn strips_openai_only_fields() {
    // go: internal/proxy/executor/claude_thinking_test.go::TestEnsureClaudeMessages_StripsOpenAIOnlyFields
    let out = ensure_claude_messages(
        br#"{"model":"m","reasoning_effort":"high","stream_options":{"x":1},"store":true,"n":1,"messages":[{"role":"user","content":"hi"}]}"#,
        "m",
    );
    let parsed = parse(&out);
    for key in ["reasoning_effort", "stream_options", "store", "n"] {
        assert!(
            parsed.get(key).is_none(),
            "{key:?} survived the conversion: {}",
            text(&out)
        );
    }
    assert!(
        wants_thinking_summaries(&out),
        "thinking.display was dropped along with reasoning_effort: {}",
        text(&out)
    );
}

#[test]
fn thinking_type() {
    // go: internal/proxy/executor/claude_thinking_test.go::TestEnsureClaudeMessages_ThinkingType
    let user = r#""messages":[{"role":"user","content":"hi"}]"#;
    let cases: Vec<(&str, String, &str, &str, i64, &str)> = vec![
        (
            "adaptive model",
            format!(r#"{{"reasoning_effort":"high",{user}}}"#),
            "claude-sonnet-5",
            "adaptive",
            0,
            "high",
        ),
        (
            "adaptive minimal clamps to low",
            format!(r#"{{"reasoning_effort":"minimal",{user}}}"#),
            "claude-sonnet-5",
            "adaptive",
            0,
            "low",
        ),
        (
            "budget model",
            format!(r#"{{"reasoning_effort":"low","max_tokens":8000,{user}}}"#),
            "claude-haiku-4-5",
            "enabled",
            1024,
            "",
        ),
        (
            "max_tokens raised instead of crushing the budget",
            format!(r#"{{"reasoning_effort":"high","max_tokens":4096,{user}}}"#),
            "claude-haiku-4-5",
            "enabled",
            24576,
            "",
        ),
        (
            "fable 5 is adaptive, not budget",
            format!(r#"{{"reasoning_effort":"high",{user}}}"#),
            "claude-fable-5",
            "adaptive",
            0,
            "high",
        ),
        (
            "responses effort",
            format!(r#"{{"reasoning":{{"effort":"medium"}},{user}}}"#),
            "claude-sonnet-5",
            "adaptive",
            0,
            "medium",
        ),
        (
            "explicit type is kept",
            format!(r#"{{"reasoning_effort":"high","thinking":{{"type":"disabled"}},{user}}}"#),
            "claude-sonnet-5",
            "disabled",
            0,
            "",
        ),
        (
            "none sends no thinking",
            format!(r#"{{"reasoning_effort":"none",{user}}}"#),
            "claude-sonnet-5",
            "",
            0,
            "",
        ),
        (
            "responses none+summary is disabled, never typeless",
            format!(r#"{{"reasoning":{{"summary":"auto","effort":"none"}},{user}}}"#),
            "claude-sonnet-5",
            "disabled",
            0,
            "",
        ),
        (
            "responses summary without effort is typed",
            format!(r#"{{"reasoning":{{"summary":"auto"}},{user}}}"#),
            "claude-sonnet-5",
            "adaptive",
            0,
            "medium",
        ),
        (
            "no ask sends no thinking",
            format!("{{{user}}}"),
            "claude-sonnet-5",
            "",
            0,
            "",
        ),
    ];
    for (name, body, model, want_type, want_budget, want_effort) in cases {
        let out = ensure_claude_messages(body.as_bytes(), model);
        let parsed = parse(&out);
        let thinking = &parsed["thinking"];
        assert_eq!(
            thinking["type"].as_str().unwrap_or_default(),
            want_type,
            "{name}: {}",
            text(&out)
        );
        if want_type.is_empty() {
            assert!(
                thinking.is_null(),
                "{name}: thinking should be absent: {}",
                text(&out)
            );
        }
        if want_budget != 0 {
            assert_eq!(
                thinking["budget_tokens"].as_i64(),
                Some(want_budget),
                "{name}"
            );
        }
        if !want_effort.is_empty() {
            assert_eq!(parsed["output_config"]["effort"], want_effort, "{name}");
        }
        assert!(
            parsed.get("reasoning_effort").is_none(),
            "{name}: reasoning_effort survived: {}",
            text(&out)
        );
    }
}

#[test]
fn thinking_max_tokens() {
    // go: internal/proxy/executor/claude_thinking_test.go::TestEnsureClaudeMessages_ThinkingMaxTokens
    let numbers = |out: &[u8]| {
        let parsed = parse(out);
        (
            parsed["thinking"]["budget_tokens"].as_f64().unwrap_or(0.0),
            parsed["max_tokens"].as_f64().unwrap_or(0.0),
        )
    };
    // the default (Busbar 1's, Go has 4096) leaves room for the budget
    let out = ensure_claude_messages(
        br#"{"reasoning_effort":"high","messages":[{"role":"user","content":"hi"}]}"#,
        "claude-haiku-4-5",
    );
    assert_eq!(numbers(&out), (24576.0, 64000.0), "{}", text(&out));
    // a larger client max_tokens is untouched
    let out = ensure_claude_messages(
        br#"{"reasoning_effort":"low","max_tokens":8000,"messages":[{"role":"user","content":"hi"}]}"#,
        "claude-haiku-4-5",
    );
    assert_eq!(numbers(&out), (1024.0, 8000.0), "{}", text(&out));
}

// Busbar 1 `adjustMaxTokens` and `prepareClaudeRequest`.
#[test]
fn a_client_without_a_limit_gets_64000_or_the_models_own_limit() {
    let numbers = |provider: &str, model: &str, fields: &str| {
        let body = format!(r#"{{{fields}"messages":[{{"role":"user","content":"hi"}}]}}"#);
        let sent = parse(&ensure_claude_messages_for(body.as_bytes(), provider, model));
        (sent["max_tokens"].as_i64().unwrap(), sent["thinking"]["budget_tokens"].as_i64())
    };
    for (model, limit) in [
        ("claude-sonnet-5-5", 64_000),
        ("claude-sonnet-4-5-20250929", 64_000),
        ("claude-opus-4-1-20250805", 32_000),
        ("claude-opus-4-20250514", 32_000),
        ("claude-3-5-haiku-20241022", 8_192),
        ("claude-3-haiku-20240307", 4_096),
        ("a-model-of-my-own", 64_000),
    ] {
        assert_eq!(numbers("anthropic", model, ""), (limit, None), "{model}");
        assert_eq!(numbers("anthropic", model, r#""max_tokens":0,"#), (limit, None), "{model}");
        assert_eq!(numbers("anthropic", model, r#""max_tokens":900,"#), (900, None), "{model}");
    }
    assert_eq!(numbers("anthropic", "claude-sonnet-5-5", r#""max_tokens":100000,"#), (100_000, None));
    // The largest effort stays below the limit and leaves room for the answer.
    let max = r#""reasoning_effort":"max","#;
    assert_eq!(numbers("anthropic", "claude-sonnet-4-5", max), (64_000, Some(62_976)));
    assert_eq!(numbers("anthropic", "claude-opus-4-1", max), (32_000, Some(30_976)));
}

#[test]
fn uses_lane_provider() {
    // go: internal/proxy/executor/claude_thinking_test.go::TestEnsureClaudeMessagesFor_UsesLaneProvider
    let model = "MiniMax-M3";
    let lane =
        busbar_providers::caps::get_capabilities_for_model("minimax-code", model).thinking_format;
    if lane == busbar_providers::caps::get_capabilities_for_model("claude", model).thinking_format {
        return; // the Go test skips when the capability tables agree
    }
    let out = ensure_claude_messages_for(
        br#"{"reasoning_effort":"high","messages":[{"role":"user","content":"hi"}]}"#,
        "minimax-code",
        model,
    );
    let kind = parse(&out)["thinking"]["type"].clone();
    let want = if lane == "claude-adaptive" {
        "adaptive"
    } else {
        "enabled"
    };
    assert_eq!(kind, want, "{}", text(&out));
}

#[test]
fn zed_haiku_uses_adaptive() {
    // go: internal/proxy/executor/claude_thinking_test.go::TestEnsureClaudeMessagesFor_zedHaikuUsesAdaptive
    let model = "claude-haiku-5-5";
    assert_eq!(
        busbar_providers::caps::get_capabilities_for_model("zed", model).thinking_format,
        "claude-adaptive"
    );
    assert_eq!(
        busbar_providers::caps::get_capabilities_for_model("anthropic", model).thinking_format,
        "claude-adaptive"
    );
    let body = br#"{"reasoning_effort":"high","messages":[{"role":"user","content":"hi"}]}"#;
    let out = parse(&ensure_claude_messages_for(body, "zed", model));
    assert_eq!(out["thinking"]["type"], "adaptive", "{out}");
    assert!(
        out["thinking"].get("budget_tokens").is_none(),
        "adaptive must have none: {out}"
    );
    assert!(
        out["output_config"]["effort"]
            .as_str()
            .is_some_and(|effort| !effort.is_empty()),
        "output_config.effort missing: {out}"
    );
    let other = parse(&ensure_claude_messages_for(body, "anthropic", model));
    assert_eq!(other["thinking"]["type"], "adaptive", "{other}");
    assert!(other["thinking"].get("budget_tokens").is_none(), "{other}");
}

#[test]
fn openai_thinking_display_second_copy() {
    // go: internal/proxy/executor/claude_thinking_test.go::TestOpenAIThinkingDisplaySecondCopy
    let cases = [
        (
            "reasoning.summary detailed",
            json!({"reasoning":{"summary":"detailed"}}),
            "summarized",
        ),
        (
            "reasoning.summary auto",
            json!({"reasoning":{"summary":"auto"}}),
            "summarized",
        ),
        (
            "reasoning.summary none alone is not a request",
            json!({"reasoning":{"summary":"none"}}),
            "",
        ),
        (
            "reasoning empty summary falls through to effort",
            json!({"reasoning":{"summary":""},"reasoning_effort":"high"}),
            "summarized",
        ),
        (
            "reasoning summary none falls through to effort",
            json!({"reasoning":{"summary":"none"},"reasoning_effort":"high"}),
            "summarized",
        ),
        (
            "reasoning.effort only falls through to top-level effort",
            json!({"reasoning":{"effort":"high"},"reasoning_effort":"high"}),
            "summarized",
        ),
        (
            "reasoning non-map falls through to effort",
            json!({"reasoning":"x","reasoning_effort":"high"}),
            "summarized",
        ),
        (
            "reasoning_effort high",
            json!({"reasoning_effort":"high"}),
            "summarized",
        ),
        (
            "reasoning_effort minimal still asks for reasoning",
            json!({"reasoning_effort":"minimal"}),
            "summarized",
        ),
        (
            "reasoning_effort none opts out",
            json!({"reasoning_effort":"none"}),
            "",
        ),
        (
            "reasoning_effort NONE opts out case-insensitively",
            json!({"reasoning_effort":"NONE"}),
            "",
        ),
        (
            "reasoning_effort off opts out",
            json!({"reasoning_effort":"off"}),
            "",
        ),
        (
            "reasoning_effort minimal_off opts out",
            json!({"reasoning_effort":"minimal_off"}),
            "",
        ),
        (
            "reasoning_effort empty is not a request",
            json!({"reasoning_effort":""}),
            "",
        ),
        (
            "reasoning_effort non-string is not a request",
            json!({"reasoning_effort":5.0}),
            "",
        ),
        (
            "claude-native thinking block asks for nothing",
            json!({"thinking":{"type":"enabled","budget_tokens":1000.0}}),
            "",
        ),
        (
            "body without reasoning keys asks for nothing",
            json!({"model":"m"}),
            "",
        ),
    ];
    for (name, body, want) in cases {
        assert_eq!(openai_thinking_display(&object(body)), want, "{name}");
    }
}

#[test]
fn apply_claude_thinking_display_dialect_keys() {
    // go: internal/proxy/executor/claude_thinking_test.go::TestApplyClaudeThinkingDisplayDialectKeys
    let cases: Vec<(&str, Value, Option<Value>, bool)> = vec![
        (
            "explicit summarized display wins",
            json!({"thinking":{"display":"summarized"},"reasoning_effort":"high"}),
            Some(json!({"thinking":{"display":"summarized"},"reasoning_effort":"high"})),
            true,
        ),
        (
            "explicit none display is not overwritten",
            json!({"thinking":{"display":"none"},"reasoning_effort":"high"}),
            Some(json!({"thinking":{"display":"none"},"reasoning_effort":"high"})),
            true,
        ),
        (
            "empty display counts as unset",
            json!({"thinking":{"display":""},"reasoning_effort":"high"}),
            Some(json!({"thinking":{"display":"summarized"},"reasoning_effort":"high"})),
            true,
        ),
        (
            "non-string display counts as unset",
            json!({"thinking":{"display":5.0},"reasoning_effort":"high"}),
            Some(json!({"thinking":{"display":"summarized"},"reasoning_effort":"high"})),
            true,
        ),
        (
            "thinking non-map is replaced",
            json!({"thinking":"x","reasoning_effort":"high"}),
            Some(json!({"thinking":{"display":"summarized"},"reasoning_effort":"high"})),
            true,
        ),
        (
            "claude-native thinking fields survive untouched",
            json!({"thinking":{"type":"enabled","budget_tokens":1000.0}}),
            Some(json!({"thinking":{"type":"enabled","budget_tokens":1000.0}})),
            true,
        ),
        (
            "no ask creates no thinking block",
            json!({"model":"m"}),
            None,
            false,
        ),
        (
            "opt-out effort creates no thinking block",
            json!({"model":"m","reasoning_effort":"none"}),
            None,
            false,
        ),
        (
            "responses summary ask writes the display",
            json!({"reasoning":{"effort":"high","summary":"auto"}}),
            Some(
                json!({"reasoning":{"effort":"high","summary":"auto"},"thinking":{"display":"summarized"}}),
            ),
            true,
        ),
    ];
    for (name, input, want, _) in cases {
        let mut map = object(input);
        apply_claude_thinking_display(&mut map);
        match want {
            Some(want) => assert_eq!(Value::Object(map), want, "{name}"),
            None => assert!(
                !map.contains_key("thinking"),
                "{name}: thinking written: {map:?}"
            ),
        }
    }
}

#[test]
fn sanitize_claude_thinking_clamps_display() {
    // go: internal/proxy/executor/claude_thinking_test.go::TestSanitizeClaudeThinking
    let cases = [
        (
            "updates display is clamped to summarized",
            json!({"thinking":{"type":"adaptive","display":"updates"}}),
            json!({"thinking":{"type":"adaptive","display":"summarized"}}),
        ),
        (
            "highlights display is clamped to summarized",
            json!({"thinking":{"type":"adaptive","display":"highlights"}}),
            json!({"thinking":{"type":"adaptive","display":"summarized"}}),
        ),
        (
            "none display is clamped to omitted",
            json!({"thinking":{"type":"adaptive","display":"none"}}),
            json!({"thinking":{"type":"adaptive","display":"omitted"}}),
        ),
        (
            "summarized display is preserved",
            json!({"thinking":{"type":"adaptive","display":"summarized"}}),
            json!({"thinking":{"type":"adaptive","display":"summarized"}}),
        ),
        (
            "omitted display is preserved",
            json!({"thinking":{"type":"adaptive","display":"omitted"}}),
            json!({"thinking":{"type":"adaptive","display":"omitted"}}),
        ),
        (
            "disabled thinking strips display",
            json!({"thinking":{"type":"disabled","display":"summarized"}}),
            json!({"thinking":{"type":"disabled"}}),
        ),
        (
            "no thinking object leaves body alone",
            json!({"model":"claude-opus-5-5"}),
            json!({"model":"claude-opus-5-5"}),
        ),
    ];
    for (name, input, want) in cases {
        let mut map = object(input);
        sanitize_claude_thinking(&mut map);
        assert_eq!(Value::Object(map), want, "{name}");
    }
}

#[test]
fn claude_55_dotted_thinking() {
    // go: internal/proxy/executor/claude_thinking_test.go::TestEnsureMessagesFor_Claude55DottedThinking
    let tool = r#""tools":[{"name":"Bash","description":"Run","input_schema":{"type":"object"}}]"#;
    let main_loop = |choice: &str| {
        format!(
            r#"{{"max_tokens":32000,"stream":true,"thinking":{{"type":"adaptive","display":"summarized"}},"output_config":{{"effort":"high"}},{tool}{choice},"messages":[{{"role":"user","content":"go"}}]}}"#
        )
    };
    let off = r#"{"max_tokens":4096,"stream":false,"thinking":{"type":"disabled"},"messages":[{"role":"user","content":"Evaluate."}]}"#.to_owned();
    // (name, model, body, thinking, effort, tool)
    let cases: Vec<(&str, &str, String, &str, &str, &str)> = vec![
        (
            "opus-5.5 thinking-off never sends disabled",
            "claude-opus-5.5",
            off.clone(),
            "absent",
            "low",
            "",
        ),
        (
            "opus-5.5 mainloop keeps adaptive + display",
            "claude-opus-5.5",
            main_loop(""),
            "adaptive",
            "high",
            "",
        ),
        (
            "opus-5.5 forced tool choice downgraded to auto",
            "claude-opus-5.5",
            main_loop(r#","tool_choice":{"type":"any"}"#),
            "adaptive",
            "high",
            "auto",
        ),
        (
            "sonnet-5.5 thinking-off rewrites to between_tools",
            "claude-sonnet-5.5",
            off.clone(),
            "between_tools",
            "",
            "",
        ),
        (
            "sonnet-5.5 forced tool choice downgraded to auto",
            "claude-sonnet-5.5",
            main_loop(r#","tool_choice":{"type":"any"}"#),
            "adaptive",
            "high",
            "auto",
        ),
        (
            "opus-5 (no 5.5 rules) keeps disabled",
            "claude-opus-5",
            off,
            "disabled",
            "",
            "",
        ),
        (
            "opus-5.5 native required tool choice not downgraded",
            "claude-opus-5.5",
            main_loop(r#","tool_choice":{"type":"required"}"#),
            "adaptive",
            "high",
            "required",
        ),
    ];
    for (name, model, body, want_thinking, want_effort, want_tool) in cases {
        let out = parse(&ensure_claude_messages_for(
            body.as_bytes(),
            "github",
            model,
        ));
        if want_thinking == "absent" {
            assert!(
                out.get("thinking").is_none(),
                "{name}: thinking must be absent, got {}",
                out["thinking"]
            );
        } else {
            assert_eq!(out["thinking"]["type"], want_thinking, "{name}: {out}");
        }
        if !want_effort.is_empty() {
            assert_eq!(out["output_config"]["effort"], want_effort, "{name}: {out}");
        }
        if !want_tool.is_empty() {
            assert_eq!(out["tool_choice"]["type"], want_tool, "{name}: {out}");
        }
    }
}

#[test]
fn sanitizes_invalid_tool_ids() {
    // go: internal/proxy/executor/claude_tool_id_test.go::TestEnsureClaudeMessages_SanitizesInvalidToolIDs
    let body = br#"{
        "model": "cc/claude-opus-5",
        "max_tokens": 100,
        "messages": [
            {"role": "user", "content": "run it"},
            {"role": "assistant", "content": null, "tool_calls": [
                {"id": "call_bad.id/with chars", "type": "function", "function": {"name": "run", "arguments": "{\"x\":1}"}},
                {"id": "call_ok-123", "type": "function", "function": {"name": "check", "arguments": "{}"}}
            ]},
            {"role": "tool", "tool_call_id": "call_bad.id/with chars", "content": "result-1"},
            {"role": "tool", "tool_call_id": "call_ok-123", "content": "result-2"}
        ]
    }"#;
    let ids = |out: &[u8]| {
        let mut uses = Vec::new();
        let mut results = Vec::new();
        for message in parse(out)["messages"].as_array().unwrap() {
            for block in message["content"].as_array().into_iter().flatten() {
                match block["type"].as_str() {
                    Some("tool_use") => uses.push(block["id"].as_str().unwrap().to_owned()),
                    Some("tool_result") => {
                        results.push(block["tool_use_id"].as_str().unwrap().to_owned())
                    }
                    _ => {}
                }
            }
        }
        (uses, results)
    };
    let (uses, results) = ids(&ensure_claude_messages(body, "claude-opus-5"));
    assert!(
        uses.len() == 2 && results.len() == 2,
        "expected 2 tool_use + 2 tool_result ids, got {uses:?} {results:?}"
    );
    let valid = |id: &String| {
        !id.is_empty()
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    };
    assert!(
        uses.iter().chain(&results).all(valid),
        "ids must match the Anthropic pattern: {uses:?} {results:?}"
    );
    assert_eq!(uses[0], results[0], "invalid id not paired");
    assert_ne!(
        uses[0], "call_bad.id/with chars",
        "invalid id was not rewritten"
    );
    assert!(
        uses[1] == "call_ok-123" && results[1] == "call_ok-123",
        "valid id should pass through unchanged"
    );
    assert_eq!(
        ids(&ensure_claude_messages(body, "claude-opus-5")),
        (uses, results),
        "ids are not deterministic"
    );
}

#[test]
fn drops_top_k() {
    // go: internal/proxy/executor/claude_messages_test.go::TestEnsureClaudeMessages_DropsTopK
    let input = br#"{"model":"claude-sonnet-4-5","top_k":40,"top_p":0.9,"messages":[{"role":"user","content":"hi"}]}"#;
    let out = text(&ensure_claude_messages(input, "claude-sonnet-4-5"));
    assert!(!out.contains("top_k"), "top_k leaked to Claude: {out}");
    assert!(out.contains(r#""top_p":0.9"#), "top_p must survive: {out}");
}
