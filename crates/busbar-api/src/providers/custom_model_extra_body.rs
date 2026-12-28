//! Go `dashboard/models_extra_body.go`: validates the optional `extraBody` of one custom-model save.

use serde::Deserialize;
use serde_json::{Map, Value, value::RawValue};

#[derive(Deserialize)]
struct Envelope<'a> {
    #[serde(borrow, default, rename = "extraBody")]
    extra_body: Option<&'a RawValue>,
    #[serde(borrow, default)]
    value: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Inner<'a> {
    #[serde(borrow, default, rename = "extraBody")]
    extra_body: Option<&'a RawValue>,
}

/// The extraBody bytes exactly as the client sent them, from `value` (object or JSON string) or
/// from the top level, so a duplicate key is still seen by the parser.
fn raw_extra_body(body: &[u8]) -> String {
    let Ok(envelope) = serde_json::from_slice::<Envelope>(body) else {
        return String::new();
    };
    let mut inner = envelope.value.map(|raw| raw.get().to_owned());
    if let Some(Ok(text)) = inner.as_deref().map(serde_json::from_str::<String>) {
        inner = Some(text);
    }
    if let Some(text) = inner.as_deref()
        && text.trim_start().starts_with('{')
        && let Ok(row) = serde_json::from_str::<Inner>(text)
    {
        return row.extra_body.map(|raw| raw.get().to_owned()).unwrap_or_default();
    }
    envelope.extra_body.map(|raw| raw.get().to_owned()).unwrap_or_default()
}

/// The object the save will store. A string `value` holding an object with an `extraBody` is
/// re-pointed at its parsed form so a cleared field is dropped from it too.
fn custom_model_row(data: &mut Map<String, Value>) -> Option<&mut Map<String, Value>> {
    if !data.contains_key("value") {
        return Some(data);
    }
    if let Some(Value::String(text)) = data.get("value") {
        let Ok(Value::Object(row)) = serde_json::from_str::<Value>(text) else {
            return None;
        };
        if !row.contains_key("extraBody") {
            return None;
        }
        data.insert("value".into(), Value::Object(row));
    }
    match data.get_mut("value") {
        Some(Value::Object(row)) => Some(row),
        _ => None,
    }
}

/// Go `validateCustomModelExtraBody`. A null or empty `extraBody` clears the field; a valid one is
/// stored as sent. The error text is what the dashboard shows.
pub(super) fn validate(body: &[u8], data: &mut Map<String, Value>, key: &str) -> Result<(), String> {
    let Some(row) = custom_model_row(data) else {
        return Ok(());
    };
    match row.get("extraBody") {
        None => return Ok(()),
        Some(Value::Null) => {
            row.remove("extraBody");
            return Ok(());
        }
        Some(Value::String(text)) if text.is_empty() => {
            row.remove("extraBody");
            return Ok(());
        }
        Some(_) => {}
    }
    let provider = row
        .get("providerAlias")
        .and_then(Value::as_str)
        .filter(|alias| !alias.is_empty())
        .or_else(|| key.split_once('|').map(|(alias, _)| alias))
        .unwrap_or_default();
    if !busbar_db::repo::extra_body_provider_allowed(provider) {
        return Err("extraBody is only supported for openrouter custom models".into());
    }
    match busbar_db::repo::parse_extra_body(raw_extra_body(body).as_bytes()) {
        Ok(parsed) => {
            row.insert("extraBody".into(), Value::Object(parsed));
            Ok(())
        }
        Err(busbar_db::Error::BadRequest(message)) => Err(message),
        Err(error) => Err(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::admin::test_support::{call, test_state};
    use axum::http::StatusCode;
    use serde_json::json;

    async fn save(state: &crate::ApiState, body: serde_json::Value) -> (StatusCode, serde_json::Value) {
        call(state, "POST", "/api/models/custom", Some(&body.to_string())).await
    }

    // Go `HandleSaveCustomModel`: a bad extraBody is refused with INVALID_EXTRA_BODY and nothing is stored.
    #[tokio::test]
    async fn save_custom_model_refuses_invalid_extra_body() {
        let (_file, state) = test_state();
        state.repo.update_settings_raw(json!({"requireLogin": false}).as_object().unwrap()).unwrap();
        let (status, body) = save(&state, json!({"providerAlias":"openrouter","id":"vendor/m","extraBody":{"provider":{"order":["x"]}}})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["code"], "INVALID_EXTRA_BODY");
        let (status, body) = save(&state, json!({"providerAlias":"openai","id":"m","extraBody":{"top_k":4}})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"], "extraBody is only supported for openrouter custom models");
        assert!(state.repo.get_kv_scope("customModels").unwrap().is_empty());
        let (status, body) = save(&state, json!({"providerAlias":"openrouter","id":"vendor/m","extraBody":{"top_k":4}})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, body) = save(&state, json!({"providerAlias":"openai","id":"m","extraBody":null})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
}
