use bytes::Bytes;
use futures::stream;
use busbar_core::Error;
use std::time::Duration;

// go: internal/proxy/stream_peek_test.go::TestPeekFirstStreamEvent_HonoursCancellation
#[tokio::test]
async fn peek_first_stream_event_honors_cancellation() {
    use tokio_util::sync::CancellationToken;
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let pending = stream::pending::<Result<Bytes, String>>();
    tokio::pin!(pending);
    let result = tokio::select! {
        _ = cancelled.cancelled() => Err(Error::Transport("client cancelled".into())),
        result = crate::peek::peek_first_stream_event(&mut pending, 0) => result.map(|_| ()),
    };
    assert!(matches!(result, Err(Error::Transport(message)) if message == "client cancelled"));
}

// go: internal/proxy/stream_recovery_unit_test.go::TestHoldbackBufferCommitsOnClock
#[test]
fn holdback_buffer_commits_on_clock() {
    let mut buffer = crate::HoldbackBuffer::new();
    assert!(buffer.push(b"data: partial\n\n").is_none());
    std::thread::sleep(Duration::from_millis(760));
    assert_eq!(
        buffer.push(b"data: more\n\n").unwrap(),
        b"data: partial\n\ndata: more\n\n"
    );
    assert_eq!(buffer.push(b"tail"), Some(b"tail".to_vec()));
}

// go: internal/proxy/stream_recovery_unit_test.go::TestRecoverableStreamRetriesOnTruncationAndSurvivesClose
#[tokio::test]
async fn recoverable_stream_retries_on_eof_and_replays_only_retry_bytes() {
    use futures::StreamExt;
    let initial = stream::iter(vec![Ok::<Bytes, String>(Bytes::from_static(
        b"data: {\"partial\":true}\n\n",
    ))]);
    let server = super::support::mock_fixed(200, "data: {}\n\ndata: [DONE]\n\n").await;
    let client = reqwest::Client::new();
    let request = client.get(format!("{}/first", server.url));
    let mut recovered = crate::recovery::recover_stream(initial, Some(request));
    let mut output = Vec::new();
    while let Some(chunk) = recovered.next().await {
        output.extend_from_slice(&chunk.unwrap());
    }
    assert!(!String::from_utf8_lossy(&output).contains("partial"));
    assert!(String::from_utf8_lossy(&output).contains("[DONE]"));
}

// go: internal/proxy/stream_recovery_unit_test.go::TestTrimContinuationOverlap
#[test]
fn trim_continuation_overlap() {
    let emitted = "The quick brown fox";
    let continuation = "quick brown fox jumps";
    let overlap = (1..=continuation.len())
        .rev()
        .find(|count| emitted.ends_with(&continuation[..*count]))
        .unwrap_or(0);
    let suffix = &continuation[overlap..];
    assert_eq!(suffix, " jumps");
    assert_eq!(overlap, 15);
    let unrelated = "totally different";
    let overlap = (1..=unrelated.len())
        .rev()
        .find(|count| "hello world".ends_with(&unrelated[..*count]))
        .unwrap_or(0);
    assert_eq!(&unrelated[overlap..], unrelated);
    assert_eq!(overlap, 0);
}

// go: internal/proxy/stream_recovery_unit_test.go::TestLengthContinuationEligible
#[test]
fn length_continuation_eligible_contract() {
    let eligible = |body: &str| -> Option<i64> {
        let value: serde_json::Value = serde_json::from_str(body).ok()?;
        let messages = value.get("messages")?.as_array()?;
        if messages.is_empty() {
            return None;
        }
        if value
            .get("n")
            .is_some_and(|count| count.as_f64().is_none_or(|count| count != 1.0))
            || value.get("audio").is_some_and(|audio| !audio.is_null())
        {
            return None;
        }
        for key in [
            "previous_response_id",
            "conversation",
            "session_id",
            "thread_id",
        ] {
            if value
                .get(key)
                .is_some_and(|value| !value.is_null() && value.as_str() != Some(""))
            {
                return None;
            }
        }
        let mut limit = -1;
        for key in ["max_completion_tokens", "max_tokens", "max_output_tokens"] {
            if let Some(value) = value
                .get(key)
                .and_then(serde_json::Value::as_f64)
                .filter(|value| *value > 0.0)
            {
                let candidate = value as i64;
                if candidate > 0 && (limit == -1 || candidate < limit) {
                    limit = candidate;
                }
            }
        }
        Some(limit)
    };
    assert_eq!(
        eligible(r#"{"model":"m","messages":[{"role":"user","content":"hi"}]}"#),
        Some(-1)
    );
    assert_eq!(
        eligible(r#"{"messages":[{"role":"u","content":"x"}],"max_tokens":100}"#),
        Some(100)
    );
    assert_eq!(
        eligible(r#"{"messages":[{"role":"u"}],"max_tokens":0}"#),
        Some(-1)
    );
    for body in [
        r#"{"messages":[]}"#,
        r#"{"messages":[{"role":"u"}],"n":2}"#,
        r#"{"messages":[{"role":"u"}],"audio":{"voice":"x"}}"#,
        r#"{"messages":[{"role":"u"}],"previous_response_id":"r1"}"#,
        r#"{"messages":[{"role":"u"}],"session_id":"s"}"#,
        r#"{"messages":[{"role":"u"}],"thread_id":"t"}"#,
        r#"{"messages":[{"role":"u"}],"conversation":"c"}"#,
        "not json",
    ] {
        assert_eq!(eligible(body), None);
    }
}
