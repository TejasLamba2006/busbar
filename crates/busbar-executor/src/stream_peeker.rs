use bytes::Bytes;
use serde_json::Value;

const HOLD_LIMIT: usize = 64 * 1024;

/// [`Value::pointer`] for the fixed paths below, which hold no `~` escapes: that one copies every
/// part of the path twice to replace them, about 90 times per streamed answer of a few words.
fn at<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('/').skip(1).try_fold(value, |value, part| match value {
        Value::Object(fields) => fields.get(part),
        Value::Array(items) => items.get(part.parse::<usize>().ok()?),
        _ => None,
    })
}

#[derive(Debug, Default)]
pub struct StreamContentPeeker {
    held: Vec<Bytes>,
    size: usize,
    committed: bool,
    saw_content: bool,
    saw_error: bool,
    /// An error frame arrived before any content: the turn has produced nothing to keep.
    error_first: bool,
    banner_text: String,
    banner_only: bool,
    parsed_answer: bool,
    parser: busbar_core::sse::SseParser,
}

impl StreamContentPeeker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, chunk: Bytes) -> Option<Bytes> {
        if self.committed {
            return Some(chunk);
        }
        self.size = self.size.saturating_add(chunk.len());
        for event in self.parser.push(&chunk) {
            self.classify(&event.data);
        }
        self.held.push(chunk);
        if self.saw_content || self.saw_error || self.size >= HOLD_LIMIT {
            self.committed = true;
            return Some(Bytes::from(std::mem::take(&mut self.held).concat()));
        }
        None
    }

    fn classify(&mut self, data: &str) {
        // The sentinel carries nothing; it must not clear a held banner verdict.
        if data.trim() == "[DONE]" {
            return;
        }
        let Ok(value) = serde_json::from_str::<Value>(data) else {
            self.saw_content |= !data.trim().is_empty() && data.trim() != "[DONE]";
            self.banner_only = false;
            return;
        };
        if value.get("error").is_some_and(|error| !error.is_null())
            || at(&value, "/response/error")
                .is_some_and(|error| !error.is_null())
            || matches!(
                value.get("type").and_then(Value::as_str),
                Some("error" | "response.failed")
            )
        {
            self.saw_error = true;
            self.error_first |= !self.saw_content;
        }
        let structural_content = value
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|kind| {
                matches!(
                    kind,
                    "response.output_item.added" | "content_block_start" | "message_stop"
                )
            })
            || at(&value, "/content_block/type")
                .and_then(Value::as_str)
                .is_some_and(|kind| matches!(kind, "tool_use" | "thinking" | "redacted_thinking"))
            || at(&value, "/delta/type")
                .and_then(Value::as_str)
                .is_some_and(|kind| kind == "signature_delta")
            || [
                "/choices/0/delta/reasoning_content",
                "/choices/0/delta/reasoning_details",
                "/choices/0/delta/reasoning",
                "/choices/0/delta/tool_calls",
                "/choices/0/delta/function_call",
                "/choices/0/delta/refusal",
                "/delta/signature",
            ]
            .into_iter()
            .any(|path| match at(&value, path) {
                Some(Value::String(value)) => !value.is_empty(),
                Some(Value::Array(value)) => !value.is_empty(),
                Some(Value::Object(value)) => !value.is_empty(),
                Some(Value::Null) | None => false,
                Some(_) => true,
            });
        let reasoning_event = value
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|kind| {
                matches!(
                    kind,
                    "response.reasoning_text.delta"
                        | "response.reasoning_summary_text.delta"
                        | "response.reasoning_summary_text.done"
                )
            });
        let reasoning_content = reasoning_event
            && ["/delta", "/text"].into_iter().any(|path| {
                at(&value, path)
                    .and_then(Value::as_str)
                    .is_some_and(|text| !text.is_empty())
            });
        let text = [
            "/choices/0/delta/content",
            "/delta/text",
            "/delta/thinking",
            "/text",
        ]
        .into_iter()
        .filter_map(|path| at(&value, path).and_then(Value::as_str))
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("");
        let kind = value
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let unmodeled_answer = ["choices", "content", "output", "type"]
            .into_iter()
            .all(|key| !value.get(key).is_some_and(|value| !value.is_null()));
        let carries_provider_content = [
            "/candidates/0/content/parts",
            "/response/candidates/0/content/parts",
        ]
        .into_iter()
        .any(|path| at(&value, path).and_then(Value::as_array).is_some_and(|parts| !parts.is_empty()));
        let failed = matches!(kind, "error" | "response.failed");
        let completed = !failed
            && (matches!(
                kind,
                "response.completed" | "response.incomplete" | "response.done" | "message_stop"
            ) || (kind == "message_delta"
                && at(&value, "/delta/stop_reason")
                    .is_some_and(|reason| !reason.is_null())));
        self.parsed_answer |= !failed
            && (completed
                || structural_content
                || kind == "response.output_text.delta"
                || reasoning_content
                || [
                    "/choices/0/delta/reasoning_content",
                    "/choices/0/delta/reasoning_details",
                    "/choices/0/delta/reasoning",
                    "/choices/0/delta/tool_calls",
                    "/choices/0/delta/function_call",
                    "/choices/0/delta/refusal",
                    "/delta/signature",
                ]
                .into_iter()
                .any(|path| match at(&value, path) {
                    Some(Value::String(value)) => !value.is_empty(),
                    Some(Value::Array(value)) => !value.is_empty(),
                    Some(Value::Object(value)) => !value.is_empty(),
                    Some(Value::Null) | None => false,
                    Some(_) => true,
                }));
        if kind == "response.output_text.delta"
            && value
                .get("delta")
                .and_then(Value::as_str)
                .is_some_and(|delta| !delta.is_empty())
        {
            self.saw_content = true;
        }
        if !text.is_empty() {
            self.banner_text.push_str(&text);
            if crate::error_banner::is_banner_suspect(&self.banner_text) {
                self.banner_only = !self.parsed_answer;
            } else {
                self.banner_only = false;
                self.saw_content = true;
            }
        }
        self.saw_content |= (structural_content
            || reasoning_content
            || completed
            || carries_provider_content
            || unmodeled_answer)
            && !failed
            && !self.banner_only;
    }

    /// Whether an error frame preceded every content frame (an error after content is the
    /// copier's to report once the turn ends).
    pub fn error_first(&self) -> bool {
        self.error_first
    }

    pub fn finish(&mut self) -> Result<Option<Bytes>, &'static str> {
        for event in self.parser.finish() {
            self.classify(&event.data);
        }
        if self.saw_error {
            return Err("upstream event stream carried an in-band error");
        }
        if self.banner_only {
            return Err("streaming upstream finished with an error banner");
        }
        if !self.saw_content {
            self.held.clear();
            return Err("streaming upstream finished without content");
        }
        self.committed = true;
        if self.held.is_empty() {
            Ok(None)
        } else {
            Ok(Some(Bytes::from(std::mem::take(&mut self.held).concat())))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commits_on_content_and_holds_role_preamble() {
        let mut peeker = StreamContentPeeker::new();
        assert!(
            peeker
                .push(Bytes::from_static(
                    b"data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n"
                ))
                .is_none()
        );
        let out = peeker
            .push(Bytes::from_static(
                b"data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n",
            ))
            .unwrap();
        assert!(out.windows(2).any(|window| window == b"hi"));
    }

    #[test]
    fn returns_inband_error_from_completed_error_event() {
        let mut peeker = StreamContentPeeker::new();
        assert!(
            peeker
                .push(Bytes::from_static(
                    b"event: error\ndata: {\"error\":{\"message\":\"bad\"}}\n\n"
                ))
                .is_some()
        );
        assert_eq!(
            peeker.finish(),
            Err("upstream event stream carried an in-band error")
        );
    }

    #[test]
    fn incomplete_json_frame_is_replayed_when_stream_ends() {
        let mut peeker = StreamContentPeeker::new();
        assert!(
            peeker
                .push(Bytes::from_static(
                    b"data: {\"choices\":[{\"delta\":{\"content\":"
                ))
                .is_none()
        );
        assert_eq!(
            peeker.finish().unwrap().unwrap(),
            "data: {\"choices\":[{\"delta\":{\"content\":"
        );
    }

    #[test]
    fn banner_prefix_is_held_until_answer_or_eof() {
        let mut peeker = StreamContentPeeker::new();
        assert!(
            peeker
                .push(Bytes::from_static(
                    b"data: {\"choices\":[{\"delta\":{\"content\":\"Request failed: \"}}]}\n\n"
                ))
                .is_none()
        );
        assert!(
            peeker
                .push(Bytes::from_static(
                    b"data: {\"choices\":[{\"delta\":{\"content\":\"quota exceeded\"}}]}\n\n"
                ))
                .is_none()
        );
        assert_eq!(
            peeker.finish(),
            Err("streaming upstream finished with an error banner")
        );
    }

    #[test]
    fn ordinary_content_after_banner_prefix_commits_joined_bytes() {
        let mut peeker = StreamContentPeeker::new();
        assert!(
            peeker
                .push(Bytes::from_static(
                    b"data: {\"choices\":[{\"delta\":{\"content\":\"Agent execution\"}}]}\n\n"
                ))
                .is_none()
        );
        let output = peeker
            .push(Bytes::from_static(
                b"data: {\"choices\":[{\"delta\":{\"content\":\" continues the answer\"}}]}\n\n",
            ))
            .unwrap();
        assert!(output.windows(13).any(|window| window == b"continues the"));
    }

    #[test]
    fn empty_finish_is_zero_content() {
        assert_eq!(
            StreamContentPeeker::new().finish(),
            Err("streaming upstream finished without content")
        );
    }

    #[test]
    fn commits_gemini_candidate_tool_call() {
        let mut peeker = StreamContentPeeker::new();
        let output = peeker.push(Bytes::from_static(
            b"data: {\"response\":{\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"name\":\"lookup\"}}]}}]}}\n\n",
        ));
        assert!(output.is_some());
        assert!(peeker.finish().is_ok());
    }
}
