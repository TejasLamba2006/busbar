//! Joins Gemini Hydrogen continuation hops into one client turn.

use std::{future::Future, pin::Pin};

use bytes::Bytes;
use futures::{Stream, StreamExt};
use busbar_core::sse::{SseEvent, SseParser};
use busbar_translator::StreamTranslator;
use serde_json::{Map, Value, json};

const MAX_HOPS: usize = 16;

/// Hydrogen requests only follow continuation tokens when output budget exceeds one Gemini hop.
pub fn wants_long_decode_stream(model: &str, body: &Value) -> bool {
    if !model.to_ascii_lowercase().contains("hydrogen") {
        return false;
    }
    ["max_tokens", "max_completion_tokens"]
        .into_iter()
        .filter_map(|key| body.get(key).and_then(Value::as_u64))
        .any(|tokens| tokens > 65_536)
}

/// Applies continuation following to a provider response while preserving its HTTP metadata.
pub fn follow_exec_response<F, Fut>(
    initial: busbar_executor::ExecResponse,
    request: &busbar_executor::ExecRequest,
    mut next_hop: F,
) -> busbar_executor::ExecResponse
where
    F: FnMut(String) -> Fut + Send + 'static,
    Fut: Future<Output = busbar_core::Result<busbar_executor::ExecResponse>> + Send,
{
    let busbar_executor::ExecResponse {
        status,
        headers,
        body,
        metrics,
    } = initial;
    match body {
        busbar_executor::ExecBody::Stream(stream) => {
            let raw = stream.map(|item| item.map_err(|error| error.to_string()));
            let followed = follow_stream(raw, move |token| {
                let result = next_hop(token);
                async move {
                    let response = result.await.map_err(|error| error.to_string())?;
                    if !(200..300).contains(&response.status) {
                        return Err(format!("continuation HTTP status {}", response.status));
                    }
                    match response.body {
                        busbar_executor::ExecBody::Stream(stream) => Ok(Box::pin(
                            stream.map(|item| item.map_err(|error| error.to_string())),
                        )
                            as Hop),
                        busbar_executor::ExecBody::Buffered(_) => {
                            Err("continuation response was not a stream".into())
                        }
                    }
                }
            });
            let metrics_out = metrics.clone();
            // Signatures are written under the namespace the request translator reads
            // them from (the connection stands in for a client that sent no session).
            let mut translator = busbar_translator::gemini::GeminiStreamTranslator::new(
                busbar_translator::gemini::GeminiStreamState {
                    model: request.model.clone(),
                    session_id: busbar_executor::lane_session(request).to_owned(),
                    api_key_id: request.api_key_id.clone(),
                    ..Default::default()
                },
                busbar_executor::gemini_stores(),
            );
            let translated = async_stream::stream! {
                let mut source = followed;
                let mut parser = SseParser::new();
                while let Some(item) = source.next().await {
                    match item {
                        Ok(chunk) => for event in parser.push(&chunk) {
                            let event = unwrap_event(event);
                            let output = translator.feed(event);
                            if let Some(usage) = translator.usage() { metrics_out.set_usage(usage); }
                            for event in output { yield Ok::<Bytes, busbar_core::Error>(event.encode()); }
                        },
                        Err(error) => { yield Err(busbar_core::Error::Transport(error)); return; }
                    }
                }
                for event in parser.finish() {
                    let output = translator.feed(unwrap_event(event));
                    if let Some(usage) = translator.usage() { metrics_out.set_usage(usage); }
                    for event in output { yield Ok(event.encode()); }
                }
                for event in translator.finish() { yield Ok(event.encode()); }
                if let Some(usage) = translator.usage() { metrics_out.set_usage(usage); }
            };
            busbar_executor::ExecResponse {
                status,
                headers,
                body: busbar_executor::ExecBody::Stream(Box::pin(translated)),
                metrics,
            }
        }
        busbar_executor::ExecBody::Buffered(body) => busbar_executor::ExecResponse {
            status,
            headers,
            body: busbar_executor::ExecBody::Buffered(body),
            metrics,
        },
    }
}

type Hop = Pin<Box<dyn Stream<Item = Result<Bytes, String>> + Send>>;

/// Follows continuation tokens at hop boundaries, hiding internal checkpoints and summing usage.
pub fn follow_stream<S, F, Fut>(initial: S, mut next_hop: F) -> Hop
where
    S: Stream<Item = Result<Bytes, String>> + Send + 'static,
    F: FnMut(String) -> Fut + Send + 'static,
    Fut: Future<Output = Result<Hop, String>> + Send,
{
    Box::pin(async_stream::stream! {
        let mut source: Hop = Box::pin(initial);
        let mut parser = SseParser::new();
        let mut pending = None;
        let mut usage_base = Map::new();
        let mut hop_usage = Map::new();
        let mut wrapped = false;
        let mut hops = 1;

        loop {
            match source.next().await {
                Some(Ok(chunk)) => {
                    for event in parser.push(&chunk) {
                        let (mut event, token, usage, is_wrapped) = transform_event(event);
                        if is_wrapped { wrapped = true; }
                        if let Some(token) = token { pending = Some(token); }
                        if let Some(usage) = usage {
                            hop_usage = usage;
                            let combined = add_usage(&usage_base, &hop_usage);
                            set_event_usage(&mut event, &combined);
                        }
                        yield Ok::<Bytes, String>(event.encode());
                    }
                }
                Some(Err(_)) => {
                    yield Ok(truncated_frame(wrapped, &usage_base, &hop_usage));
                    return;
                }
                None => {
                    for event in parser.finish() {
                        let (mut event, token, usage, is_wrapped) = transform_event(event);
                        if is_wrapped { wrapped = true; }
                        if let Some(token) = token { pending = Some(token); }
                        if let Some(usage) = usage {
                            hop_usage = usage;
                            let combined = add_usage(&usage_base, &hop_usage);
                            set_event_usage(&mut event, &combined);
                        }
                        yield Ok::<Bytes, String>(event.encode());
                    }
                    let Some(token) = pending.take() else { return };
                    if hops >= MAX_HOPS {
                        yield Ok(truncated_frame(wrapped, &usage_base, &hop_usage));
                        return;
                    }
                    usage_base = add_usage(&usage_base, &hop_usage);
                    hop_usage.clear();
                    match next_hop(token).await {
                        Ok(next) => { source = next; parser = SseParser::new(); hops += 1; }
                        Err(_) => {
                            yield Ok(truncated_frame(wrapped, &usage_base, &hop_usage));
                            return;
                        }
                    }
                }
            }
        }
    })
}

fn unwrap_event(mut event: SseEvent) -> SseEvent {
    if let Ok(value) = serde_json::from_str::<Value>(&event.data)
        && let Some(response) = value.get("response")
    {
        event.data = response.to_string();
    }
    event
}

fn transform_event(
    mut event: SseEvent,
) -> (SseEvent, Option<String>, Option<Map<String, Value>>, bool) {
    if event.is_done() {
        return (event, None, None, false);
    }
    let Ok(mut frame) = serde_json::from_str::<Value>(&event.data) else {
        return (event, None, None, false);
    };
    let wrapped = frame.get("response").is_some();
    let Some(response) = if wrapped {
        frame.get_mut("response")
    } else {
        Some(&mut frame)
    }
    .and_then(Value::as_object_mut) else {
        return (event, None, None, wrapped);
    };
    let top_token = response
        .remove("continuationToken")
        .and_then(|value| value.as_str().map(str::to_owned));
    let mut token = None;
    if let Some(candidates) = response.get_mut("candidates").and_then(Value::as_array_mut)
        && let Some(candidate) = candidates.first_mut().and_then(Value::as_object_mut)
    {
        let continuation =
            candidate.get("finishReason").and_then(Value::as_str) == Some("CONTINUATION");
        let found = if continuation {
            candidate
                .remove("continuationToken")
                .and_then(|value| value.as_str().map(str::to_owned))
                .or(top_token)
        } else {
            candidate.remove("continuationToken");
            None
        };
        if let Some(found) = found.filter(|value| !value.is_empty()) {
            candidate.remove("finishReason");
            token = Some(found);
        } else if continuation {
            candidate.insert("finishReason".into(), Value::String("MAX_TOKENS".into()));
        }
    }
    let usage = response
        .get("usageMetadata")
        .and_then(Value::as_object)
        .cloned();
    event.data = frame.to_string();
    (event, token, usage, wrapped)
}

fn add_usage(base: &Map<String, Value>, latest: &Map<String, Value>) -> Map<String, Value> {
    let mut total = base.clone();
    for (key, value) in latest {
        if let (Some(number), Some(previous)) =
            (value.as_u64(), total.get(key).and_then(Value::as_u64))
        {
            total.insert(key.clone(), json!(previous + number));
        } else {
            total.insert(key.clone(), value.clone());
        }
    }
    total
}

fn set_event_usage(event: &mut SseEvent, usage: &Map<String, Value>) {
    let Ok(mut frame) = serde_json::from_str::<Value>(&event.data) else {
        return;
    };
    let response = if frame.get("response").is_some() {
        frame.get_mut("response")
    } else {
        Some(&mut frame)
    };
    let Some(response) = response.and_then(Value::as_object_mut) else {
        return;
    };
    response.insert("usageMetadata".into(), Value::Object(usage.clone()));
    let prompt = usage
        .get("promptTokenCount")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let mut counts = busbar_core::Usage {
        prompt_tokens: prompt,
        completion_tokens: usage
            .get("candidatesTokenCount")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        ..busbar_core::Usage::default()
    };
    if let Some(thoughts) = usage.get("thoughtsTokenCount").and_then(Value::as_u64) {
        counts.add_thoughts(thoughts, usage.get("totalTokenCount").and_then(Value::as_u64));
    }
    let completion = counts.completion_tokens;
    let mut translated = json!({"prompt_tokens":prompt,"completion_tokens":completion,"total_tokens":prompt + completion});
    if counts.reasoning_tokens > 0 {
        translated["completion_tokens_details"] = json!({"reasoning_tokens":counts.reasoning_tokens});
    }
    if let Some(cached) = usage.get("cachedContentTokenCount") {
        translated["prompt_tokens_details"] = json!({"cached_tokens":cached});
    }
    response.insert("usage".into(), translated);
    event.data = frame.to_string();
}

fn truncated_frame(
    wrapped: bool,
    usage_base: &Map<String, Value>,
    hop_usage: &Map<String, Value>,
) -> Bytes {
    let mut response = json!({"candidates":[{"finishReason":"MAX_TOKENS","index":0}]});
    let usage = add_usage(usage_base, hop_usage);
    if !usage.is_empty() {
        response["usageMetadata"] = Value::Object(usage);
    }
    let frame = if wrapped {
        json!({"response":response})
    } else {
        response
    };
    SseEvent::data(frame.to_string()).encode()
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::stream;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    fn hop(frames: &[&str]) -> Hop {
        let bytes = frames
            .iter()
            .map(|frame| Ok::<_, String>(Bytes::from(format!("data: {frame}\n\n"))))
            .collect::<Vec<_>>();
        Box::pin(stream::iter(bytes))
    }

    async fn collect(stream: Hop) -> Vec<Value> {
        let mut parser = SseParser::new();
        let mut events = Vec::new();
        futures::pin_mut!(stream);
        while let Some(Ok(chunk)) = stream.next().await {
            for event in parser.push(&chunk) {
                if let Ok(value) = serde_json::from_str(&event.data) {
                    events.push(value);
                }
            }
        }
        events.extend(
            parser
                .finish()
                .into_iter()
                .filter_map(|event| serde_json::from_str(&event.data).ok()),
        );
        events
    }

    fn text(events: &[Value]) -> String {
        events
            .iter()
            .flat_map(|event| {
                let response = event.get("response").unwrap_or(event);
                response
                    .pointer("/candidates/0/content/parts")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|part| part.get("text").and_then(Value::as_str))
            })
            .collect()
    }

    // go: internal/handlers/chat/gemini_long_decode_stream_unit_test.go::TestLongDecodeStreamJoinsEveryHop
    #[tokio::test]
    async fn long_decode_stream_joins_every_hop() {
        let first = hop(&[
            r#"{"candidates":[{"content":{"parts":[{"text":"part1 "}]}}],"usageMetadata":{"promptTokenCount":10,"candidatesTokenCount":1,"totalTokenCount":11}}"#,
            r#"{"candidates":[{"content":{"parts":[{"text":"part2"}]},"finishReason":"CONTINUATION","continuationToken":"tok1"}],"usageMetadata":{"promptTokenCount":10,"candidatesTokenCount":2,"totalTokenCount":12}}"#,
        ]);
        let second = hop(&[
            r#"{"candidates":[{"content":{"parts":[{"text":"part3"}]}}],"usageMetadata":{"promptTokenCount":20,"candidatesTokenCount":1,"totalTokenCount":21}}"#,
            r#"{"candidates":[{"content":{"parts":[{"text":"!"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":20,"candidatesTokenCount":7,"totalTokenCount":27}}"#,
        ]);
        let mut second = Some(second);
        let events = collect(follow_stream(first, move |token| {
            assert_eq!(token, "tok1");
            let second = second.take().expect("single continuation hop");
            async move { Ok(second) }
        }))
        .await;
        assert_eq!(text(&events), "part1 part2part3!");
        assert_eq!(
            events.last().unwrap()["usageMetadata"]["promptTokenCount"],
            30.0
        );
        assert_eq!(
            events.last().unwrap()["usageMetadata"]["totalTokenCount"],
            39.0
        );
        assert!(
            events
                .iter()
                .all(|event| !event.to_string().contains("continuationToken"))
        );
    }

    // go: internal/handlers/chat/gemini_long_decode_stream_unit_test.go::TestLongDecodeStreamWrappedHops
    #[tokio::test]
    async fn long_decode_stream_wrapped_hops() {
        let first = hop(&[
            r#"{"response":{"candidates":[{"content":{"parts":[{"text":"part1 "}]}}]}}"#,
            r#"{"response":{"candidates":[{"content":{"parts":[{"text":"part2"}]},"finishReason":"CONTINUATION","continuationToken":"tok1"}]}}"#,
        ]);
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let events = collect(follow_stream(first, move |token| { assert_eq!(token, "tok1"); count.fetch_add(1, Ordering::SeqCst); async { Ok(hop(&[r#"{"response":{"candidates":[{"content":{"parts":[{"text":"part3"}]},"finishReason":"STOP"}]}}"#])) } })).await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(text(&events), "part1 part2part3");
        assert!(events.iter().all(|event| event.get("response").is_some()));
    }

    // go: internal/handlers/chat/gemini_long_decode_stream_unit_test.go::TestLongDecodeStreamStopsAtHopCap
    #[tokio::test]
    async fn long_decode_stream_stops_at_hop_cap() {
        let first =
            hop(&[r#"{"candidates":[{"finishReason":"CONTINUATION","continuationToken":"tok"}]}"#]);
        let events = collect(follow_stream(first, |_| async {
            Ok(hop(&[
                r#"{"candidates":[{"finishReason":"CONTINUATION","continuationToken":"tok"}]}"#,
            ]))
        }))
        .await;
        assert_eq!(
            events
                .last()
                .unwrap()
                .pointer("/candidates/0/finishReason")
                .and_then(Value::as_str),
            Some("MAX_TOKENS")
        );
        assert_eq!(events.len(), MAX_HOPS + 1);
    }

    // go: internal/handlers/chat/gemini_long_decode_stream_unit_test.go::TestLongDecodeStreamDropsMidHopCheckpointTokens
    #[tokio::test]
    async fn long_decode_stream_drops_mid_hop_checkpoint_tokens() {
        let first = hop(&[
            r#"{"candidates":[{"content":{"parts":[{"text":"part1 "}]}}]}"#,
            r#"{"candidates":[{"content":{"parts":[{"text":"part2"}]},"continuationToken":"checkpoint"}]}"#,
            r#"{"candidates":[{"content":{"parts":[{"text":"!"}]},"finishReason":"STOP"}]}"#,
        ]);
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let events = collect(follow_stream(first, move |_| {
            count.fetch_add(1, Ordering::SeqCst);
            async { Ok(hop(&[])) }
        }))
        .await;
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(text(&events), "part1 part2!");
        assert!(
            events
                .iter()
                .all(|event| !event.to_string().contains("continuationToken"))
        );
    }

    // go: internal/handlers/chat/gemini_long_decode_stream_unit_test.go::TestLongDecodeStreamHopFailureTruncates
    #[tokio::test]
    async fn long_decode_stream_hop_failure_truncates() {
        let first = hop(&[
            r#"{"candidates":[{"content":{"parts":[{"text":"part1 part2"}]},"finishReason":"CONTINUATION","continuationToken":"tok1"}],"usageMetadata":{"totalTokenCount":12}}"#,
        ]);
        let events = collect(follow_stream(first, |_| async {
            Err("upstream failed".into())
        }))
        .await;
        assert_eq!(text(&events), "part1 part2");
        assert_eq!(
            events
                .last()
                .unwrap()
                .pointer("/candidates/0/finishReason")
                .and_then(Value::as_str),
            Some("MAX_TOKENS")
        );
        assert_eq!(
            events.last().unwrap()["usageMetadata"]["totalTokenCount"],
            12.0
        );
    }

    // go: internal/handlers/chat/gemini_long_decode_stream_test.go::TestE2E_GeminiHydrogen_LongDecodeStreamHops
    #[tokio::test]
    async fn e2e_gemini_hydrogen_long_decode_stream_hops() {
        let first = hop(&[
            r#"{"candidates":[{"content":{"parts":[{"text":"part1 part2"}]},"finishReason":"CONTINUATION","continuationToken":"tok1"}],"usageMetadata":{"promptTokenCount":10,"candidatesTokenCount":2,"totalTokenCount":12}}"#,
        ]);
        let events = collect(follow_stream(first, |token| async move {
            assert_eq!(token, "tok1");
            Ok(hop(&[r#"{"candidates":[{"content":{"parts":[{"text":"part3part4part5!"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":10,"candidatesTokenCount":4,"totalTokenCount":14}}"#]))
        })).await;
        assert_eq!(text(&events), "part1 part2part3part4part5!");
        assert_eq!(
            events.last().unwrap()["usageMetadata"]["completion_tokens"],
            Value::Null
        );
        assert_eq!(
            events.last().unwrap()["usageMetadata"]["candidatesTokenCount"],
            6.0
        );
    }

    // go: internal/handlers/chat/gemini_long_decode_stream_test.go::TestE2E_GeminiHydrogen_LongDecodeStreamHopFails
    #[tokio::test]
    async fn e2e_gemini_hydrogen_long_decode_stream_hop_fails() {
        let first = hop(&[
            r#"{"candidates":[{"content":{"parts":[{"text":"part1 part2part3part4"}]},"finishReason":"CONTINUATION","continuationToken":"tok1"}]}"#,
        ]);
        let events = collect(follow_stream(first, |_| async {
            Err("bad continuation".into())
        }))
        .await;
        assert_eq!(text(&events), "part1 part2part3part4");
        assert_eq!(
            events
                .last()
                .unwrap()
                .pointer("/candidates/0/finishReason")
                .and_then(Value::as_str),
            Some("MAX_TOKENS")
        );
    }

    // go: internal/handlers/chat/gemini_long_decode_stream_test.go::TestE2E_GeminiHydrogen_ShortStreamUntouched
    #[tokio::test]
    async fn e2e_gemini_hydrogen_short_stream_untouched() {
        let first = hop(&[
            r#"{"candidates":[{"content":{"parts":[{"text":"part1 part2"}]},"finishReason":"CONTINUATION","continuationToken":"tok1"}]}"#,
        ]);
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let events = collect(follow_stream(first, move |_| {
            count.fetch_add(1, Ordering::SeqCst);
            async { Ok(hop(&[])) }
        }))
        .await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(text(&events), "part1 part2");
    }
}
