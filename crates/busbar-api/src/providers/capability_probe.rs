//! Busbar's capability probes (`modelCapabilityProbe.js`): the request that asks a model to show a
//! capability, the check that it did, and the outcome stored as evidence.

use std::sync::LazyLock;

use serde_json::{Value, json};

pub(super) const PROBE_VERSION: i64 = 1;
pub(super) const CAPABILITIES: [&str; 5] =
    ["text", "vision", "tools", "structuredOutput", "reasoning"];

const RED_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAABAAAAAQCAIAAACQkWg2AAAAFklEQVR4nGO4I2JDEmIY1TCqYfhqAAAeBCwQ8YdREQAAAABJRU5ErkJggg==";

static UNSUPPORTED: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"(?i)(?:not supported|unsupported|does not support|invalid).{0,80}(?:image|vision|tool|function|json|schema|reasoning)|(?:image|vision|tool|function|json|schema|reasoning).{0,80}(?:not supported|unsupported|invalid)")
        .expect("unsupported regex")
});

/// What a model answered, read out of a chat completion.
#[derive(Default)]
pub(super) struct Evidence {
    pub text: String,
    pub finish_reason: String,
    pub tool_calls: Vec<Value>,
    pub reasoning: String,
    pub usage: Value,
}

impl Evidence {
    pub(super) fn read(payload: &Value) -> Self {
        let choice = &payload["choices"][0];
        let message = &choice["message"];
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        Self {
            text: text(&message["content"]),
            finish_reason: text(&choice["finish_reason"]),
            tool_calls: message["tool_calls"].as_array().cloned().unwrap_or_default(),
            reasoning: ["reasoning_content", "reasoning"]
                .iter()
                .map(|key| text(&message[*key]))
                .find(|found| !found.is_empty())
                .unwrap_or_default(),
            usage: payload["usage"].clone(),
        }
    }
}

/// The chat body (without `model`) that exercises `capability`.
pub(super) fn probe_body(capability: &str, nonce: &str) -> Value {
    let mut body = json!({"stream": false, "max_tokens": 64});
    let answer = json!({"type":"object","properties":{"answer":{"type":"string","const":"CAP_OK"}},"required":["answer"],"additionalProperties":false});
    let user = |content: Value| json!([{"role": "user", "content": content}]);
    match capability {
        "text" => body["messages"] = user(json!("Reply with exactly CAP_OK.")),
        "vision" => {
            body["messages"] = user(json!([
                {"type": "text", "text": "Reply with exactly RED if the image is red."},
                {"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{RED_PNG}")}},
            ]));
        }
        "tools" => {
            let name = format!("cap_probe_{nonce}");
            body["messages"] = user(json!("Call the provided function with answer CAP_OK."));
            body["tools"] = json!([{"type":"function","function":{"name":name,"description":"Capability probe","parameters":answer}}]);
            body["tool_choice"] = json!({"type":"function","function":{"name":name}});
        }
        "structuredOutput" => {
            body["messages"] = user(json!("Return CAP_OK in the required JSON object."));
            body["response_format"] = json!({"type":"json_schema","json_schema":{"name":format!("cap_probe_{nonce}"),"strict":true,"schema":answer}});
        }
        _ => {
            body["messages"] = user(json!("Reason briefly, then reply with exactly CAP_OK."));
            body["reasoning_effort"] = json!("low");
        }
    }
    body
}

/// Whether the answer proves the capability.
pub(super) fn verified(capability: &str, evidence: &Evidence, nonce: &str) -> bool {
    let text = evidence.text.trim();
    match capability {
        "text" => text == "CAP_OK",
        "vision" => text == "RED",
        "tools" => evidence.tool_calls.iter().any(|call| {
            let args = &call["function"]["arguments"];
            let parsed = match args.as_str() {
                Some(raw) => serde_json::from_str::<Value>(raw).unwrap_or(Value::Null),
                None => args.clone(),
            };
            call["function"]["name"].as_str() == Some(&format!("cap_probe_{nonce}"))
                && parsed["answer"] == "CAP_OK"
        }),
        "structuredOutput" => serde_json::from_str::<Value>(text)
            .is_ok_and(|v| v["answer"] == "CAP_OK" && v.as_object().is_some_and(|o| o.len() == 1)),
        "reasoning" => {
            let usage = &evidence.usage;
            let tokens = [
                &usage["completion_tokens_details"]["reasoning_tokens"],
                &usage["output_tokens_details"]["reasoning_tokens"],
                &usage["reasoning_tokens"],
            ]
            .into_iter()
            .find_map(Value::as_i64);
            !evidence.reasoning.trim().is_empty() || tokens.is_some_and(|n| n > 0)
        }
        _ => false,
    }
}

const TRANSIENT: [&str; 5] = [
    "rate_limited",
    "timeout",
    "quota",
    "auth_or_account",
    "transient_provider",
];

pub(super) fn outcome(
    classification: &str,
    status: Option<u16>,
    message: &str,
    verified: bool,
) -> &'static str {
    if verified {
        "verified"
    } else if TRANSIENT.contains(&classification) {
        "transient_failure"
    } else if matches!(status, Some(400 | 404 | 406)) && UNSUPPORTED.is_match(message) {
        "unsupported"
    } else {
        "inconclusive"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verification_accepts_only_the_exact_proof() {
        let tool = Evidence {
            tool_calls: vec![json!({"function":{"name":"cap_probe_n","arguments":"{\"answer\":\"CAP_OK\"}"}})],
            ..Evidence::default()
        };
        assert!(verified("tools", &tool, "n"));
        assert!(!verified("tools", &tool, "other"));
        let extra = Evidence { text: r#"{"answer":"CAP_OK","x":1}"#.into(), ..Evidence::default() };
        assert!(!verified("structuredOutput", &extra, "n"));
        assert_eq!(outcome("inconclusive", Some(400), "Image input is not supported", false), "unsupported");
        assert_eq!(outcome("rate_limited", Some(429), "x", false), "transient_failure");
    }
}
