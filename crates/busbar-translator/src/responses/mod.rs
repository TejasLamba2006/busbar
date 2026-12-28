//! OpenAI Responses and Chat Completions wire translation.

mod allowed_tools;
pub(crate) use allowed_tools::is_hosted as is_hosted_tool;
mod content;
#[cfg(test)]
mod go_tests;
mod items;
mod json;
mod markdown;
#[cfg(test)]
mod markdown_tests;
mod missing_role;
mod namespaces;
mod request;
mod sse;
mod state;
mod stream;
mod toolcall;
mod tools;
mod usage;

/// Convert Chat response JSON into one Responses response object.
pub use json::{chat_response_to_responses, chat_response_to_responses_for};
/// Tool names a Responses client declared, for replaying calls in its own terms.
pub use namespaces::ClientTools;
/// Convert Responses request JSON into Chat Completions request JSON when input exists.
pub use request::responses_to_chat_request;
/// Render Responses events as SSE frames.
pub use sse::{format_responses_failed_sse, format_responses_sse};
/// Translate Chat Completions SSE chunks into Responses lifecycle events.
pub use stream::ResponsesTranslator;
/// Parse Responses-native usage into normalized token accounting.
pub use usage::parse_responses_usage;

/// Conversion result, with custom tool names retained for response stream translation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestTranslation {
    /// Upstream Chat request bytes, or original request bytes when unconverted.
    pub body: Vec<u8>,
    /// Custom tool names requiring freeform input event translation.
    pub custom_tool_names: Vec<String>,
    /// Wire tool name to the `(namespace, name)` the client declared.
    pub namespaced: std::collections::BTreeMap<String, (String, String)>,
    /// Whether Responses input was bridged to Chat format.
    pub converted: bool,
}

/// Missing role diagnostic returned for malformed Responses message input.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("missing message role: Missing required parameter: '{parameter}'")]
pub struct MissingMessageRole {
    /// Missing request parameter path.
    parameter: String,
}

/// One Responses API event and its decoded JSON payload.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ResponsesEvent {
    /// SSE event name.
    pub event: String,
    /// Decoded event JSON payload.
    pub data: serde_json::Value,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::StreamTranslator;
    use busbar_core::sse::SseEvent;
    use serde_json::Value;

    #[test]
    fn request_converts_input_tools_and_reasoning() {
        let out = responses_to_chat_request(br#"{"input":[{"type":"reasoning","summary":[{"text":"think"}]},{"type":"function_call","call_id":"c","name":"f","arguments":"{}"}],"tools":[{"type":"function","name":"f","parameters":{"type":"object"}}]}"#).unwrap();
        let body: Value = serde_json::from_slice(&out.body).unwrap();
        assert_eq!(body["messages"][0]["reasoning_content"], "think");
        assert_eq!(
            body["tools"][0]["function"]["parameters"]["properties"],
            serde_json::json!({})
        );
    }

    #[test]
    fn malformed_role_is_rejected() {
        assert!(
            responses_to_chat_request(br#"{"input":[{"type":"message","content":"x"}]}"#).is_err()
        );
    }

    #[test]
    fn stream_closes_text_and_response() {
        let mut stream = ResponsesTranslator::new("m", false);
        let mut events = stream.feed(SseEvent::data(
            r#"{"id":"c","choices":[{"index":0,"delta":{"content":"hello"}}]}"#,
        ));
        events.extend(stream.feed(SseEvent::data(
            r#"{"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#,
        )));
        assert!(
            events
                .iter()
                .any(|event| event.event.as_deref() == Some("response.completed"))
        );
    }

    #[test]
    fn preserves_unconverted_response_bytes_verbatim() {
        let body = br#"{"model":"gpt-5","stream":true,"big":9007199254740993}"#;
        let translated = responses_to_chat_request(body).unwrap();
        assert!(!translated.converted);
        assert_eq!(translated.body, body);
    }
}
