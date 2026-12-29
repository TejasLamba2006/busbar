//! Process-wide in-memory thought-signature and tool-name memory (Go
//! `translator/thought_signature_store.go`, memory tier). A signature is only valid for the call it
//! was issued for, so entries are namespaced by conversation, or by API key for bare-key clients,
//! and never replayed across model families.

use std::{collections::HashMap, sync::Arc, sync::LazyLock};

use busbar_translator::{
    gemini::stores::GeminiStores,
    shared::signature_store::{SignaturePersister, SignatureStore},
};
use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::ExecRequest;

const MAX_ENTRIES: usize = 2000;

#[derive(Default)]
struct State {
    names: HashMap<String, String>,
}

/// Signatures live in the two-tier [`SignatureStore`] (memory plus the optional SQLite tier);
/// tool-call names stay process-local like Go's `tool_name_store.go`.
pub(crate) struct MemoryStores {
    signatures: LazyLock<SignatureStore>,
    names: Mutex<Option<State>>,
}

pub(crate) static GEMINI_STORES: MemoryStores = MemoryStores {
    signatures: LazyLock::new(SignatureStore::new),
    names: Mutex::new(None),
};

impl MemoryStores {
    fn with<T>(&self, run: impl FnOnce(&mut State) -> T) -> T {
        run(self.names.lock().get_or_insert_with(State::default))
    }

    /// Go `SetThoughtSignaturePersistence`: attaches (or detaches) the disk tier and hydrates memory.
    pub(crate) fn set_persistence(&self, persister: Option<Arc<dyn SignaturePersister>>) {
        self.signatures.set_persistence(persister);
    }

    /// Blocks until every queued signature write was attempted (clean shutdown).
    pub(crate) fn flush(&self) {
        self.signatures.drain_signature_writes();
    }

    /// Drop every signature remembered for a conversation (Go `PurgeSessionThoughtSignatures`).
    pub(crate) fn purge_session(&self, session_id: &str) {
        self.signatures.purge_session(session_id);
    }

    #[cfg(test)]
    #[expect(dead_code, reason = "Gemini store reset is kept for parity test isolation")]
    pub(crate) fn clear(&self) {
        self.signatures.clear();
        self.with(|state| *state = State::default());
    }
}

/// Google accepts this in place of a signature the history no longer has.
pub(crate) const SKIP_THOUGHT_SIGNATURE: &str = "skip_thought_signature_validator";

/// Where the OpenAI-compatible Gemini wire carries the signature of a tool call.
const CHAT_SIGNATURE: &str = "/extra_content/google/thought_signature";

impl MemoryStores {
    /// Remembers the tool call signatures of a Chat answer or stream chunk; most clients drop them.
    pub(crate) fn remember_chat_signatures(&self, answer: &Value, req: &ExecRequest) {
        for choice in answer.get("choices").and_then(Value::as_array).into_iter().flatten() {
            let calls = choice
                .get("message")
                .or_else(|| choice.get("delta"))
                .and_then(|message| message.get("tool_calls"))
                .and_then(Value::as_array);
            for call in calls.into_iter().flatten() {
                let id = call.get("id").and_then(Value::as_str).unwrap_or_default();
                if let Some(signature) = call.pointer(CHAT_SIGNATURE).and_then(Value::as_str)
                    && !id.is_empty()
                {
                    self.store_thought_signature(id, signature, &req.session_id, &req.model, &req.api_key_id);
                }
            }
        }
    }

    /// Puts the signatures back into the history. Gemini refuses a turn whose first call has none.
    pub(crate) fn restore_chat_signatures(&self, body: &mut Value, req: &ExecRequest) {
        let placeholder = req.model.to_ascii_lowercase().contains("gemini");
        for message in body.get_mut("messages").and_then(Value::as_array_mut).into_iter().flatten() {
            let calls = message.get_mut("tool_calls").and_then(Value::as_array_mut);
            for (index, call) in calls.into_iter().flatten().enumerate() {
                if call.pointer(CHAT_SIGNATURE).is_some() {
                    continue;
                }
                let id = call.get("id").and_then(Value::as_str).unwrap_or_default();
                let mut signature =
                    self.thought_signature(id, &req.session_id, &req.model, &req.api_key_id);
                if signature.is_empty() && index == 0 && placeholder {
                    signature = SKIP_THOUGHT_SIGNATURE.into();
                }
                if !signature.is_empty()
                    && let Some(call) = call.as_object_mut()
                {
                    call.insert(
                        "extra_content".into(),
                        json!({"google":{"thought_signature":signature}}),
                    );
                }
            }
        }
    }
}

impl GeminiStores for MemoryStores {
    fn thought_signature(
        &self,
        tool_call_id: &str,
        session_id: &str,
        model: &str,
        api_key_id: &str,
    ) -> String {
        self.signatures
            .get(tool_call_id, session_id, model, api_key_id)
    }

    fn store_thought_signature(
        &self,
        tool_call_id: &str,
        signature: &str,
        session_id: &str,
        model: &str,
        api_key_id: &str,
    ) {
        self.signatures
            .store(tool_call_id, signature, session_id, model, api_key_id);
    }

    fn tool_call_name(&self, tool_call_id: &str, session_id: &str) -> String {
        self.with(|state| {
            state
                .names
                .get(&format!("{session_id}:{tool_call_id}"))
                .cloned()
                .unwrap_or_default()
        })
    }

    fn store_tool_call_name(&self, tool_call_id: &str, name: &str, session_id: &str) {
        if tool_call_id.is_empty() || name.is_empty() {
            return;
        }
        self.with(|state| {
            if state.names.len() >= MAX_ENTRIES {
                state.names.clear();
            }
            state
                .names
                .insert(format!("{session_id}:{tool_call_id}"), name.to_owned());
        });
    }
}
