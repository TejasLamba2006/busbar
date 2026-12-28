//! Shared fixtures for the Go-port integration tests.
#![allow(dead_code)]

use busbar_translator::gemini::{
    GeminiContext, ProviderCaps, ProviderThinkingPlanner,
    stores::{GeminiStores, NoStores},
    translate_openai_to_gemini,
};
use busbar_translator::shared::tool_name_store::ToolNameStore;
use serde_json::Value;
use std::{collections::HashMap, sync::Mutex};

/// In-memory stand-in for the process-wide thought-signature and tool-name stores.
#[derive(Default)]
pub struct MemStores {
    names: ToolNameStore,
    signatures: Mutex<HashMap<String, String>>,
}

impl GeminiStores for MemStores {
    fn thought_signature(&self, id: &str, session: &str, _: &str, _: &str) -> String {
        let key = format!("{session}:{id}");
        self.signatures
            .lock()
            .map(|map| map.get(&key).cloned().unwrap_or_default())
            .unwrap_or_default()
    }
    fn store_thought_signature(&self, id: &str, signature: &str, session: &str, _: &str, _: &str) {
        if let Ok(mut map) = self.signatures.lock() {
            map.insert(format!("{session}:{id}"), signature.to_owned());
        }
    }
    fn tool_call_name(&self, id: &str, session: &str) -> String {
        self.names.get(id, session).unwrap_or_default()
    }
    fn store_tool_call_name(&self, id: &str, name: &str, session: &str) {
        self.names.insert(id, name, session);
    }
}

/// Like [`openai_to_gemini`] against caller-provided stores.
pub fn openai_to_gemini_with(body: &Value, stores: &dyn GeminiStores) -> Value {
    let (caps, planner) = (ProviderCaps, ProviderThinkingPlanner);
    let ctx = GeminiContext {
        stores,
        caps: &caps,
        thinking: &planner,
        session_id: "",
        api_key_id: "k",
    };
    translate_openai_to_gemini(body, &ctx).expect("translate request")
}

/// Runs the OpenAI -> Gemini request translation with no thinking plan and no stores.
pub fn openai_to_gemini(body: &Value) -> Value {
    let (caps, planner) = (ProviderCaps, ProviderThinkingPlanner);
    let ctx = GeminiContext {
        stores: &NoStores,
        caps: &caps,
        thinking: &planner,
        session_id: "s",
        api_key_id: "k",
    };
    translate_openai_to_gemini(body, &ctx).expect("translate request")
}
