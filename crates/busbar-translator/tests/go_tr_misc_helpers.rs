use busbar_core::sse::SseEvent;
use busbar_translator::StreamTranslator;
use busbar_translator::claude::{OpenAiToClaudeStream, translate_claude_response_to_openai};
use busbar_translator::gemini::antigravity::image::{
    replace_thought_signatures, strip_thought_signatures,
};
use busbar_translator::gemini::extract_thought_sig;
use busbar_translator::shared::response_content::{extract_reasoning_text, unwrap_cline_envelope};
use busbar_translator::shared::sanitize::sanitize_tool_args;
use serde_json::{Value, json};

// go: internal/translator/claude_response_test.go::TestTranslateClaudeResponseToOpenAI
#[test]
fn translate_claude_response_to_openai_maps_blocks_stop_and_usage() {
    let claude = json!({
        "id": "msg_xyz", "type": "message", "role": "assistant", "model": "claude-sonnet-4-5",
        "content": [
            {"type": "thinking", "thinking": "Let me calculate."},
            {"type": "text", "text": "The answer is 42."},
            {"type": "tool_use", "id": "call_1", "name": "echo", "input": {"val": 42}}],
        "stop_reason": "tool_use",
        "usage": {"input_tokens": 10, "output_tokens": 5, "cache_read_input_tokens": 2}
    });
    let out = translate_claude_response_to_openai(&claude).to_string();
    assert!(
        out.contains(r#""id":"chatcmpl-msg_xyz""#),
        "expected chatcmpl ID, got: {out}"
    );
    assert!(
        out.contains(r#""content":"The answer is 42.""#),
        "expected content, got: {out}"
    );
    assert!(
        out.contains(r#""reasoning_content":"Let me calculate.""#),
        "expected reasoning_content, got: {out}"
    );
    assert!(
        out.contains(r#""finish_reason":"tool_calls""#),
        "expected finish_reason tool_calls, got: {out}"
    );
    assert!(
        out.contains(r#""prompt_tokens":12"#),
        "expected prompt_tokens 12 (10+2), got: {out}"
    );
}

// go: internal/translator/tool_schema_test.go::TestAntigravityThoughtSignatures_StripAndReplace
#[test]
fn antigravity_thought_signatures_strip_and_replace() {
    let body = json!({"contents": [{"parts": [{"text": "hello", "thoughtSignature": "sig-123", "thought_signature": "sig-456"}]}]});
    let mut stripped = body.clone();
    strip_thought_signatures(&mut stripped);
    let text = stripped.to_string();
    assert!(
        !text.contains("thoughtSignature") && !text.contains("thought_signature"),
        "expected signatures stripped, got {text}"
    );

    let mut replaced = body;
    replace_thought_signatures(&mut replaced, "valid-default-sig");
    let part = &replaced["contents"][0]["parts"][0];
    assert_eq!(
        (&part["thoughtSignature"], &part["thought_signature"]),
        (&json!("valid-default-sig"), &json!("valid-default-sig"))
    );
    assert_eq!(part["text"], "hello", "only signatures are rewritten");
}

// go: internal/translator/tool_schema_test.go::TestOpenAIReasoningDetail_MarshalUnmarshal
#[test]
fn reasoning_details_accept_bare_strings_and_objects() {
    // A bare string is the reasoning text itself.
    let delta = json!({"reasoning_details": ["thinking about problem"]});
    assert_eq!(extract_reasoning_text(&delta), "thinking about problem");
    // An object carries text (preferred) or content, and several details concatenate.
    assert_eq!(
        extract_reasoning_text(
            &json!({"reasoning_details": [{"text": "hello", "content": "world"}]})
        ),
        "hello"
    );
    assert_eq!(
        extract_reasoning_text(&json!({"reasoning_details": [{"content": "world"}, "!"]})),
        "world!"
    );
    // The same shapes reach the client as a thinking block on the Claude lane.
    for (details, want) in [
        (json!(["thinking about problem"]), "thinking about problem"),
        (json!([{"text": "hello", "content": "world"}]), "hello"),
    ] {
        let mut stream = OpenAiToClaudeStream::new();
        let chunk =
            json!({"id": "c", "choices": [{"index": 0, "delta": {"reasoning_details": details}}]});
        let events = stream.feed(SseEvent::data(chunk.to_string()));
        let thinking: Vec<String> = events
            .iter()
            .filter_map(|event| serde_json::from_str::<Value>(&event.data).ok())
            .filter_map(|event| {
                event
                    .pointer("/delta/thinking")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .collect();
        assert_eq!(thinking, [want]);
    }
}

// go: internal/translator/tool_schema_test.go::TestUnwrapClineEnvelope
#[test]
fn unwrap_cline_envelope_only_unwraps_a_successful_object_envelope() {
    let wrapped =
        br#"{"success":true,"data":{"id":"msg-1","choices":[{"message":{"content":"hi"}}]}}"#;
    let unwrapped = std::str::from_utf8(unwrap_cline_envelope(wrapped)).unwrap();
    assert!(
        !unwrapped.contains(r#""data""#),
        "envelope still present, unwrap did not run: {unwrapped}"
    );
    assert!(
        unwrapped.contains(r#""msg-1""#),
        "expected unwrapped data, got {unwrapped}"
    );

    // A failed envelope is passed through whole.
    let failed = br#"{"success":false,"data":{"id":"msg-2"}}"#;
    assert_eq!(unwrap_cline_envelope(failed), failed);
    // Raw passthrough on invalid json.
    assert_eq!(unwrap_cline_envelope(b"not-json"), b"not-json");
}

// go: internal/translator/tool_schema_test.go::TestSanitizeFetchArgs
#[test]
fn sanitize_fetch_args_synthesizes_url_from_uri() {
    let cleaned = sanitize_tool_args(
        "web_fetch",
        r#"{"input":{"uri":"https://example.com/api"}}"#,
    );
    assert!(
        cleaned.contains(r#""url":"https://example.com/api""#),
        "expected url synthesized from uri, got {cleaned}"
    );
}

// go: internal/translator/tool_schema_test.go::TestExtractThoughtSig
#[test]
fn extract_thought_sig_reads_the_id_suffix() {
    assert_eq!(
        extract_thought_sig("tool_call_1__ts__valid_sig"),
        "valid_sig"
    );
    assert_eq!(extract_thought_sig("tool_call_plain"), "");
    assert_eq!(extract_thought_sig("tool_call_1__ts__"), "");
    // A corrupted (double-base64) signature falls back to the known-valid default.
    assert_eq!(
        extract_thought_sig("call__ts__Q0FRcorrupt"),
        busbar_translator::gemini::DEFAULT_THINKING_SIGNATURE
    );
}

// go: internal/translator/translator_prune_window_test.go::TestRetainedFragmentOwnsItsBytes
#[test]
fn truncated_fragment_is_retained_and_joined_with_its_continuation() {
    let mut stream = OpenAiToClaudeStream::new();
    let mut part1 = br#"{"id":"chatcmpl-f","choices":[{"index":0,"delta":{"content":"hel"#.to_vec();
    let first = stream
        .try_feed(SseEvent::data(String::from_utf8(part1.clone()).unwrap()))
        .expect("a truncated fragment is retained silently");
    assert!(first.is_empty() && stream.has_pending_fragment());
    // The caller's buffer is reused for the next line; the retained fragment must not alias it.
    part1.fill(b' ');
    let out = stream
        .try_feed(SseEvent::data(r#"lo"}}]}"#))
        .expect("the continuation joins with the intact fragment");
    let joined: String = out.iter().map(|event| event.data.clone()).collect();
    assert!(
        joined.contains("hello"),
        "joined fragment lost data: {joined}"
    );
}
