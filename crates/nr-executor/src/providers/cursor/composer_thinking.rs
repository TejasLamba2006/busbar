use serde_json::Value;

const THINK_CLOSE: &str = "<\u{200b}/think>";

pub(super) fn is_composer_model(model: &str) -> bool {
    model
        .rsplit('/')
        .next()
        .is_some_and(|id| id.to_ascii_lowercase().starts_with("composer"))
}

fn prefix_tail(value: &str) -> &str {
    (1..THINK_CLOSE.len())
        .rev()
        .find_map(|len| {
            value
                .get(value.len().saturating_sub(len)..)
                .filter(|suffix| suffix.len() == len && THINK_CLOSE.starts_with(suffix))
        })
        .unwrap_or_default()
}

pub(super) fn visible_from_thinking(thinking: &str) -> &str {
    thinking
        .rfind(THINK_CLOSE)
        .map(|index| {
            thinking[index + THINK_CLOSE.len()..].trim_start_matches([' ', '\t', '\r', '\n'])
        })
        .unwrap_or_default()
}

#[derive(Default)]
pub(super) struct ComposerThinkingDecoder {
    pending: String,
    seen_tag: bool,
}

impl ComposerThinkingDecoder {
    pub(super) fn extract_visible(&mut self, thinking: &str) -> String {
        let mut combined = std::mem::take(&mut self.pending);
        combined.push_str(thinking);
        if let Some(index) = combined.rfind(THINK_CLOSE) {
            self.seen_tag = true;
            let after = &combined[index + THINK_CLOSE.len()..];
            let tail = prefix_tail(after);
            let visible = &after[..after.len() - tail.len()];
            self.pending.push_str(tail);
            return visible.to_owned();
        }
        let tail = prefix_tail(&combined);
        let visible = if self.seen_tag {
            &combined[..combined.len() - tail.len()]
        } else {
            ""
        };
        self.pending.push_str(tail);
        visible.to_owned()
    }

    pub(super) fn process(&mut self, payload: &[u8]) -> Vec<u8> {
        let Ok(mut chunk) = serde_json::from_slice::<Value>(payload) else {
            return payload.to_vec();
        };
        let Some(model) = chunk.get("model").and_then(Value::as_str) else {
            return payload.to_vec();
        };
        if !is_composer_model(model) {
            return payload.to_vec();
        }
        let Some(choices) = chunk.get_mut("choices").and_then(Value::as_array_mut) else {
            return payload.to_vec();
        };
        let mut changed = false;
        for choice in choices {
            let Some(delta) = choice.get_mut("delta").and_then(Value::as_object_mut) else {
                continue;
            };
            let thinking = delta
                .get("thinking")
                .and_then(Value::as_str)
                .or_else(|| delta.get("reasoning_content").and_then(Value::as_str))
                .unwrap_or_default()
                .to_owned();
            if thinking.is_empty() && !self.seen_tag && self.pending.is_empty() {
                continue;
            }
            let visible = self.extract_visible(&thinking);
            if visible.is_empty() {
                continue;
            }
            let content = delta
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or_default();
            delta.insert(
                "content".into(),
                Value::String(format!("{content}{visible}")),
            );
            changed = true;
        }
        if changed {
            serde_json::to_vec(&chunk).unwrap_or_else(|_| payload.to_vec())
        } else {
            payload.to_vec()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composer_thinking_decoder_carries_split_closing_tag() {
        let mut decoder = ComposerThinkingDecoder::default();
        assert_eq!(decoder.extract_visible("private<\u{200b}/th"), "");
        assert_eq!(decoder.extract_visible("ink>answer"), "answer");
        assert_eq!(decoder.extract_visible(" continues"), " continues");
    }

    #[test]
    fn composer_thinking_decoder_processes_reasoning_content_and_keeps_existing_content() {
        let mut decoder = ComposerThinkingDecoder::default();
        let hidden = r#"{"model":"composer-1","choices":[{"delta":{"reasoning_content":"secret<\u200b/think>visible"}}]}"#.as_bytes();
        let output: Value = serde_json::from_slice(&decoder.process(hidden)).expect("valid JSON");
        assert_eq!(
            output
                .pointer("/choices/0/delta/content")
                .and_then(Value::as_str),
            Some("visible")
        );
        let existing = br#"{"model":"composer-1","choices":[{"delta":{"thinking":" tail","content":"hello"}}]}"#;
        let output: Value = serde_json::from_slice(&decoder.process(existing)).expect("valid JSON");
        assert_eq!(
            output
                .pointer("/choices/0/delta/content")
                .and_then(Value::as_str),
            Some("hello tail")
        );
    }

    // go: internal/proxy/executor/cursor_composer_thinking_test.go::TestVisibleComposerContentFromThinking
    // go: internal/proxy/executor/cursor_composer_thinking_test.go::TestComposerThinkingDecoder_TagSplitAcrossChunkBoundary
    // go: internal/proxy/executor/cursor_composer_thinking_test.go::TestComposerThinkingDecoder_NonComposerModelUntouched
    // go: internal/proxy/executor/cursor_composer_thinking_test.go::TestComposerThinkingDecoder_InvalidJSONPassthrough
    #[test]
    fn composer_decoder_handles_visible_boundary_and_passthrough_cases() {
        for (thinking, expected) in [
            ("", ""),
            ("thinking...", ""),
            ("thought<\u{200b}/think>answer", "answer"),
            ("part<\u{200b}/think>middle<\u{200b}/think> final", "final"),
        ] {
            assert_eq!(visible_from_thinking(thinking), expected);
        }
        let mut decoder = ComposerThinkingDecoder::default();
        assert_eq!(decoder.extract_visible("deep thought...<\u{200b}/th"), "");
        assert_eq!(decoder.extract_visible("ink>the answer"), "the answer");
        let payload = br#"{"model":"gpt-4o","choices":[{"delta":{"thinking":"x"}}]}"#;
        assert_eq!(decoder.process(payload), payload);
        let invalid = b"not json";
        assert_eq!(decoder.process(invalid), invalid);
    }

    fn delta_content(decoder: &mut ComposerThinkingDecoder, chunk: &str) -> Option<String> {
        let out: Value = serde_json::from_slice(&decoder.process(chunk.as_bytes())).expect("valid JSON");
        out.pointer("/choices/0/delta/content").and_then(Value::as_str).map(str::to_owned)
    }

    // go: internal/proxy/executor/cursor_composer_thinking_test.go::TestComposerThinkingDecoder_StatefulAcrossChunks
    #[test]
    fn composer_decoder_streams_the_answer_across_chunks() {
        let mut decoder = ComposerThinkingDecoder::default();
        let mut got = String::new();
        for chunk in [
            r#"{"model":"composer-1","choices":[{"delta":{"thinking":"Let me think about this"}}]}"#,
            "{\"model\":\"composer-1\",\"choices\":[{\"delta\":{\"thinking\":\"<\u{200b}/think>Here is the\"}}]}",
            r#"{"model":"composer-1","choices":[{"delta":{"thinking":" visible answer"}}]}"#,
        ] {
            got.push_str(&delta_content(&mut decoder, chunk).unwrap_or_default());
        }
        assert_eq!(got, "Here is the visible answer");
    }

    // go: internal/proxy/executor/cursor_composer_thinking_test.go::TestComposerThinkingDecoder_ReasoningContentFallback
    #[test]
    fn composer_decoder_reads_reasoning_content_when_thinking_is_absent() {
        let mut decoder = ComposerThinkingDecoder::default();
        let chunk = "{\"model\":\"composer-1\",\"choices\":[{\"delta\":{\"reasoning_content\":\"private thinking<\u{200b}/think>visible result\"}}]}";
        assert_eq!(delta_content(&mut decoder, chunk).as_deref(), Some("visible result"));
    }

    // go: internal/proxy/executor/cursor_composer_thinking_test.go::TestComposerThinkingDecoder_AlreadyPopulatedContentMerged
    #[test]
    fn composer_decoder_appends_the_answer_to_existing_content() {
        let mut decoder = ComposerThinkingDecoder::default();
        let chunk = "{\"model\":\"composer-1\",\"choices\":[{\"delta\":{\"content\":\"already there\",\"thinking\":\"thinking<\u{200b}/think>visible\"}}]}";
        assert_eq!(delta_content(&mut decoder, chunk).as_deref(), Some("already therevisible"));
    }

    #[test]
    fn visible_thinking_returns_text_after_last_tag() {
        assert_eq!(
            visible_from_thinking("x<\u{200b}/think> first <\u{200b}/think> answer"),
            "answer"
        );
        assert_eq!(visible_from_thinking("thinking only"), "");
    }
}
