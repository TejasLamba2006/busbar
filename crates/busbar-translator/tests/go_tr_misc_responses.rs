use busbar_core::sse::SseEvent;
use busbar_translator::StreamTranslator;
use busbar_translator::gemini::{
    GeminiStreamState, stores::NoStores, translate_gemini_chunk_to_openai,
};
use busbar_translator::responses::{ResponsesTranslator, responses_to_chat_request};
use serde_json::{Value, json};

// go: internal/translator/responses_missing_role_test.go::TestResponsesToChatRequestRejectsRolelessMessages
#[test]
fn responses_to_chat_request_rejects_roleless_messages() {
    let refused = [
        (
            r#"{"input":[{"type":"message","content":[{"type":"input_text","text":"hi"}]}]}"#,
            "input[0].role",
        ),
        (
            r#"{"input":[{"type":"message","role":null,"content":[{"type":"input_text","text":"hi"}]}]}"#,
            "input[0].role",
        ),
        (
            r#"{"input":[{"type":"message","role":"","content":[{"type":"input_text","text":"hi"}]}]}"#,
            "input[0].role",
        ),
        (
            r#"{"input":[{"content":[{"type":"input_text","text":"hi"}]}]}"#,
            "input[0].role",
        ),
        (
            r#"{"input":[{"type":"message","role":"user","content":"ok"},{"content":"hi"},{"type":"function_call","call_id":"c1","name":"f","arguments":"{}"}]}"#,
            "input[1].role",
        ),
    ];
    for (body, parameter) in refused {
        let error = responses_to_chat_request(body.as_bytes())
            .expect_err(body)
            .to_string();
        assert!(
            error.contains(&format!("Missing required parameter: '{parameter}'")),
            "{body}: {error}"
        );
    }
    let accepted = [
        r#"{"input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]}]}"#,
        r#"{"input":[{"role":"user","content":"hi"}]}"#,
        r#"{"input":[{"type":"function_call","call_id":"c1","name":"f","arguments":"{}"},{"type":"function_call_output","call_id":"c1","output":"x"}]}"#,
        r#"{"input":[{"type":"reasoning","summary":[{"type":"summary_text","text":"thinking"}]},{"type":"message","role":"user","content":"hi"}]}"#,
        r#"{"input":"hi"}"#,
        r#"{"input":[{"id":"item_1"},{"type":"message","role":"user","content":"hi"}]}"#,
        r#"{"input":[{"type":"message","role":7,"content":"hi"}]}"#,
    ];
    for body in accepted {
        responses_to_chat_request(body.as_bytes())
            .unwrap_or_else(|error| panic!("{body}: {error}"));
    }
}

// go: internal/translator/responses_missing_role_test.go::TestResponsesToChatRequestRolelessCheckStopsBeforeConversion
#[test]
fn roleless_check_stops_before_conversion() {
    assert!(
        responses_to_chat_request(br#"{"input":[{"type":"message","content":"hi"}]}"#).is_err(),
        "roleless message was accepted"
    );
    let fixed = responses_to_chat_request(
        br#"{"input":[{"type":"message","role":"user","content":"hi"}]}"#,
    )
    .unwrap();
    let body = String::from_utf8(fixed.body).unwrap();
    assert!(
        body.contains(r#""role":"user""#),
        "bridged body lost the role: {body}"
    );
}

fn chunk(value: Value) -> SseEvent {
    SseEvent::data(value.to_string())
}

fn stop() -> Value {
    json!({"choices": [{"index": 0, "finish_reason": "stop"}]})
}

// go: internal/translator/responses_watchdog_test.go::TestCompletionPendingReportsADeferredTerminalEvent
#[test]
fn completion_pending_reports_a_deferred_terminal_event() {
    let text = json!({"choices": [{"index": 0, "delta": {"content": "hi"}}]});
    // (name, flush_reaches_us, chunks, pending after last chunk, flush, completed at the end)
    let cases = [
        (
            "finish reason without usage defers",
            true,
            vec![text.clone(), stop()],
            true,
            false,
            false,
        ),
        (
            "a later usage trailer still leaves the completion deferred",
            true,
            vec![
                text.clone(),
                stop(),
                json!({"usage": {"prompt_tokens": 3, "completion_tokens": 1}}),
            ],
            true,
            false,
            false,
        ),
        (
            "the flush delivers the deferred completion",
            true,
            vec![stop()],
            true,
            true,
            true,
        ),
        (
            "usage on the finish chunk completes immediately",
            true,
            vec![
                json!({"choices": [{"index": 0, "finish_reason": "stop"}], "usage": {"prompt_tokens": 3}}),
            ],
            false,
            false,
            true,
        ),
        (
            "a second-hop pivot completes instead of deferring",
            false,
            vec![stop()],
            false,
            false,
            true,
        ),
    ];
    for (name, flush_reaches_us, chunks, pending, flush, completed) in cases {
        let mut stream = ResponsesTranslator::new("gpt-x", flush_reaches_us);
        let mut events = Vec::new();
        for item in chunks {
            events.extend(stream.feed(chunk(item)));
        }
        assert_eq!(
            stream.completion_pending(),
            pending,
            "{name}: pending after the last chunk"
        );
        if flush {
            events.extend(stream.finish());
        }
        let delivered = events
            .iter()
            .any(|event| event.event.as_deref() == Some("response.completed"));
        assert_eq!(delivered, completed, "{name}: response.completed delivered");
    }
}

// go: internal/translator/responses_watchdog_test.go::TestFlushClearsAPendingCompletion
#[test]
fn flush_clears_a_pending_completion() {
    let mut stream = ResponsesTranslator::new("gpt-x", true);
    stream.feed(chunk(stop()));
    assert!(
        stream.completion_pending(),
        "the completion must be reported as pending before the flush"
    );
    let flushed = stream.finish();
    assert!(
        !stream.completion_pending(),
        "a flushed stream owes the client nothing"
    );
    assert!(
        flushed
            .iter()
            .any(|event| event.event.as_deref() == Some("response.completed")),
        "the flush must complete the stream"
    );
}

// go: internal/translator/usage_test.go::TestTranslateGeminiChunkToOpenAI_cachedTokens
#[test]
fn gemini_chunk_reads_cached_content_token() {
    let cases = [
        (
            "delta chunk with cachedContentToken",
            r#"{"candidates":[{"content":{"parts":[{"text":"hello"}]},"finishReason":"STOP","index":0}],
                "usageMetadata":{"promptTokenCount":50,"candidatesTokenCount":2,"cachedContentToken":40}}"#,
            40,
        ),
        (
            "trailing usage-only chunk with cachedContentToken",
            r#"{"candidates":[],"usageMetadata":{"promptTokenCount":120,"candidatesTokenCount":15,"cachedContentToken":100}}"#,
            100,
        ),
    ];
    for (name, body, cached) in cases {
        let mut state = GeminiStreamState {
            message_id: "msg".into(),
            model: "gemini-2.5-flash".into(),
            ..Default::default()
        };
        let events = translate_gemini_chunk_to_openai(
            &serde_json::from_str(body).unwrap(),
            &mut state,
            &NoStores,
        );
        assert!(!events.is_empty(), "{name}: expected chunks");
        assert_eq!(
            state.usage.map(|u| u.cached_tokens),
            Some(cached),
            "{name}: {:?}",
            state.usage
        );
    }
}
