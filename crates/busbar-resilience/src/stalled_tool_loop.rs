//! Detects an agent spinning on identical tool calls, per session or per request history.

use crate::clock::{Clock, SystemClock};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// Consecutive identical tool calls before an intervention fires.
pub const DEFAULT_STALLED_TOOL_LOOP_THRESHOLD: usize = 3;
/// Idle time after which a session's history is dropped.
pub const DEFAULT_STALLED_TOOL_LOOP_WINDOW: Duration = Duration::from_secs(15 * 60);

/// Intervention returned when a stalled tool loop is detected.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, thiserror::Error)]
#[error("{message}")]
pub struct StalledLoopIntervention {
    pub tool_name: String,
    pub call_count: usize,
    pub message: String,
    pub intervention: String,
}

impl StalledLoopIntervention {
    fn new(tool_name: &str, call_count: usize) -> Self {
        let mut found = Self {
            tool_name: tool_name.to_owned(),
            call_count,
            message: format!(
                "stalled tool loop detected: tool {tool_name:?} called {call_count} consecutive times with identical arguments"
            ),
            intervention: String::new(),
        };
        found.intervention = found.format_assistant_intervention();
        found
    }

    /// Structured intervention text shown to the agent.
    pub fn format_assistant_intervention(&self) -> String {
        format!(
            "System Intervention [StalledToolLoopDetected]: You have called tool {:?} {} consecutive times with identical arguments without state progression. Stop spinning. Evaluate why prior attempts produced no new state, alter your arguments or approach, or summarize your findings to the user.",
            self.tool_name, self.call_count
        )
    }
}

/// SHA-256 of the whitespace-trimmed arguments payload.
pub fn hash_tool_arguments(args: &str) -> String {
    hex::encode(Sha256::digest(args.trim().as_bytes()))
}

struct SessionHistory {
    last_tool_hash: String,
    consecutive: usize,
    last_updated: Instant,
}

/// Tracks repeated tool calls per session.
pub struct StalledToolLoopDetector {
    threshold: usize,
    ttl: Duration,
    clock: Arc<dyn Clock>,
    sessions: Mutex<HashMap<String, SessionHistory>>,
}

impl StalledToolLoopDetector {
    /// Zero `threshold` / `ttl` take the defaults.
    pub fn new(threshold: usize, ttl: Duration) -> Self {
        Self::with_clock(threshold, ttl, Arc::new(SystemClock))
    }

    /// Same as [`Self::new`] with an injectable clock.
    pub fn with_clock(threshold: usize, ttl: Duration, clock: Arc<dyn Clock>) -> Self {
        Self {
            threshold: if threshold == 0 {
                DEFAULT_STALLED_TOOL_LOOP_THRESHOLD
            } else {
                threshold
            },
            ttl: if ttl.is_zero() {
                DEFAULT_STALLED_TOOL_LOOP_WINDOW
            } else {
                ttl
            },
            clock,
            sessions: Mutex::new(HashMap::new()),
        }
    }

    /// Records a call; returns an intervention once the threshold is reached.
    pub fn record_tool_call(
        &self,
        session_key: &str,
        tool_name: &str,
        raw_args: &str,
    ) -> Option<StalledLoopIntervention> {
        if session_key.is_empty() || tool_name.is_empty() {
            return None;
        }
        let now = self.clock.now();
        let full_key = format!("{tool_name}:{}", hash_tool_arguments(raw_args));
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        sessions.retain(|_, s| now.saturating_duration_since(s.last_updated) <= self.ttl);

        let Some(session) = sessions.get_mut(session_key) else {
            sessions.insert(
                session_key.to_owned(),
                SessionHistory {
                    last_tool_hash: full_key,
                    consecutive: 1,
                    last_updated: now,
                },
            );
            return None;
        };
        session.last_updated = now;
        if session.last_tool_hash == full_key {
            session.consecutive += 1;
        } else {
            session.last_tool_hash = full_key;
            session.consecutive = 1;
        }
        (session.consecutive >= self.threshold)
            .then(|| StalledLoopIntervention::new(tool_name, session.consecutive))
    }

    /// Drops a session, typically when the user sends a new message.
    pub fn reset_session(&self, session_key: &str) {
        if !session_key.is_empty() {
            self.sessions
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(session_key);
        }
    }

    /// Current consecutive identical-call count for a session (0 when unknown).
    pub fn consecutive_count(&self, session_key: &str) -> usize {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session_key)
            .map_or(0, |s| s.consecutive)
    }
}

fn tool_call_args(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Statelessly scans one request's message history for a tail of identical consecutive
/// tool calls (OpenAI `tool_calls` and Claude `tool_use`); a human user turn resets the run.
pub fn inspect_history_turns(
    messages: &[Value],
    threshold: usize,
) -> Option<StalledLoopIntervention> {
    let threshold = if threshold == 0 {
        DEFAULT_STALLED_TOOL_LOOP_THRESHOLD
    } else {
        threshold
    };
    if messages.len() < threshold {
        return None;
    }
    let mut calls: Vec<(String, String)> = Vec::new();
    for msg in messages {
        match msg.get("role").and_then(Value::as_str) {
            Some("user") => {
                // Claude sends tool_result blocks inside user messages; only human text resets.
                let only_tool_result =
                    msg.get("content")
                        .and_then(Value::as_array)
                        .is_some_and(|blocks| {
                            !blocks.is_empty()
                                && !blocks.iter().any(|b| {
                                    b.get("type").and_then(Value::as_str) == Some("text")
                                        && b.get("text")
                                            .and_then(Value::as_str)
                                            .is_some_and(|t| !t.trim().is_empty())
                                })
                        });
                if !only_tool_result {
                    calls.clear();
                }
            }
            Some("assistant") => {
                for call in msg
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let function = call.get("function");
                    let field = |v: Option<&Value>, key: &str| {
                        v.and_then(|v| v.get(key))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned()
                    };
                    let mut name = field(function, "name");
                    if name.is_empty() {
                        name = field(Some(call), "name");
                    }
                    if name.is_empty() {
                        continue;
                    }
                    let mut args = field(function, "arguments");
                    if args.is_empty() {
                        args = field(Some(call), "arguments");
                    }
                    calls.push((name, hash_tool_arguments(&args)));
                }
                for block in msg
                    .get("content")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if block.get("type").and_then(Value::as_str) != Some("tool_use") {
                        continue;
                    }
                    let name = block.get("name").and_then(Value::as_str).unwrap_or("");
                    if name.is_empty() {
                        continue;
                    }
                    let args = block.get("input").map(tool_call_args).unwrap_or_default();
                    calls.push((name.to_owned(), hash_tool_arguments(&args)));
                }
            }
            _ => {}
        }
    }
    if calls.len() < threshold {
        return None;
    }
    let last = calls.last()?;
    let run = calls.iter().rev().take_while(|c| *c == last).count();
    (run >= threshold).then(|| StalledLoopIntervention::new(&last.0, threshold))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct FakeClock(Mutex<Instant>);
    impl Clock for FakeClock {
        fn now(&self) -> Instant {
            *self.0.lock().unwrap()
        }
    }

    fn openai(name: &str, args: &str) -> Value {
        json!({"role": "assistant", "tool_calls": [{"function": {"name": name, "arguments": args}}]})
    }
    fn claude(id: &str, name: &str, input: &str) -> Value {
        json!({"role": "assistant", "content": [{"type": "tool_use", "id": id, "name": name, "input": input}]})
    }
    fn tool_result(id: &str) -> Value {
        json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": id, "content": "not found"}]})
    }

    // go: internal/resilience/stalled_tool_loop_test.go::TestStalledToolLoopDetector_ConsecutiveIdenticalCalls
    #[test]
    fn detector_consecutive_identical_calls() {
        let d = StalledToolLoopDetector::new(3, Duration::ZERO);
        let args = r#"{"command":"cat file.txt"}"#;
        assert!(d.record_tool_call("sess-123", "bash", args).is_none());
        assert_eq!(d.consecutive_count("sess-123"), 1);
        assert!(d.record_tool_call("sess-123", "bash", args).is_none());
        assert_eq!(d.consecutive_count("sess-123"), 2);
        let found = d
            .record_tool_call("sess-123", "bash", args)
            .expect("intervention on call 3");
        assert_eq!(found.tool_name, "bash");
        assert_eq!(found.call_count, 3);
        assert!(!found.intervention.is_empty());
    }

    // go: internal/resilience/stalled_tool_loop_test.go::TestStalledToolLoopDetector_ResetOnDifferentToolOrArgs
    #[test]
    fn detector_reset_on_different_tool_or_args() {
        let d = StalledToolLoopDetector::new(3, Duration::ZERO);
        d.record_tool_call("s", "bash", r#"{"command":"ls"}"#);
        d.record_tool_call("s", "bash", r#"{"command":"ls"}"#);
        assert_eq!(d.consecutive_count("s"), 2);
        assert!(
            d.record_tool_call("s", "bash", r#"{"command":"ls -la"}"#)
                .is_none()
        );
        assert_eq!(d.consecutive_count("s"), 1);
        assert!(
            d.record_tool_call("s", "read_file", r#"{"path":"main.go"}"#)
                .is_none()
        );
        assert_eq!(d.consecutive_count("s"), 1);
    }

    // go: internal/resilience/stalled_tool_loop_test.go::TestStalledToolLoopDetector_ResetSession
    #[test]
    fn detector_reset_session() {
        let d = StalledToolLoopDetector::new(3, Duration::ZERO);
        d.record_tool_call("s", "bash", r#"{"cmd":"pwd"}"#);
        d.record_tool_call("s", "bash", r#"{"cmd":"pwd"}"#);
        assert_eq!(d.consecutive_count("s"), 2);
        d.reset_session("s");
        assert_eq!(d.consecutive_count("s"), 0);
        d.record_tool_call("s", "bash", r#"{"cmd":"pwd"}"#);
        assert_eq!(d.consecutive_count("s"), 1);
    }

    // go: internal/resilience/stalled_tool_loop_test.go::TestStalledToolLoopDetector_TTLExpiry
    #[test]
    fn detector_ttl_expiry() {
        let clock = Arc::new(FakeClock(Mutex::new(Instant::now())));
        let d = StalledToolLoopDetector::with_clock(3, Duration::from_millis(50), clock.clone());
        d.record_tool_call("s", "bash", r#"{"cmd":"pwd"}"#);
        d.record_tool_call("s", "bash", r#"{"cmd":"pwd"}"#);
        assert_eq!(d.consecutive_count("s"), 2);
        *clock.0.lock().unwrap() += Duration::from_millis(70);
        assert!(
            d.record_tool_call("s", "bash", r#"{"cmd":"pwd"}"#)
                .is_none()
        );
        assert_eq!(d.consecutive_count("s"), 1);
    }

    // go: internal/resilience/stalled_tool_loop_test.go::TestInspectHistoryTurns_OpenAIToolCalls
    #[test]
    fn inspect_history_turns_openai_tool_calls() {
        let test = r#"{"command":"go test ./..."}"#;
        let found = inspect_history_turns(
            &[
                json!({"role": "user", "content": "run tests"}),
                openai("bash", test),
                json!({"role": "tool", "content": "FAIL"}),
                openai("bash", test),
                json!({"role": "tool", "content": "FAIL"}),
                openai("bash", test),
            ],
            3,
        )
        .expect("loop detected");
        assert_eq!((found.tool_name.as_str(), found.call_count), ("bash", 3));

        let ls = r#"{"command":"ls"}"#;
        let interrupted = [
            openai("bash", ls),
            json!({"role": "tool", "content": "a.txt"}),
            openai("bash", ls),
            json!({"role": "user", "content": "please continue"}),
            openai("bash", ls),
        ];
        assert!(inspect_history_turns(&interrupted, 3).is_none());

        let different = [
            openai("bash", ls),
            json!({"role": "tool", "content": "a.txt"}),
            openai("bash", r#"{"command":"cat a.txt"}"#),
            json!({"role": "tool", "content": "hello"}),
            openai("bash", r#"{"command":"rm a.txt"}"#),
        ];
        assert!(inspect_history_turns(&different, 3).is_none());
    }

    // go: internal/resilience/stalled_tool_loop_test.go::TestInspectHistoryTurns_ClaudeToolUse
    #[test]
    fn inspect_history_turns_claude_tool_use() {
        let input = r#"{"path":"config.json"}"#;
        let found = inspect_history_turns(
            &[
                claude("tool_1", "view_file", input),
                tool_result("tool_1"),
                claude("tool_2", "view_file", input),
                tool_result("tool_2"),
                claude("tool_3", "view_file", input),
            ],
            3,
        )
        .expect("loop detected");
        assert_eq!(
            (found.tool_name.as_str(), found.call_count),
            ("view_file", 3)
        );
    }

    // go: internal/resilience/stalled_tool_loop_test.go::TestInspectHistoryTurns_NonStringTextBlockNoPanic
    #[test]
    fn inspect_history_turns_non_string_text_block() {
        let input = r#"{"path":"config.json"}"#;
        let found = inspect_history_turns(
            &[
                claude("tool_1", "view_file", input),
                json!({"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "tool_1", "content": "not found"},
                    {"type": "text", "text": null}
                ]}),
                claude("tool_2", "view_file", input),
                json!({"role": "user", "content": [{"type": "text", "text": 42}]}),
                claude("tool_3", "view_file", input),
            ],
            3,
        )
        .expect("loop detected");
        assert_eq!(
            (found.tool_name.as_str(), found.call_count),
            ("view_file", 3)
        );
    }
}
