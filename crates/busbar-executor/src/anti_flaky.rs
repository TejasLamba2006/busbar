//! Port of `internal/proxy/anti_flaky.go`: a finished 200 body that is empty or a repetition loop
//! reads as flaky and fails over to the next account.

use crate::zero_content::{
    Fields, first_choice_message, has_tool_calls, is_zero_content_response, looks_like_sse,
    parse_object, raw,
};

const MIN_DEGENERATE_RUNES: usize = 9;
const MAX_DEGENERATE_UNIT_RUNES: usize = 64;
const MIN_DEGENERATE_REPEATS: usize = 3;

/// Which half of the flaky verdict fired (Go `ZeroContentError.Reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlakyReason {
    ZeroContent,
    Degenerate,
}

impl FlakyReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ZeroContent => "zero-content",
            Self::Degenerate => "degenerate-content",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::ZeroContent => "upstream returned HTTP 200 with zero usable content",
            Self::Degenerate => "upstream returned HTTP 200 with degenerate repeated content",
        }
    }
}

tokio::task_local! {
    static ZERO_CONTENT_PROBE: bool;
}

/// Go `WithZeroContentProbe`: arms the zero-content detector for one attempt. `can_fallback`
/// is false for the last combo member, whose flaky answer is served as it came.
// Not an `async fn`: that would hold `future` twice, as its argument and inside the scope.
pub fn with_zero_content_probe<F: std::future::Future>(
    can_fallback: bool,
    future: F,
) -> impl Future<Output = F::Output> {
    ZERO_CONTENT_PROBE.scope(can_fallback, future)
}

/// Go `ZeroContentProbe`: `None` when unarmed, otherwise whether fallback is requested.
pub fn zero_content_probe() -> Option<bool> {
    ZERO_CONTENT_PROBE
        .try_with(|can_fallback| *can_fallback)
        .ok()
}

/// Body a flaky answer fails over with; the chat walk recognises it and parks nothing.
pub fn flaky_failure_body(reason: FlakyReason) -> String {
    reason.message().to_owned()
}

/// Whether a failed attempt is the flaky-answer failover rather than an account failure.
pub fn is_flaky_failure(status: u16, body: &[u8]) -> bool {
    status == 502
        && [FlakyReason::ZeroContent, FlakyReason::Degenerate]
            .iter()
            .any(|reason| body == reason.message().as_bytes())
}

/// Go `IsFlakyResponse`.
pub fn is_flaky_response(body: &[u8]) -> bool {
    is_zero_content_response(body) || is_degenerate_response(body)
}

/// Go `FlakyResponseError(...).Reason`.
pub fn flaky_response_reason(body: &[u8]) -> FlakyReason {
    if is_degenerate_response(body) {
        FlakyReason::Degenerate
    } else {
        FlakyReason::ZeroContent
    }
}

/// Go `IsDegenerateResponse`.
pub fn is_degenerate_response(body: &[u8]) -> bool {
    let trimmed = body.trim_ascii();
    if trimmed.first() != Some(&b'{') || looks_like_sse(trimmed) {
        return false;
    }
    let Some(probe) = parse_object(trimmed) else {
        return false;
    };
    if let Some(choices) = raw(&probe, "choices").filter(|raw| raw.starts_with('['))
        && let Some(text) = openai_text(choices)
    {
        return is_degenerate_text(&text);
    }
    if let Some(content) = raw(&probe, "content").filter(|raw| raw.starts_with('['))
        && let Some(text) = claude_text(content)
    {
        return is_degenerate_text(&text);
    }
    false
}

fn openai_text(choices: &str) -> Option<String> {
    let message: Fields = first_choice_message(choices)??;
    if has_tool_calls(raw(&message, "tool_calls"), raw(&message, "function_call")) {
        return None;
    }
    text_value(raw(&message, "content")?).filter(|text| !text.is_empty())
}

fn claude_text(content: &str) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Block {
        r#type: Option<String>,
        text: Option<String>,
    }
    let mut joined = String::new();
    for block in serde_json::from_str::<Vec<Block>>(content).ok()? {
        match block.r#type.as_deref() {
            Some("tool_use") => return None,
            Some("text") => joined.push_str(block.text.as_deref().unwrap_or_default()),
            _ => {}
        }
    }
    (!joined.is_empty()).then_some(joined)
}

fn text_value(content: &str) -> Option<String> {
    match content.as_bytes().first()? {
        b'"' => serde_json::from_str(content).ok(),
        b'[' => {
            #[derive(serde::Deserialize)]
            struct Part {
                text: Option<String>,
            }
            let parts: Vec<Part> = serde_json::from_str(content).ok()?;
            let joined: String = parts
                .iter()
                .filter_map(|part| part.text.as_deref())
                .collect();
            (!joined.is_empty()).then_some(joined)
        }
        _ => None,
    }
}

fn is_degenerate_text(text: &str) -> bool {
    let chars: Vec<char> = text.trim().chars().collect();
    let n = chars.len();
    if n < MIN_DEGENERATE_RUNES {
        return false;
    }
    if chars.iter().all(|ch| *ch == chars[0]) {
        return true;
    }
    (1..=MAX_DEGENERATE_UNIT_RUNES.min(n / MIN_DEGENERATE_REPEATS))
        .any(|period| (period..n).all(|index| chars[index] == chars[index % period]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_repetition_but_preserves_tool_and_reasoning_turns() {
        let body = format!(
            r#"{{"choices":[{{"message":{{"content":"{}"}}}}]}}"#,
            "OK.".repeat(12)
        );
        assert!(is_degenerate_response(body.as_bytes()));
        assert!(!is_degenerate_response(
            br#"{"choices":[{"message":{"content":"OK.OK.OK.OK.","tool_calls":[{"id":"call_1"}]}}]}"#,
        ));
        assert!(!is_degenerate_response(
            br#"{"choices":[{"message":{"content":"The capital is Paris."}}]}"#,
        ));
        assert!(is_degenerate_response(
            br#"{"content":[{"type":"text","text":"OK.OK.OK.OK.OK.OK.OK."}]}"#,
        ));
    }
}
