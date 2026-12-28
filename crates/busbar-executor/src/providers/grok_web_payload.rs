use base64::Engine;
use serde_json::{Value, json};

#[cfg(test)]
mod go_tests {
    use super::*;

    // go: internal/proxy/executor/grok_web_test.go::TestGrokResolveModel
    #[test]
    fn grok_payload_resolves_models_to_supported_wire_modes() {
        // Every catalog name goes to the one modelName the endpoint accepts, plus its account-gated mode.
        for (name, mode) in [
            ("grok-3", "MODEL_MODE_FAST"),
            ("grok-3-mini", "MODEL_MODE_GROK_4_1_MINI_THINKING"),
            ("grok-3-thinking", "MODEL_MODE_GROK_4_1_THINKING"),
            ("grok-4", "MODEL_MODE_FAST"),
            ("grok-4-mini", "MODEL_MODE_GROK_4_1_MINI_THINKING"),
            ("grok-4-thinking", "MODEL_MODE_GROK_4_1_THINKING"),
            ("grok-4-heavy", "MODEL_MODE_EXPERT"),
            ("grok-4.1-mini", "MODEL_MODE_GROK_4_1_MINI_THINKING"),
            ("grok-4.1-fast", "MODEL_MODE_FAST"),
            ("grok-4.1-expert", "MODEL_MODE_EXPERT"),
            ("grok-4.1-thinking", "MODEL_MODE_GROK_4_1_THINKING"),
            ("grok-4.2", "MODEL_MODE_GROK_420"),
            ("grok-4.20", "MODEL_MODE_GROK_420"),
            ("grok-4.20-beta", "MODEL_MODE_GROK_420"),
            // An unmapped model defaults to the reliably available FAST mode.
            ("not-a-model", "MODEL_MODE_FAST"),
        ] {
            let wire = payload(name, String::new());
            assert_eq!(wire["modelMode"], mode, "{name}");
            assert_eq!(wire["modelName"], "grok-4-1-thinking-1129", "{name} routes to a model the endpoint refuses");
        }
    }

    // go: internal/proxy/executor/grok_web_test.go::TestGrokParseMessages
    #[test]
    fn grok_prompt_folds_roles_and_keeps_final_user_text_unprefixed() {
        let messages = vec![
            json!({"role":"system","content":"be brief"}),
            json!({"role":"developer","content":"dev only"}),
            json!({"role":"user","content":"first question"}),
            json!({"role":"assistant","content":[{"type":"text","text":"an answer"}]}),
            json!({"role":"user","content":"second question"}),
        ];
        assert_eq!(prompt(&messages), "system: be brief\n\nsystem: dev only\n\nuser: first question\n\nassistant: an answer\n\nsecond question");
    }
}
pub(super) fn prompt(messages: &[Value]) -> String {
    let mut turns = Vec::with_capacity(messages.len());
    for message in messages {
        let role = match message
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("user")
        {
            "developer" => "system",
            role => role,
        };
        let content = match message.get("content") {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Array(parts)) => parts
                .iter()
                .filter_map(|part| {
                    part.as_str()
                        .or_else(|| part.get("text").and_then(Value::as_str))
                })
                .collect::<Vec<_>>()
                .join("\n"),
            _ => String::new(),
        };
        if !content.trim().is_empty() {
            turns.push((role, content));
        }
    }
    let last_user = turns.iter().rposition(|(role, _)| *role == "user");
    turns
        .into_iter()
        .enumerate()
        .map(|(index, (role, text))| {
            if Some(index) == last_user {
                text
            } else {
                format!("{role}: {text}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

pub(super) fn payload(model: &str, prompt: String) -> Value {
    let model = match model {
        "grok-3" | "grok-4" | "grok-4.1-fast" => model,
        "grok-3-mini" | "grok-4-mini" | "grok-4.1-mini" => model,
        "grok-3-thinking" | "grok-4-thinking" | "grok-4.1-thinking" => model,
        "grok-4-heavy" | "grok-4.1-expert" => model,
        "grok-4.2" | "grok-4.20" | "grok-4.20-beta" => model,
        _ => "grok-4.1-fast",
    };
    let mode = match model {
        "grok-3-mini" | "grok-4-mini" | "grok-4.1-mini" => "MODEL_MODE_GROK_4_1_MINI_THINKING",
        "grok-3-thinking" | "grok-4-thinking" | "grok-4.1-thinking" => {
            "MODEL_MODE_GROK_4_1_THINKING"
        }
        "grok-4-heavy" | "grok-4.1-expert" => "MODEL_MODE_EXPERT",
        "grok-4.2" | "grok-4.20" | "grok-4.20-beta" => "MODEL_MODE_GROK_420",
        _ => "MODEL_MODE_FAST",
    };
    json!({
        "temporary": true, "modelName": "grok-4-1-thinking-1129", "modelMode": mode,
        "message": prompt, "fileAttachments": [], "imageAttachments": [],
        "disableSearch": false, "enableImageGeneration": false, "returnImageBytes": false,
        "returnRawGrokInXaiRequest": false, "enableImageStreaming": false,
        "imageGenerationCount": 0, "forceConcise": false, "toolOverrides": {},
        "enableSideBySide": true, "sendFinalMetadata": true, "isReasoning": false,
        "disableTextFollowUps": false, "disableMemory": true, "forceSideBySide": false,
        "isAsyncChat": false, "disableSelfHarmShortCircuit": false,
        "deviceEnvInfo": {"darkModeEnabled":false,"devicePixelRatio":2,"screenWidth":2056,"screenHeight":1329,"viewportWidth":2056,"viewportHeight":1083}
    })
}

#[cfg(test)]
mod identity_tests {
    use super::*;
    use base64::Engine;

    // go: internal/proxy/executor/grok_web_test.go::TestGrokStatsigID
    #[test]
    fn statsig_id_is_base64_randomized_error_shape() {
        let decode = |value: &str| String::from_utf8(base64::engine::general_purpose::STANDARD.decode(value).unwrap()).unwrap();
        let first = statsig_id();
        let decoded = decode(&first);
        assert!(decoded.starts_with("x1:TypeError: Cannot read properties of "));
        assert_ne!(first, statsig_id());
    }
}

pub(super) fn statsig_id() -> String {
    let message = if rand::random::<bool>() {
        let suffix: String = (0..5)
            .map(|_| char::from(b'a' + rand::random::<u8>() % 26))
            .collect();
        format!("x1:TypeError: Cannot read properties of null (reading 'children[\"{suffix}\"]')")
    } else {
        let suffix: String = (0..10)
            .map(|_| char::from(b'a' + rand::random::<u8>() % 26))
            .collect();
        format!("x1:TypeError: Cannot read properties of undefined (reading '{suffix}')")
    };
    base64::engine::general_purpose::STANDARD.encode(message)
}

