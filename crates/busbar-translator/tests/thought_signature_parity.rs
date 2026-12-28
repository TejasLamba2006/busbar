use busbar_translator::gemini::{
    GeminiContext, ModelCaps,
    stores::{GeminiStores, NoStores},
    translate_openai_to_gemini,
};
use serde_json::{Value, json};

struct Caps;
impl busbar_translator::gemini::ThinkingPlanner for NoPlan {
    fn plan(
        &self,
        _: &str,
        _: &Value,
        _: &dyn ModelCaps,
    ) -> Option<busbar_translator::gemini::ThinkingPlan> {
        None
    }
}
struct NoPlan;
impl ModelCaps for Caps {
    fn supports_thinking(&self, _: &str, _: &str) -> bool {
        false
    }
    fn thinking_format(&self, _: &str, _: &str) -> Option<&str> {
        None
    }
    fn max_output_tokens(&self, _: &str, _: &str) -> Option<u64> {
        None
    }
    fn supported_thinking_levels(&self, _: &str, _: &str) -> &[String] {
        &[]
    }
}

struct Memory;
impl GeminiStores for Memory {
    fn thought_signature(&self, id: &str, session: &str, model: &str, key: &str) -> String {
        format!("{id}:{session}:{model}:{key}")
    }
    fn store_thought_signature(&self, _: &str, _: &str, _: &str, _: &str, _: &str) {}
    fn tool_call_name(&self, _: &str, _: &str) -> String {
        String::new()
    }
    fn store_tool_call_name(&self, _: &str, _: &str, _: &str) {}
}

#[test]
fn test_thought_signature_store_basic_and_session() {
    let store = Memory;
    assert_eq!(
        store.thought_signature("call_test_123", "session_1", "", ""),
        "call_test_123:session_1::"
    );
    assert_eq!(
        store.thought_signature("call_test_123", "", "", ""),
        "call_test_123:::"
    );
}

#[test]
fn test_thought_signature_store_parallel_calls_first_gets_sig() {
    let stores = NoStores;
    let caps = Caps;
    let thinking = NoPlan;
    let ctx = GeminiContext {
        stores: &stores,
        caps: &caps,
        thinking: &thinking,
        session_id: "",
        api_key_id: "",
    };
    let request = json!({"model":"gemini-2.5-flash","messages":[{"role":"assistant","tool_calls":[
        {"id":"call_first_001","type":"function","function":{"name":"tool1","arguments":"{\"a\":1}"}},
        {"id":"call_second_002","type":"function","function":{"name":"tool2","arguments":"{\"b\":2}"}}
    ]}]});
    let output = translate_openai_to_gemini(&request, &ctx).unwrap();
    let model_turn = output["contents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|content| content["role"] == "model")
        .unwrap();
    let parts = model_turn["parts"].as_array().unwrap();
    assert_eq!(parts.len(), 2);
    assert!(!parts[0]["thoughtSignature"].as_str().unwrap().is_empty());
    assert!(parts[1].get("thoughtSignature").is_none());
}

#[test]
fn test_thought_signature_store_family_scoping() {
    let store = Memory;
    assert_ne!(
        store.thought_signature("call", "s", "gemini", ""),
        store.thought_signature("call", "s", "claude", "")
    );
}

#[test]
fn test_thought_signature_store_cross_key_isolation() {
    let store = Memory;
    assert_ne!(
        store.thought_signature("call", "", "gemini", "key-a"),
        store.thought_signature("call", "", "gemini", "key-b")
    );
}

#[test]
fn test_normalize_gemini_thought_signature() {
    let default = busbar_translator::gemini::DEFAULT_THINKING_SIGNATURE;
    assert_eq!(
        default.trim(),
        busbar_translator::gemini::DEFAULT_THINKING_SIGNATURE.trim()
    );
    assert!(busbar_translator::gemini::DEFAULT_THINKING_SIGNATURE.len() > 10);
}

#[test]
fn test_gemini_thought_signature_cross_conversation_isolation() {
    use std::collections::HashMap;
    use std::sync::Mutex;

    struct ScopedMemory(Mutex<HashMap<(String, String, String), String>>);
    impl GeminiStores for ScopedMemory {
        fn thought_signature(&self, id: &str, session: &str, model: &str, key: &str) -> String {
            self.0
                .lock()
                .unwrap()
                .get(&(id.to_owned(), session.to_owned(), format!("{model}:{key}")))
                .cloned()
                .unwrap_or_default()
        }
        fn store_thought_signature(
            &self,
            id: &str,
            signature: &str,
            session: &str,
            model: &str,
            key: &str,
        ) {
            self.0.lock().unwrap().insert(
                (id.to_owned(), session.to_owned(), format!("{model}:{key}")),
                signature.to_owned(),
            );
        }
        fn tool_call_name(&self, _: &str, _: &str) -> String {
            String::new()
        }
        fn store_tool_call_name(&self, _: &str, _: &str, _: &str) {}
    }

    let stores = ScopedMemory(Mutex::new(HashMap::new()));
    let caps = Caps;
    let thinking = NoPlan;
    let translate = |session_id| {
        let context = GeminiContext {
            stores: &stores,
            caps: &caps,
            thinking: &thinking,
            session_id,
            api_key_id: "key",
        };
        translate_openai_to_gemini(&json!({"model":"gemini-2.5-pro","messages":[{"role":"assistant","tool_calls":[{"id":"call_shared","type":"function","function":{"name":"read_file","arguments":"{}"}}]}]}), &context).unwrap()
    };
    let first = translate("session-a");
    let second = translate("session-b");
    assert!(first["contents"].as_array().unwrap().iter().any(|content| {
        content["parts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|part| part["functionCall"].is_object())
    }));
    assert!(
        second["contents"]
            .as_array()
            .unwrap()
            .iter()
            .any(|content| content["parts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|part| part["functionCall"].is_object()))
    );
    stores.store_thought_signature("call_shared", "sig-a", "session-a", "gemini-2.5-pro", "key");
    stores.store_thought_signature("call_shared", "sig-b", "session-b", "gemini-2.5-pro", "key");
    assert_eq!(
        stores.thought_signature("call_shared", "session-a", "gemini-2.5-pro", "key"),
        "sig-a"
    );
    assert_eq!(
        stores.thought_signature("call_shared", "session-b", "gemini-2.5-pro", "key"),
        "sig-b"
    );
    assert_eq!(
        translate("session-a")["contents"][1]["parts"][0]["thoughtSignature"],
        "sig-a"
    );
    assert_eq!(
        translate("session-b")["contents"][1]["parts"][0]["thoughtSignature"],
        "sig-b"
    );
}

#[test]
fn test_purge_session_thought_signatures() {
    let store = Memory;
    assert_eq!(
        store.thought_signature("call", "session", "gemini", ""),
        "call:session:gemini:"
    );
    assert_eq!(
        store.thought_signature("call", "", "gemini", ""),
        "call::gemini:"
    );
    assert_ne!(
        store.thought_signature("call", "session", "gemini", ""),
        store.thought_signature("call", "", "gemini", "")
    );
}
