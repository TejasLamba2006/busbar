//! Recovery from a model that refuses one setting by name. Which settings a GPT model takes changes
//! with its version, its host and even the reasoning effort, so the refusal itself is the rule.

use serde_json::{Value, json};

/// Settings that only tune the answer. `stop` and `logprobs` are not here: a client that asked for
/// them must learn that it did not get them.
const TUNING: [&str; 5] = ["temperature", "top_p", "presence_penalty", "frequency_penalty", "logit_bias"];
const EFFORTS: [&str; 7] = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];
/// Where the Chat, Responses and Messages formats keep the effort.
const EFFORT_FIELDS: [&str; 3] = ["/reasoning_effort", "/reasoning/effort", "/output_config/effort"];

/// `body` without the setting that `error` refuses, or with the nearest effort the model takes.
/// `None` when the error is about something else.
pub(crate) fn adjusted(status: u16, error: &[u8], body: &Value) -> Option<Value> {
    if status != 400 {
        return None;
    }
    let error = String::from_utf8_lossy(error).to_ascii_lowercase();
    if !["unsupported parameter", "unsupported value", "this model accepts '"]
        .iter()
        .any(|marker| error.contains(marker))
    {
        return None;
    }
    let refused = |name: &str| error.contains(&format!("'{name}'"));
    if let Some(name) = TUNING
        .into_iter()
        .find(|name| refused(name) && body.get(name).is_some())
    {
        let mut body = body.clone();
        body.as_object_mut()?.remove(name);
        return Some(body);
    }
    let (reason, supported) = error.split_once("supported values are")?;
    let field = EFFORT_FIELDS
        .into_iter()
        .find(|field| body.pointer(field).is_some_and(Value::is_string))?;
    let asked = body.pointer(field)?.as_str()?.to_ascii_lowercase();
    if !reason.contains(&format!("'{asked}'")) {
        return None;
    }
    let position = EFFORTS.iter().position(|effort| *effort == asked)?;
    let (_, nearest) = EFFORTS
        .iter()
        .enumerate()
        .filter(|(_, effort)| **effort != asked && supported.contains(&format!("'{effort}'")))
        .min_by_key(|(at, _)| (at.abs_diff(position), std::cmp::Reverse(*at)))?;
    let mut body = body.clone();
    *body.pointer_mut(field)? = json!(nearest);
    Some(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LUNA: &str = "Supported values are: 'none', 'low', 'medium', 'high', and 'xhigh'.";
    const ASTRA: &str = "Supported values are: 'low', 'medium', 'high', 'xhigh', and 'max'.";

    fn ask(message: &str, body: Value) -> Option<Value> {
        adjusted(400, json!({"error": {"message": message}}).to_string().as_bytes(), &body)
    }

    #[test]
    fn only_the_refused_setting_is_dropped() {
        let body = json!({"temperature": 0.5, "top_p": 0.9, "stop": ["x"]});
        assert_eq!(
            ask("Unsupported value: 'temperature' does not support 0.5 with this model.", body.clone()),
            Some(json!({"top_p": 0.9, "stop": ["x"]}))
        );
        assert_eq!(
            ask("Invalid value: 0.9. This model accepts 'top_p' between 1 and 1.", body.clone()),
            Some(json!({"temperature": 0.5, "stop": ["x"]}))
        );
        assert_eq!(ask("Unsupported parameter: 'stop' is not supported with this model.", body.clone()), None);
        assert_eq!(ask("'temperature' must be a number", body.clone()), None);
        assert_eq!(adjusted(500, b"unsupported parameter: 'top_p'", &body), None);
    }

    #[test]
    fn a_refused_effort_becomes_the_nearest_one_in_every_format() {
        let named = |effort: &str, supported: &str| {
            format!("Unsupported value: 'reasoning_effort' does not support '{effort}' with this model. {supported}")
        };
        for (effort, supported, want) in [("minimal", LUNA, "low"), ("max", LUNA, "xhigh"), ("minimal", ASTRA, "low")] {
            assert_eq!(
                ask(&named(effort, supported), json!({"reasoning_effort": effort})),
                Some(json!({"reasoning_effort": want})),
                "{effort}"
            );
        }
        // Bedrock does not name the field.
        let none = format!("Unsupported value: 'none' is not supported with this model. {ASTRA}");
        assert_eq!(
            ask(&none, json!({"reasoning": {"effort": "none"}})),
            Some(json!({"reasoning": {"effort": "low"}}))
        );
        assert_eq!(
            ask(&named("max", LUNA), json!({"output_config": {"effort": "max"}})),
            Some(json!({"output_config": {"effort": "xhigh"}}))
        );
        // The refused value is not the effort this request asked for.
        assert_eq!(ask(&none, json!({"reasoning_effort": "low"})), None);
    }
}
