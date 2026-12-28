use busbar_core::sse::SseEvent;
use busbar_translator::{
    StreamTranslator,
    claude::{
        OpenAiToClaudeStream, preserves_claude_cache_control,
        translate_claude_to_openai_request_for, translate_openai_response_to_claude,
    },
    shared::dsml::extract_dsml_tool_calls,
};
use serde_json::{Value, json};

const DASHSCOPE_CACHE_PROVIDERS: [&str; 5] = [
    "alicode",
    "alicode-intl",
    "alims-intl",
    "alitp-intl",
    "qwencloud",
];

fn join(events: &[SseEvent]) -> String {
    events
        .iter()
        .map(|e| e.data.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn feed(stream: &mut OpenAiToClaudeStream, chunk: &str) -> String {
    join(&stream.try_feed(SseEvent::data(chunk)).expect("chunk"))
}

// go: internal/translator/dsml_test.go::TestExtractDSMLToolCallsReadsEveryInvoke
#[test]
fn extract_dsml_tool_calls_reads_every_invoke() {
    let two_city = "<｜｜DSML｜｜ calls>\n\
<｜｜DSML｜｜ invoke name=\"read\">\n\
<｜｜DSML｜｜ parameter name=\"path\" string=\"true\">https://wttr.in/Jakarta?format=j1</｜｜DSML｜｜ parameter>\n\
</｜｜DSML｜｜ invoke>\n\
<｜｜DSML｜｜ invoke name=\"read\">\n\
<｜｜DSML｜｜ parameter name=\"path\" string=\"true\">https://wttr.in/Tokyo?format=j1</｜｜DSML｜｜ parameter>\n\
</｜｜DSML｜｜ invoke>\n\
</｜｜DSML｜｜ calls>";
    let (prose, calls) = extract_dsml_tool_calls(two_city, &["read".to_owned()]);
    assert_eq!(calls.len(), 2);
    assert!(
        !prose.contains("DSML"),
        "calls wrapper leaked into prose: {prose:?}"
    );
    assert!(
        calls[0].arguments.contains("Jakarta"),
        "{}",
        calls[0].arguments
    );
    assert!(
        calls[1].arguments.contains("Tokyo"),
        "{}",
        calls[1].arguments
    );
}

// go: internal/translator/dsml_test.go::TestExtractDSMLToolCallsRepeatedInvokeRunsOnce
#[test]
fn extract_dsml_tool_calls_repeated_invoke_runs_once() {
    let answer = "<｜｜DSML｜｜ invoke name=\"read\">\
<｜｜DSML｜｜ parameter name=\"path\" string=\"true\">/tmp/x</｜｜DSML｜｜ parameter>\
</｜｜DSML｜｜ invoke>\
<｜｜DSML｜｜ invoke name=\"read\">\
<｜｜DSML｜｜ parameter name=\"path\" string=\"true\">/tmp/x</｜｜DSML｜｜ parameter>\
</｜｜DSML｜｜ invoke>";
    let (_, calls) = extract_dsml_tool_calls(answer, &["read".to_owned()]);
    assert_eq!(calls.len(), 2, "repeats are distinct invokes");
}

// go: internal/translator/dsml_test.go::TestDSMLValueJSONEscapes
#[test]
fn dsml_value_json_escapes() {
    let answer = "<|DSML| invoke name=\"echo\"><|DSML| parameter name=\"text\" string=\"true\">he said \"hi\" and walked\\n</|DSML| parameter></|DSML| invoke>";
    let (_, calls) = extract_dsml_tool_calls(answer, &[]);
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].arguments,
        r#"{"text":"he said \"hi\" and walked\\n"}"#
    );
}

// go: internal/translator/dsml_test.go::TestTranslateOpenAIToClaudeDSMLNonStream
#[test]
fn translate_openai_to_claude_dsml_non_stream() {
    let body = json!({
        "id": "chatcmpl-dsml", "model": "deepseek-chat",
        "choices": [{"index": 0, "message": {"role": "assistant",
            "content": "Running a command.\n<|DSML| invoke name=\"run_command\">\n<|DSML| parameter name=\"command\" string=\"true\">ls -la</|DSML| parameter>\n</|DSML| invoke>"},
            "finish_reason": "tool_calls"}],
        "usage": {"prompt_tokens": 10, "completion_tokens": 20}
    });
    let parsed = translate_openai_response_to_claude(&body);
    let content = parsed["content"].as_array().expect("content");
    assert_eq!(
        content.len(),
        2,
        "expected text + tool_use, got {content:?}"
    );
    assert_eq!(content[0]["type"], "text");
    assert!(
        !content[0]["text"].as_str().unwrap().contains("DSML"),
        "{}",
        content[0]
    );
    assert_eq!(content[1]["type"], "tool_use");
    assert_eq!(content[1]["name"], "run_command");
    assert_eq!(content[1]["input"]["command"], "ls -la");
}

// go: internal/translator/dsml_test.go::TestTranslateOpenAIToClaudeStreamDSML
#[test]
fn translate_openai_to_claude_stream_dsml() {
    let mut stream = OpenAiToClaudeStream::new();
    let c1 = r#"{"id":"chatcmpl-dsml-s","model":"deepseek-chat","choices":[{"index":0,"delta":{"role":"assistant","content":"Running.<|DSML| invoke name=\"run_command\"><|DSML| parameter name=\"command\" string=\"true\">ls -la</|DSML| parameter></|DSML| invoke>"},"finish_reason":null}]}"#;
    let out1 = feed(&mut stream, c1);
    assert!(!out1.contains("DSML"), "DSML markup leaked: {out1}");

    let c2 = r#"{"id":"chatcmpl-dsml-s","model":"deepseek-chat","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}"#;
    let out2 = feed(&mut stream, c2);
    assert!(out2.contains(r#""name":"run_command""#), "{out2}");
    assert!(out2.contains(r#""partial_json""#), "{out2}");

    let tail = join(&stream.finish());
    assert!(tail.contains(r#""stop_reason":"tool_use""#), "{tail}");
    assert!(tail.contains(r#""type":"message_stop""#), "{tail}");
}

// go: internal/translator/dsml_test.go::TestTranslateOpenAIToClaudeStreamDSMLLeadingProseNoDup
#[test]
fn translate_openai_to_claude_stream_dsml_leading_prose_no_dup() {
    let mut stream = OpenAiToClaudeStream::new();
    let c1 = r#"{"id":"chatcmpl-dsml-lp","model":"deepseek-chat","choices":[{"index":0,"delta":{"role":"assistant","content":"Please run the command. "},"finish_reason":null}]}"#;
    let out1 = feed(&mut stream, c1);
    assert!(out1.contains("Please run the command."), "{out1}");
    assert!(!out1.contains("DSML"), "{out1}");

    let c2 = r#"{"id":"chatcmpl-dsml-lp","model":"deepseek-chat","choices":[{"index":0,"delta":{"content":"<|DSML| invoke name=\"run_command\"><|DSML| parameter name=\"command\" string=\"true\">ls -la</|DSML| parameter></|DSML| invoke> All done."},"finish_reason":null}]}"#;
    let out2 = feed(&mut stream, c2);
    assert!(
        !out2.contains("DSML"),
        "DSML markup leaked in chunk2: {out2}"
    );
    assert!(
        !out2.contains("Please run the command."),
        "leading prose re-emitted: {out2}"
    );

    let c3 = r#"{"id":"chatcmpl-dsml-lp","model":"deepseek-chat","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}"#;
    let out3 = feed(&mut stream, c3);
    assert!(out3.contains(r#""name":"run_command""#), "{out3}");
    assert!(out3.contains("All done."), "{out3}");
    assert!(
        out3.matches("Please run the command.").count() <= 1,
        "{out3}"
    );
    assert!(!out3.contains("DSML"), "{out3}");

    let tail = join(&stream.finish());
    assert!(tail.contains(r#""stop_reason":"tool_use""#), "{tail}");
}

// go: internal/translator/dsml_test.go::TestTranslateOpenAIToClaudeStreamDSMLSplitTag
#[test]
fn translate_openai_to_claude_stream_dsml_split_tag() {
    let mut stream = OpenAiToClaudeStream::new();
    let c1 = r#"{"id":"chatcmpl-dsml-split","model":"deepseek-chat","choices":[{"index":0,"delta":{"content":"Check <"},"finish_reason":null}]}"#;
    let out1 = feed(&mut stream, c1);
    assert!(!out1.contains('<'), "split '<' leaked: {out1}");
    assert!(out1.contains("Check "), "{out1}");

    let c2 = r#"{"id":"chatcmpl-dsml-split","model":"deepseek-chat","choices":[{"index":0,"delta":{"content":"|DSML| invoke name=\"read\"><|DSML| parameter name=\"path\" string=\"true\">/tmp/x</|DSML| parameter></|DSML| invoke>"},"finish_reason":null}]}"#;
    let out2 = feed(&mut stream, c2);
    assert!(!out2.contains("DSML"), "{out2}");

    let c3 = r#"{"id":"chatcmpl-dsml-split","model":"deepseek-chat","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}"#;
    let out3 = feed(&mut stream, c3);
    assert!(out3.contains(r#""name":"read""#), "{out3}");
    assert!(!out3.contains("DSML"), "{out3}");

    let tail = join(&stream.finish());
    assert!(tail.contains(r#""stop_reason":"tool_use""#), "{tail}");
}

// go: internal/translator/dsml_test.go::TestTranslateOpenAIToClaudeStreamDSMLSplitTagFlushedAtClose
#[test]
fn translate_openai_to_claude_stream_dsml_split_tag_flushed_at_close() {
    for hold in ["<", "<|", "<|DSML"] {
        let mut stream = OpenAiToClaudeStream::new();
        let c1 = format!(
            r#"{{"id":"chatcmpl-dsml-flush","model":"deepseek-chat","choices":[{{"index":0,"delta":{{"content":"Probe {hold}"}},"finish_reason":null}}]}}"#
        );
        let out1 = feed(&mut stream, &c1);
        assert!(out1.contains("Probe "), "{out1}");
        assert!(
            !out1.contains(hold),
            "held-back tail {hold:?} leaked: {out1}"
        );

        let c2 = r#"{"id":"chatcmpl-dsml-flush","model":"deepseek-chat","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#;
        let out2 = feed(&mut stream, c2);
        assert!(
            out2.contains(&format!(r#""text":"{hold}""#)),
            "held-back tail {hold:?} lost: {out2}"
        );

        let tail = join(&stream.finish());
        assert!(tail.contains(r#""stop_reason":"end_turn""#), "{tail}");
        assert!(tail.contains(r#""type":"message_stop""#), "{tail}");
    }
}

fn find_message_by_role<'a>(body: &'a Value, role: &str) -> Option<&'a Value> {
    body["messages"]
        .as_array()?
        .iter()
        .find(|m| m["role"] == role)
}

fn has_cache_marker(content: &Value) -> bool {
    content
        .as_array()
        .is_some_and(|blocks| blocks.iter().any(|b| !b["cache_control"].is_null()))
}

// go: internal/translator/dashscope_cache_test.go::TestDashScopeClaudeCacheControlSurvivesConversion
#[test]
fn dashscope_claude_cache_control_survives_conversion() {
    let claude = json!({
        "model": "qwen3-coder",
        "system": [{"type":"text","text":"sys1"},{"type":"text","text":"sys2","cache_control":{"type":"ephemeral"}}],
        "messages": [
            {"role":"user","content":[{"type":"text","text":"hello","cache_control":{"type":"ephemeral"}}]},
            {"role":"assistant","content":[
                {"type":"text","text":"assistant text","cache_control":{"type":"ephemeral"}},
                {"type":"tool_use","id":"tu1","name":"lookup","input":{}}]}
        ],
        "tools": [{"name":"lookup","description":"look up","input_schema":{"type":"object"},"cache_control":{"type":"ephemeral"}}]
    });
    for provider in DASHSCOPE_CACHE_PROVIDERS {
        let body = translate_claude_to_openai_request_for(&claude, provider, "qwen3-coder");
        let sys = find_message_by_role(&body, "system")
            .unwrap_or_else(|| panic!("{provider}: no system message: {body}"));
        assert!(
            sys["content"].is_array(),
            "{provider}: system content not a block slice: {}",
            sys["content"]
        );
        assert!(
            has_cache_marker(&sys["content"]),
            "{provider}: system marker lost: {body}"
        );
        let user = find_message_by_role(&body, "user").expect("user message");
        assert!(
            user["content"].is_array(),
            "{provider}: {}",
            user["content"]
        );
        assert!(
            has_cache_marker(&user["content"]),
            "{provider}: user marker lost: {body}"
        );
        let assistant = find_message_by_role(&body, "assistant").expect("assistant message");
        assert!(
            assistant["content"].is_array(),
            "{provider}: {}",
            assistant["content"]
        );
        assert!(
            has_cache_marker(&assistant["content"]),
            "{provider}: assistant marker lost: {body}"
        );
        let tools = body["tools"].as_array().expect("tools");
        assert_eq!(tools.len(), 1);
        assert!(
            !tools[0]["cache_control"].is_null(),
            "{provider}: tool lost cache_control: {body}"
        );
    }
}

// go: internal/translator/dashscope_cache_test.go::TestDashScopeBillingOnlySystemTransfersCacheControl
#[test]
fn dashscope_billing_only_system_transfers_cache_control() {
    let claude = json!({
        "model": "qwen3-coder",
        "system": [
            {"type":"text","text":"sys1"},
            {"type":"text","text":"x-anthropic-billing-header: cc_version=1;\n","cache_control":{"type":"ephemeral"}}],
        "messages": [{"role":"user","content":"hi"}]
    });
    let body = translate_claude_to_openai_request_for(&claude, "alicode", "qwen3-coder");
    let sys = find_message_by_role(&body, "system").expect("system message");
    let blocks = sys["content"].as_array().expect("system content blocks");
    assert_eq!(blocks.len(), 1, "{body}");
    assert_eq!(blocks[0]["text"], "sys1");
    assert!(
        !blocks[0]["cache_control"].is_null(),
        "marker did not transfer: {body}"
    );
}

// go: internal/translator/dashscope_cache_test.go::TestDashScopeNonCacheProviderFlattens
#[test]
fn dashscope_non_cache_provider_flattens() {
    let claude = json!({
        "model": "llama",
        "system": [{"type":"text","text":"sys1"},{"type":"text","text":"sys2","cache_control":{"type":"ephemeral"}}],
        "messages": [{"role":"user","content":[{"type":"text","text":"hello","cache_control":{"type":"ephemeral"}}]}],
        "tools": [{"name":"lookup","description":"look up","input_schema":{"type":"object"},"cache_control":{"type":"ephemeral"}}]
    });
    let body = translate_claude_to_openai_request_for(&claude, "groq", "llama-3.1-70b");
    assert!(
        !body.to_string().contains("cache_control"),
        "groq retained cache_control: {body}"
    );
    assert!(find_message_by_role(&body, "system").expect("system")["content"].is_string());
    assert!(find_message_by_role(&body, "user").expect("user")["content"].is_string());
}

// go: internal/translator/dashscope_cache_test.go::TestDashScopeUnmarkedSingleTextStaysPlainString
#[test]
fn dashscope_unmarked_single_text_stays_plain_string() {
    let claude = json!({"model":"qwen3-coder","system":"plain system","messages":[{"role":"user","content":"hi"}]});
    let body = translate_claude_to_openai_request_for(&claude, "alicode", "qwen3-coder");
    assert!(find_message_by_role(&body, "system").expect("system")["content"].is_string());
    assert!(find_message_by_role(&body, "user").expect("user")["content"].is_string());
}

// go: internal/translator/dashscope_cache_test.go::TestPreservesClaudeCacheControlMatchesProviders
#[test]
fn preserves_claude_cache_control_matches_providers() {
    for provider in DASHSCOPE_CACHE_PROVIDERS {
        let registry = busbar_providers::registry::preserves_cache_control(provider);
        assert_eq!(
            preserves_claude_cache_control(provider, "any-model"),
            registry,
            "{provider}"
        );
        assert!(
            registry,
            "provider {provider} expected preserve_cache_control in registry"
        );
    }
    assert!(preserves_claude_cache_control(
        "openrouter",
        "anthropic/claude-3.5-sonnet"
    ));
    assert!(!preserves_claude_cache_control("groq", "llama-3.1-70b"));
}
