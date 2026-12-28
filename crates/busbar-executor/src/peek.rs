use bytes::Bytes;
use futures::StreamExt;
use busbar_core::{Error, sse::SseEvent};
use serde_json::Value;

/// Ceiling on how much of a stream is read before the caller may commit headers.
pub(crate) const DEFAULT_PEEK_BYTES: usize = 16 * 1024;
/// Hard ceiling: peeked bytes are held in memory and replayed.
pub(crate) const MAX_PEEK_BYTES: usize = 10 * 1024 * 1024;

pub(crate) const NO_COMPLETION: &str = "upstream event stream carried no completion chunk";
const INBAND_ERROR: &str = "upstream event stream carried an error";

/// Reads just enough of an event stream to decide whether the upstream is serving a turn.
///
/// An upstream can answer HTTP 200 and then send nothing (immediate EOF, keep-alives, a
/// bare `[DONE]`) or report a fault as ordinary assistant text; once the status is written
/// the gateway can no longer fall back, so the decision is made here, while it is still
/// reversible. Returns the consumed chunks (replay them ahead of the rest of `upstream`
/// to reproduce the stream byte for byte) and whether an answer was seen; `false` means
/// the budget was spent first, which is a slow model rather than a broken one.
/// `max_bytes == 0` selects [`DEFAULT_PEEK_BYTES`]; larger values clamp to [`MAX_PEEK_BYTES`].
pub async fn peek_first_stream_event(
    upstream: &mut (impl futures::Stream<Item = Result<Bytes, String>> + Unpin),
    max_bytes: usize,
) -> Result<(Vec<Bytes>, bool), Error> {
    let limit = if max_bytes == 0 {
        DEFAULT_PEEK_BYTES
    } else {
        max_bytes.min(MAX_PEEK_BYTES)
    };
    let mut held = Vec::new();
    let mut size = 0usize;
    let mut parser = busbar_core::sse::SseParser::new();
    // A fault banner can be split over several frames, so one event is not enough.
    let mut banner_text = String::new();
    while size < limit {
        let Some(next) = upstream.next().await else {
            break;
        };
        let bytes = next.map_err(Error::Transport)?;
        size = size.saturating_add(bytes.len());
        for event in parser.push(&bytes) {
            if let Some(error) = refusal(&event) {
                return Err(error);
            }
            let text = crate::error_banner::extract_sse_text(event.data.as_bytes());
            if !text.is_empty() {
                banner_text.push_str(&text);
                if crate::error_banner::is_banner_suspect(&banner_text) {
                    continue;
                }
            }
            if carries_answer(&event.data) {
                held.push(bytes);
                return Ok((held, true));
            }
        }
        held.push(bytes);
    }
    if size >= limit {
        return Ok((held, false));
    }
    Err(Error::Upstream {
        status: 502,
        body: NO_COMPLETION.into(),
    })
}

/// A labelled `error` frame, or a data frame whose payload carries an error envelope
/// (OpenRouter relays a dead downstream that way on HTTP 200).
fn refusal(event: &SseEvent) -> Option<Error> {
    if let Some((status, message)) = crate::sse_inband::detect_inband_error(event.data.as_bytes()) {
        return Some(Error::Upstream {
            status,
            body: message,
        });
    }
    if event.event.as_deref() == Some("error") {
        let data = event.data.trim();
        let body = if data.is_empty() {
            INBAND_ERROR.to_owned()
        } else {
            format!("{INBAND_ERROR}: {data}")
        };
        return Some(Error::Upstream { status: 502, body });
    }
    None
}

/// Whether one event's payload holds something a client can act on. Only an empty chat or
/// Responses envelope is refused: a shape the probe does not model (Anthropic-native SSE, a
/// vendor's own vocabulary) must not be mistaken for silence.
fn carries_answer(data: &str) -> bool {
    let trimmed = data.trim();
    if trimmed.is_empty() || trimmed == "[DONE]" {
        return false;
    }
    if !trimmed.starts_with('{') {
        return true;
    }
    let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
        return true;
    };
    if ["choices", "content", "output"]
        .iter()
        .all(|key| value.get(key).is_none())
    {
        return true;
    }
    crate::empty_success_error(trimmed.as_bytes()).is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::stream;

    type Chunks = stream::Iter<std::vec::IntoIter<Result<Bytes, String>>>;

    fn chunks(parts: &[&str]) -> Chunks {
        stream::iter(
            parts
                .iter()
                .map(|part| Ok(Bytes::from(part.to_string())))
                .collect::<Vec<_>>(),
        )
    }

    /// The caller relays peeked chunks ahead of the untouched remainder; this is what
    /// that reproduces.
    async fn replay(held: Vec<Bytes>, rest: &mut Chunks) -> String {
        let mut out = held.concat();
        while let Some(Ok(chunk)) = rest.next().await {
            out.extend_from_slice(&chunk);
        }
        String::from_utf8(out).unwrap()
    }

    // go: internal/proxy/stream_peek_test.go::TestPeekFirstStreamEvent_ReplaysExactly
    #[tokio::test]
    async fn replays_exactly() {
        let parts = [
            ": keep-alive\r\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"bye\"}}]}\r\n\r\n",
            "data: [DONE]\r\n\r\n",
        ];
        let mut upstream = chunks(&parts);
        let (held, answered) = peek_first_stream_event(&mut upstream, 0).await.unwrap();
        assert!(answered);
        assert!(String::from_utf8_lossy(&held.concat()).contains("hi"));
        assert_eq!(replay(held, &mut upstream).await, parts.concat());
    }

    // go: internal/proxy/stream_peek_test.go::TestPeekFirstStreamEvent_SkipsRoleOnlyPreamble
    #[tokio::test]
    async fn skips_role_only_preamble() {
        let parts = [
            "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\n",
            "data: [DONE]\n\n",
        ];
        let mut upstream = chunks(&parts);
        let (held, answered) = peek_first_stream_event(&mut upstream, 0).await.unwrap();
        assert!(answered);
        assert!(String::from_utf8_lossy(&held.concat()).contains("hello"));
        assert_eq!(replay(held, &mut upstream).await, parts.concat());
    }

    // go: internal/proxy/stream_peek_test.go::TestPeekFirstStreamEvent_CountsReasoningDetails
    #[tokio::test]
    async fn counts_reasoning_details() {
        let parts = [
            "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"\",\"reasoning_details\":[{\"type\":\"reasoning.text\",\"text\":\"thinking\"}]}}]}\n\n",
            "data: [DONE]\n\n",
        ];
        let mut upstream = chunks(&parts);
        let (held, answered) = peek_first_stream_event(&mut upstream, 0).await.unwrap();
        assert!(answered);
        assert!(String::from_utf8_lossy(&held.concat()).contains("reasoning_details"));
        assert_eq!(replay(held, &mut upstream).await, parts.concat());
    }

    // go: internal/proxy/stream_peek_test.go::TestPeekFirstStreamEvent_RefusesEmptyTurn
    #[tokio::test]
    async fn refuses_empty_turn_as_retryable_502() {
        for stream_text in [
            "",
            ": keep-alive\n\n: keep-alive\n\n",
            "data: [DONE]\n\n",
            "\n\n\n\n",
        ] {
            let parts: Vec<&str> = if stream_text.is_empty() {
                vec![]
            } else {
                vec![stream_text]
            };
            let mut upstream = chunks(&parts);
            let error = peek_first_stream_event(&mut upstream, 0).await.unwrap_err();
            assert!(
                matches!(error, Error::Upstream { status: 502, .. }),
                "{stream_text:?}: {error:?}"
            );
        }
    }

    // go: internal/proxy/stream_peek_test.go::TestPeekFirstStreamEvent_RefusesErrorEvent
    #[tokio::test]
    async fn refuses_error_event_keeping_provider_status() {
        let mut upstream = chunks(&[
            "event: error\ndata: {\"error\":{\"code\":429,\"status\":429,\"message\":\"model overloaded\"}}\n\n",
        ]);
        let error = peek_first_stream_event(&mut upstream, 0).await.unwrap_err();
        assert!(
            matches!(error, Error::Upstream { status: 429, .. }),
            "{error:?}"
        );
    }

    // go: internal/proxy/stream_peek_test.go::TestPeekFirstStreamEvent_CommitsAtTheBudgetBound
    #[tokio::test]
    async fn commits_at_the_budget_bound() {
        let event = "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n";
        let parts = vec![event; 64];
        let mut upstream = chunks(&parts);
        let (held, answered) = peek_first_stream_event(&mut upstream, 256).await.unwrap();
        assert!(!answered, "budget exhaustion commits without an answer");
        let peeked: usize = held.iter().map(Bytes::len).sum();
        assert!(peeked > 0);
        // Whole chunks only: the budget is spent by the chunk that crosses it, never beyond.
        assert!(
            peeked < 256 + event.len(),
            "peek exceeded its budget: {peeked}"
        );
        assert_eq!(replay(held, &mut upstream).await.len(), event.len() * 64);
    }

    // go: internal/proxy/stream_peek_test.go::TestPeekFirstStreamEvent_CapsAnUnboundedRequest
    #[tokio::test]
    async fn caps_an_unbounded_request() {
        let event = "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n";
        let count = MAX_PEEK_BYTES / event.len() + 2;
        let parts = vec![event; count];
        let mut upstream = chunks(&parts);
        let (held, answered) = peek_first_stream_event(&mut upstream, 1 << 30)
            .await
            .unwrap();
        assert!(!answered);
        let peeked: usize = held.iter().map(Bytes::len).sum();
        assert!(
            peeked < MAX_PEEK_BYTES + event.len(),
            "peek held {peeked} bytes for a 1 GiB request"
        );
        assert_eq!(replay(held, &mut upstream).await.len(), event.len() * count);
    }

    // go: internal/proxy/stream_peek_test.go::TestPeekFirstStreamEvent_PropagatesReadError
    #[tokio::test]
    async fn propagates_read_error() {
        let mut upstream = stream::iter(vec![Err::<Bytes, String>(
            "connection reset by peer".into(),
        )]);
        let error = peek_first_stream_event(&mut upstream, 0).await.unwrap_err();
        assert!(
            error.to_string().contains("connection reset by peer"),
            "{error}"
        );
    }

    // go: internal/proxy/error_banner_test.go::TestPeekRefusesBannerOnlyStream
    #[tokio::test]
    async fn refuses_banner_only_stream() {
        let mut upstream = chunks(&[
            "data: {\"choices\":[{\"delta\":{\"content\":\"Agent execution \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"terminated due to error\"}}]}\n\n",
            "data: [DONE]\n\n",
        ]);
        let error = peek_first_stream_event(&mut upstream, 0).await.unwrap_err();
        assert!(
            matches!(error, Error::Upstream { status: 502, .. }),
            "{error:?}"
        );
    }

    // go: internal/proxy/error_banner_test.go::TestPeekAcceptsRealAnswerAfterBannerPrefix
    #[tokio::test]
    async fn accepts_real_answer_after_banner_prefix() {
        let parts = [
            "data: {\"choices\":[{\"delta\":{\"content\":\"Error\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\" handling starts with a retry, and that is the answer.\"}}]}\n\n",
            "data: [DONE]\n\n",
        ];
        let mut upstream = chunks(&parts);
        let (held, answered) = peek_first_stream_event(&mut upstream, 0).await.unwrap();
        assert!(answered && !held.is_empty());
        assert_eq!(replay(held, &mut upstream).await, parts.concat());
    }
}
