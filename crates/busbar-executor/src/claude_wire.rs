use std::{collections::HashMap, sync::Arc};

use busbar_core::{Usage, sse::SseEvent};
use busbar_translator::StreamTranslator;
use serde_json::{Value, json};

/// What the chat layer decided about one attempt's final Claude body.
#[derive(Debug, Default)]
pub struct ClaudeFinish {
    /// Cloaked tool name to the client's own name; `None` when no tool was cloaked.
    pub tool_names: Option<HashMap<String, String>>,
    /// Headers that depend on the final body (betas, session id); they replace the attempt's own.
    pub headers: Vec<(String, String)>,
}

/// Shapes and signs the final Claude Messages body, after every conversion the executor does.
pub type ClaudeFinalizer = Arc<dyn Fn(&mut Value) -> ClaudeFinish + Send + Sync>;

tokio::task_local! {
    static CLAUDE_FINALIZER: ClaudeFinalizer;
}

/// Arms the Claude subscription finalizer for one attempt (the task-local pattern of
/// `with_zero_content_probe`).
// Not an `async fn`: that would hold `future` twice, as its argument and inside the scope.
pub fn with_claude_finalizer<F: Future>(
    finalizer: ClaudeFinalizer,
    future: F,
) -> impl Future<Output = F::Output> {
    CLAUDE_FINALIZER.scope(finalizer, future)
}

pub(crate) fn claude_finalizer() -> Option<ClaudeFinalizer> {
    CLAUDE_FINALIZER.try_with(Arc::clone).ok()
}

/// Runs each decloaked frame of a Claude stream through the decloaker; a frame it drops (a decoy
/// call's delta) vanishes, one it splits (a decoy turned into text) becomes two.
pub(crate) fn decloak_frames(
    decloaker: &mut Option<crate::ClaudeStreamDecloaker>,
    frames: Vec<SseEvent>,
) -> Vec<SseEvent> {
    let Some(decloaker) = decloaker else {
        return frames;
    };
    frames
        .into_iter()
        .flat_map(|frame| {
            decloaker
                .events(frame.data.as_bytes())
                .into_iter()
                .map(|decloaked| SseEvent {
                    event: if decloaked.event_type.is_empty() {
                        frame.event.clone()
                    } else {
                        Some(decloaked.event_type)
                    },
                    data: String::from_utf8_lossy(&decloaked.payload).into_owned(),
                    id: frame.id.clone(),
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Runs each translator's output through the next one: Claude frames to Chat chunks to the
/// Responses events a `/v1/responses` client reads. Usage is the first stage's, which still
/// sees the Claude cache counters.
pub(crate) struct Chain(pub Vec<Box<dyn StreamTranslator>>);

impl StreamTranslator for Chain {
    fn feed(&mut self, event: SseEvent) -> Vec<SseEvent> {
        self.0.iter_mut().fold(vec![event], |events, stage| {
            events.into_iter().flat_map(|event| stage.feed(event)).collect()
        })
    }

    fn completion_pending(&self) -> bool {
        self.0
            .iter()
            .any(|stage| stage.completion_pending())
    }

    fn finish(&mut self) -> Vec<SseEvent> {
        let mut out = Vec::new();
        for index in 0..self.0.len() {
            let mut events = self.0[index].finish();
            for stage in &mut self.0[index + 1..] {
                events = events.into_iter().flat_map(|event| stage.feed(event)).collect();
            }
            out.extend(events);
        }
        out
    }

    fn usage(&self) -> Option<Usage> {
        self.0.first().and_then(|stage| stage.usage())
    }
}

pub(crate) fn normalize_messages(body: Value, model: &str) -> Value {
    if body.get("messages").and_then(Value::as_array).is_none() {
        return body;
    }
    let prefill = busbar_translator::claude::intentional_prefill(&body);
    let mut body = busbar_translator::claude::sanitize_request_for_model(&body, prefill, model);
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return body;
    };
    let mut replacements = Vec::new();
    for message in messages.iter() {
        for block in message
            .get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let id = match block.get("type").and_then(Value::as_str) {
                Some("tool_use" | "server_tool_use") => block.get("id").and_then(Value::as_str),
                Some("tool_result" | "web_search_tool_result") => {
                    block.get("tool_use_id").and_then(Value::as_str)
                }
                _ => None,
            };
            if let Some(id) = id.filter(|id| !valid_tool_id(id))
                && !replacements
                    .iter()
                    .any(|(old, _): &(String, String)| old == id)
            {
                replacements.push((id.to_owned(), busbar_translator::claude::sanitize_tool_id(id)));
            }
        }
    }
    for message in messages.iter_mut() {
        let Some(blocks) = message.get_mut("content").and_then(Value::as_array_mut) else {
            continue;
        };
        for block in blocks.iter_mut() {
            let kind = block
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let key = if matches!(kind, "tool_use" | "server_tool_use") {
                "id"
            } else if matches!(kind, "tool_result" | "web_search_tool_result") {
                "tool_use_id"
            } else {
                continue;
            };
            let Some(old) = block.get(key).and_then(Value::as_str) else {
                continue;
            };
            if let Some((_, new)) = replacements.iter().find(|(source, _)| source == old) {
                block[key] = json!(new);
            }
        }
    }
    body
}

fn valid_tool_id(id: &str) -> bool {
    id.bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_tool_ids_are_rewritten_deterministically_and_kept_paired() {
        let body = json!({"messages":[
            {"role":"assistant","content":[{"type":"tool_use","id":"bad.id/with chars"},{"type":"tool_use","id":"call_ok-123"}]},
            {"role":"user","content":[{"type":"tool_result","tool_use_id":"bad.id/with chars"},{"type":"tool_result","tool_use_id":"call_ok-123"}]}
        ]});
        let once = normalize_messages(body.clone(), "claude-opus-5");
        let twice = normalize_messages(body, "claude-opus-5");
        let use_id = once["messages"][0]["content"][0]["id"].as_str().unwrap();
        let result_id = once["messages"][1]["content"][0]["tool_use_id"]
            .as_str()
            .unwrap();
        assert_eq!(use_id, result_id);
        assert!(valid_tool_id(use_id));
        assert_eq!(once, twice);
        assert_eq!(once["messages"][0]["content"][1]["id"], "call_ok-123");
    }
}
