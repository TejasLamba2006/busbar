mod common;

use common::openai_to_gemini;
use busbar_core::sse::SseEvent;
use busbar_translator::{
    claude::{OpenAiToClaudeStream, sanitize_request},
    gemini::{
        GeminiStreamState, client::gemini_client_to_chat_request, stores::NoStores,
        translate_gemini_chunk_to_openai,
    },
    shared::{
        openai_filter::{FilterOptions, filter_openai_format},
        tools::ensure_tool_call_ids,
    },
};
use serde_json::{Value, json};

fn sse_text(events: &[SseEvent]) -> String {
    events
        .iter()
        .map(|e| e.data.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

// go: internal/translator/request_test.go::TestEnsureToolCallIDs_MissingIDRepaired
#[test]
fn ensure_tool_call_ids_missing_id_repaired() {
    let mut msgs = vec![
        json!({"role":"assistant","tool_calls":[{"id":"call_abc","type":"function","function":{"name":"shell","arguments":"{}"}}]}),
        json!({"role":"tool","tool_call_id":"","content":"ok"}),
    ];
    ensure_tool_call_ids(&mut msgs);
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[1]["tool_call_id"], "call_abc");

    let mut msgs = vec![
        json!({"role":"assistant","tool_calls":[{"id":"","type":"function","function":{"name":"shell","arguments":"{}"}}]}),
        json!({"role":"tool","tool_call_id":"","content":"ok"}),
    ];
    ensure_tool_call_ids(&mut msgs);
    let minted = msgs[0]["tool_calls"][0]["id"].as_str().unwrap();
    assert!(!minted.is_empty());
    assert_eq!(msgs[1]["tool_call_id"], minted);
}

// go: internal/translator/mistral_stream_test.go::TestMistralArrayContentDeltaStream
#[test]
fn mistral_array_content_delta_stream() {
    let mut stream = OpenAiToClaudeStream::new();
    let chunk = r#"{"id":"chatcmpl-mistral-array","model":"mistral-large-latest","choices":[{"index":0,"delta":{"role":"assistant","content":[{"type":"thinking","thinking":[{"type":"text","text":"let me think"}]},{"type":"text","text":"hello world"}]},"finish_reason":null}]}"#;
    let events = stream.try_feed(SseEvent::data(chunk)).expect("chunk");
    let got = events
        .iter()
        .map(|e| e.data.clone())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(got.contains(r#""type":"thinking_delta""#), "{got}");
    assert!(got.contains(r#""thinking":"let me think""#), "{got}");
    assert!(got.contains(r#""type":"text_delta""#), "{got}");
    assert!(got.contains(r#""text":"hello world""#), "{got}");
    assert!(!got.contains(r#"[{"type""#), "raw array leaked: {got}");
}

// go: internal/translator/gemini_usage_test.go::TestTranslateGeminiChunkToOpenAI_CachedTokens
#[test]
fn translate_gemini_chunk_cached_tokens() {
    let chunk = json!({
        "candidates": [{"content": {"parts": [{"text": "Hello world"}]}, "finishReason": "STOP"}],
        "usageMetadata": {"promptTokenCount": 1000, "candidatesTokenCount": 50, "cachedContentTokenCount": 800}
    });
    let mut state = GeminiStreamState {
        message_id: "test-msg-1".into(),
        model: "gemini-3.7-flash-high".into(),
        ..GeminiStreamState::default()
    };
    let chunks = translate_gemini_chunk_to_openai(&chunk, &mut state, &NoStores);
    assert!(!chunks.is_empty());
    let usage = state.usage.expect("usage");
    assert_eq!(usage.prompt_tokens, 1000);
    assert_eq!(usage.completion_tokens, 50);
    assert_eq!(usage.cached_tokens, 800);
}

// go: internal/translator/gemini_tool_preserve_test.go::TestTranslateOpenAIToGeminiToolsJsonTextValue
#[test]
fn translate_openai_to_gemini_tools_survive() {
    let body = json!({"model":"gemini-2.5-flash","messages":[{"role":"user","content":"hi"}],
        "tools":[{"type":"function","function":{"name":"test_tool","parameters":{"type":"object"}}}]});
    let out = openai_to_gemini(&body);
    let tools = out["tools"].as_array().expect("tools");
    assert_eq!(tools.len(), 1);
    assert!(out["tools"].to_string().contains("test_tool"), "{out}");
}

fn gemini_levels(model: &str, effort: &str) -> Value {
    openai_to_gemini(
        &json!({"model":model,"reasoning_effort":effort,"messages":[{"role":"user","content":"hi"}]}),
    )
}

// go: internal/translator/gemini38_thinking_test.go::TestTranslateOpenAIToGemini_Gemini38FlashTiersClampMinimalToLow
#[test]
fn gemini38_flash_tiers_clamp_minimal_to_low() {
    let tests = [
        ("none", "low"),
        ("minimal", "low"),
        ("low", "low"),
        ("medium", "medium"),
        ("high", "high"),
    ];
    let models = [
        "gemini-3.8-flash",
        "gemini-3.8-flash-low",
        "gemini-3.8-flash-medium",
        "gemini-3.8-flash-high",
        "gemini-3.7-flash",
        "gemini-3.7-flash-low",
        "gemini-3.6-flash",
        "gemini-3.6-flash-low",
    ];
    for m in models {
        for (effort, level) in tests {
            let out = gemini_levels(m, effort);
            let tc = &out["generationConfig"]["thinkingConfig"];
            assert_eq!(tc["thinkingLevel"], level, "{m} effort {effort}");
            assert_eq!(tc["includeThoughts"], true, "{m} effort {effort}");
        }
        let out = gemini_levels(m, "none");
        let max = out["generationConfig"]["maxOutputTokens"]
            .as_f64()
            .unwrap_or(0.0);
        assert!(max >= 8192.0, "{m} effort none: maxOutputTokens = {max}");
    }
    let out = gemini_levels("gemini-3-flash-preview", "none");
    let tc = &out["generationConfig"]["thinkingConfig"];
    assert_eq!(tc["thinkingLevel"], "minimal");
    assert_eq!(tc["includeThoughts"], false);
}

// go: internal/translator/fragment_repro_test.go::TestRejoinFragmentedJSONEvent
#[test]
fn rejoin_fragmented_json_event() {
    let mut stream = OpenAiToClaudeStream::new();
    let out1 = stream
        .try_feed(SseEvent::data(
            r#"{"id":"frag","model":"deepseek","choices":[{"index":0,"delta":{"content":"hel"#,
        ))
        .expect("partial chunk");
    assert!(out1.is_empty(), "partial chunk should be held");
    let out2 = stream
        .try_feed(SseEvent::data(r#"lo"},"finish_reason":null}]}"#))
        .expect("continuation chunk");
    let joined = sse_text(&out1) + &sse_text(&out2);
    assert!(joined.contains(r#""type":"message_start""#), "{joined}");
    assert!(joined.contains(r#""text":"hello""#), "{joined}");
}

// go: internal/translator/fragment_repro_test.go::TestMalformedChunkStillErrors
#[test]
fn malformed_chunk_still_errors() {
    let mut stream = OpenAiToClaudeStream::new();
    assert!(stream.try_feed(SseEvent::data("{not json")).is_err());
    assert!(!stream.has_pending_fragment());
}

// go: internal/translator/deepseek_reasoning_preserve_test.go::TestReasoningContentPreservedOnAssistantTurns
#[test]
fn reasoning_content_preserved_on_assistant_turns() {
    let cases = [
        (
            json!({"messages":[
                {"role":"user","content":"hello"},
                {"role":"assistant","content":"Let me think","reasoning_content":"thinking about hello"},
                {"role":"user","content":"follow up"},
                {"role":"assistant","content":"done","reasoning_content":"reasoning for follow up"}]}),
            vec![(1, "thinking about hello"), (3, "reasoning for follow up")],
        ),
        (
            json!({"messages":[
                {"role":"user","content":"hi"},
                {"role":"assistant","content":"","tool_calls":[{"id":"call_1","type":"function","function":{"name":"read","arguments":"{}"}}],"reasoning_content":"planning"},
                {"role":"tool","tool_call_id":"call_1","content":"file contents"},
                {"role":"assistant","content":"done","reasoning_content":"thinking done"}]}),
            vec![(1, "planning"), (3, "thinking done")],
        ),
    ];
    for (mut body, want) in cases {
        filter_openai_format(&mut body, FilterOptions::default()).expect("filter");
        let msgs = body["messages"].as_array().expect("messages");
        for (idx, rc) in want {
            assert_eq!(msgs[idx]["reasoning_content"], rc, "message {idx}");
        }
    }
}

// go: internal/translator/deepseek_reasoning_preserve_test.go::TestGeminiThoughtMapsToReasoningContent
#[test]
fn gemini_thought_maps_to_reasoning_content() {
    let cases = [
        (
            json!([{"text":"I need to check the weather","thought":true}]),
            "I need to check the weather",
        ),
        (
            json!([{"text":"step one","thought":true},{"text":"step two","thought":true}]),
            "step one\nstep two",
        ),
        (
            json!([{"text":"I am thinking","thought":true},{"text":"final answer"}]),
            "I am thinking",
        ),
        (json!([{"text":"","thought":true}]), ""),
    ];
    for (parts, want) in cases {
        let body = json!({"contents":[{"role":"model","parts":parts}]});
        let out = gemini_client_to_chat_request(&body, "m", false).expect("convert");
        let msgs = out["messages"].as_array().expect("messages");
        assert!(!msgs.is_empty(), "no messages produced");
        assert_eq!(msgs[0]["role"], "assistant");
        assert_eq!(
            msgs[0]["reasoning_content"].as_str().unwrap_or(""),
            want,
            "{parts}"
        );
        if want.is_empty() {
            assert!(!out.to_string().contains("reasoning_content"));
        }
    }
}

// go: internal/translator/claude_tool_id_sanitize_test.go::TestSanitizeClaudePassthrough_RewritesForeignToolIDs
#[test]
fn sanitize_claude_passthrough_rewrites_foreign_tool_ids() {
    let body = json!({"messages":[
        {"role":"assistant","content":[{"type":"tool_use","id":"call.a:b","name":"Read","input":{}}]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"call.a:b","content":"ok"}]}]});
    let out = sanitize_request(&body, false);
    let msgs = out["messages"].as_array().expect("messages");
    assert_eq!(msgs.len(), 2, "{out}");
    let use_id = msgs[0]["content"][0]["id"].as_str().unwrap();
    let result_id = msgs[1]["content"][0]["tool_use_id"].as_str().unwrap();
    assert!(
        !use_id.is_empty()
            && use_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'),
        "tool_use.id = {use_id:?}"
    );
    assert_eq!(use_id, result_id, "pairing broke");
}
