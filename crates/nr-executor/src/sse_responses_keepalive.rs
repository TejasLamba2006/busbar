//! Responses-lane keep-alive frame (Go `sse_responses_keepalive.go`).
//!
//! Rebuilt from the identity of the real stream: once a whole identity-carrying data line
//! (`response.created` / `response.in_progress`) has been written downstream, the keep-alive
//! reuses that response's id, created_at, model and a sequence number past the highest one
//! observed. Before any such line passes it is the comment heartbeat: a synthetic id would break
//! openai-node's identity guard ("Lifecycle response identity changed").

use serde_json::{Value, json};

/// Comment heartbeat every OpenAI/Claude lane sends.
pub const DEFAULT_HEARTBEAT_FRAME: &[u8] = b": keep-alive\n\n";

/// Model a keep-alive carries before the gateway knows which one the client asked for.
const FALLBACK_MODEL: &str = "keepalive";

/// A line that never completes is a broken stream, not worth unbounded memory.
const MAX_PENDING_LINE: usize = 256 * 1024;

#[derive(Debug, Default)]
pub struct ResponsesKeepAlive {
    /// Requested model, used when the observed events name none.
    fallback_model: String,
    identity: Option<Identity>,
    max_seq: i64,
    /// Line the writer has not yet seen complete, so a split frame is never half-read.
    pending: Vec<u8>,
}

#[derive(Debug)]
struct Identity {
    id: String,
    created_at: i64,
    model: String,
}

impl ResponsesKeepAlive {
    pub fn new(fallback_model: &str) -> Self {
        Self {
            fallback_model: fallback_model.to_owned(),
            ..Self::default()
        }
    }

    /// Feeds bytes written to the client through the identity tracker.
    pub fn observe(&mut self, bytes: &[u8]) {
        self.pending.extend_from_slice(bytes);
        while let Some(end) = self.pending.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = self.pending.drain(..=end).collect();
            self.read_identity(&line[..end]);
        }
        if self.pending.len() > MAX_PENDING_LINE {
            self.pending.clear();
        }
    }

    /// Adopts the identity of one complete line and tracks the highest `sequence_number` on
    /// any data line. Only a whole, readable line may rewrite the identity.
    fn read_identity(&mut self, line: &[u8]) {
        let Some(payload) = line.strip_prefix(b"data:") else {
            return;
        };
        let Ok(event) = serde_json::from_slice::<Value>(payload.trim_ascii()) else {
            return;
        };
        if let Some(sequence) = event.get("sequence_number").and_then(Value::as_f64) {
            self.max_seq = self.max_seq.max(sequence as i64);
        }
        if !matches!(
            event.get("type").and_then(Value::as_str),
            Some("response.created" | "response.in_progress")
        ) {
            return;
        }
        let response = &event["response"];
        let id = response
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let created_at = response
            .get("created_at")
            .and_then(Value::as_f64)
            .unwrap_or_default();
        if id.is_empty() || created_at <= 0.0 {
            return;
        }
        let model = [
            response
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or_default(),
            &self.fallback_model,
        ]
        .into_iter()
        .find(|model| !model.is_empty())
        .unwrap_or(FALLBACK_MODEL);
        self.identity = Some(Identity {
            id: id.to_owned(),
            created_at: created_at as i64,
            model: model.to_owned(),
        });
    }

    /// The comment heartbeat before the real identity exists; afterwards a complete
    /// `response.in_progress` event reusing it with a sequence number past the highest seen, so
    /// gap-detecting clients never see a duplicate.
    pub fn frame(&self) -> Vec<u8> {
        let Some(identity) = &self.identity else {
            return DEFAULT_HEARTBEAT_FRAME.to_vec();
        };
        let payload = json!({
            "type": "response.in_progress",
            "sequence_number": self.max_seq + 1,
            "response": {
                "id": identity.id,
                "object": "response",
                "created_at": identity.created_at,
                "status": "in_progress",
                "model": identity.model,
                "output": [],
                "error": null,
                "incomplete_details": null,
                "background": false,
                "parallel_tool_calls": true,
                "tool_choice": "auto",
                "tools": [],
            },
        });
        format!("event: response.in_progress\ndata: {payload}\n\n").into_bytes()
    }
}
