use serde_json::{Map, Value};

pub(super) fn normalize_nav(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let hidden = object.get("hidden")?.as_array()?;
    fn ids(values: &[Value], hide_settings: bool, limit: usize) -> Vec<String> {
        let mut output = Vec::new();
        for value in values {
            let Some(text) = value.as_str() else { continue };
            let id = text.trim().to_ascii_lowercase();
            if id.is_empty()
                || id.len() > 32
                || !id
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
                || (hide_settings && id == "settings")
                || output.contains(&id)
            {
                continue;
            }
            output.push(id);
            if output.len() == limit {
                break;
            }
        }
        output
    }
    let mut output = Map::new();
    output.insert("hidden".into(), serde_json::json!(ids(hidden, true, 32)));
    if let Some(order) = object.get("order") {
        output.insert(
            "order".into(),
            serde_json::json!(ids(order.as_array()?, false, 64)),
        );
    }
    Some(Value::Object(output))
}

const TEXT_KEYS: [(&str, usize); 4] = [
    ("appName", 60),
    ("appDescription", 200),
    ("appTagline", 80),
    ("trayAppName", 60),
];
const URL_KEYS: [&str; 3] = ["appLogoUrl", "loginLogo", "trayIcon"];
const URL_MAX_BYTES: usize = 500;

/// Trimmed text capped at `max` runes; `None` when the payload is not a string.
pub(super) fn normalize_text(value: &Value, max: usize) -> Option<String> {
    let text = value.as_str()?.trim();
    Some(text.chars().take(max).collect())
}

/// An https URL or a local absolute path, `Some("")` clears; `None` is unusable.
pub(super) fn normalize_logo_url(value: &Value, max_bytes: usize) -> Option<String> {
    let text = value.as_str()?.trim();
    if text.len() > max_bytes {
        return None;
    }
    if text.is_empty() {
        return Some(String::new());
    }
    let local = text.starts_with('/') && !text.starts_with("//");
    let https = !local && url::Url::parse(text).is_ok_and(|parsed| parsed.scheme() == "https");
    (local || https).then(|| text.to_owned())
}

fn normalize_whitelabel_value(key: &str, value: &Value) -> Option<String> {
    match TEXT_KEYS.iter().find(|(name, _)| *name == key) {
        Some((_, max)) => normalize_text(value, *max),
        None => normalize_logo_url(value, URL_MAX_BYTES),
    }
}

/// Write path: an unusable value becomes an explicit null, because the settings
/// merge would otherwise keep showing the branding the operator tried to clear.
pub(super) fn apply_whitelabel_update(updates: &mut Map<String, Value>) {
    let keys = TEXT_KEYS.iter().map(|(key, _)| *key).chain(URL_KEYS);
    for key in keys {
        if let Some(value) = updates.get_mut(key) {
            *value = normalize_whitelabel_value(key, value).map_or(Value::Null, Value::String);
        }
    }
}

/// Read path: drop stored values that normalise to nothing.
pub(super) fn sanitize_whitelabel(settings: &mut Map<String, Value>) {
    let keys = TEXT_KEYS.iter().map(|(key, _)| *key).chain(URL_KEYS);
    for key in keys {
        let Some(value) = settings.get(key) else {
            continue;
        };
        match normalize_whitelabel_value(key, value).filter(|text| !text.is_empty()) {
            Some(text) => settings.insert(key.into(), Value::String(text)),
            None => settings.remove(key),
        };
    }
}
