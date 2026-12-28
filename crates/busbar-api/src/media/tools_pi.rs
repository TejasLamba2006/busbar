use axum::{Json, Router, extract::State, http::StatusCode, response::IntoResponse, routing::get};
use serde_json::{Map, Value, json};
use std::{fs, path::PathBuf};
use tempfile::NamedTempFile;

use crate::ApiState;
const PROVIDER: &str = "busbar";
/// The key the 9Router builds wrote: still read, replaced on apply, removed on reset.
const OLD_PROVIDER: &str = "9router";
fn is_placeholder(key: &str) -> bool {
    matches!(key, "sk_busbar" | "sk_9router")
}
fn home() -> PathBuf {
    use crate::media::clientconfig::env;
    env::var("HOME")
        .or_else(|| env::var("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}
fn paths() -> [PathBuf; 2] {
    [
        home().join(".pi/agent/models.json"),
        home().join(".pi/models.json"),
    ]
}
fn choose_path() -> PathBuf {
    let paths = paths();
    paths
        .iter()
        .find(|path| path.is_file())
        .cloned()
        .unwrap_or_else(|| paths[0].clone())
}
fn read_config() -> Option<Map<String, Value>> {
    for path in paths() {
        if let Ok(bytes) = fs::read(path)
            && let Ok(Value::Object(config)) = serde_json::from_slice(&bytes)
        {
            return Some(config);
        }
    }
    None
}
fn installed() -> bool {
    crate::media::clientconfig::env::var("PATH")
        .is_some_and(|path| std::env::split_paths(&path)
            .any(|dir| busbar_core::platform::executable_in(&dir, "pi").is_some()))
        || paths().iter().any(|path| path.is_file())
}
fn has_gateway(config: &Map<String, Value>) -> bool {
    let Some(providers) = config.get("providers").and_then(Value::as_object) else {
        return false;
    };
    [PROVIDER, OLD_PROVIDER]
        .iter()
        .filter_map(|name| providers.get(*name)?.get("baseUrl")?.as_str())
        .any(|url| !url.trim().is_empty())
        || providers.values().any(|provider| {
            provider
                .get("baseUrl")
                .and_then(Value::as_str)
                .is_some_and(|url| url.contains("20128") || url.contains("20130"))
        })
}
fn error(status: StatusCode, message: &str) -> axum::response::Response {
    (status, Json(json!({"error": message}))).into_response()
}
fn atomic(path: &PathBuf, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("missing parent"))?;
    fs::create_dir_all(parent)?;
    let perms = fs::metadata(path).ok().map(|meta| meta.permissions());
    let mut file = NamedTempFile::new_in(parent)?;
    use std::io::Write;
    file.write_all(bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file().set_permissions(fs::Permissions::from_mode(
            perms.map(|p| p.mode() & 0o777).unwrap_or(0o644),
        ))?;
    }
    #[cfg(not(unix))]
    let _ = perms;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

pub(super) fn routes() -> Router<crate::ApiState> {
    Router::new().route(
        "/api/cli-tools/pi-settings",
        get(get_settings)
            .post(post_settings)
            .delete(delete_settings),
    )
}
async fn get_settings() -> axum::response::Response {
    if !installed() {
        return Json(
            json!({"installed": false, "config": null, "message": "Pi CLI is not installed"}),
        )
        .into_response();
    }
    let config = read_config();
    Json(json!({"installed": true, "config": config, "hasBusbar": config.as_ref().is_some_and(has_gateway), "configPath": choose_path()})).into_response()
}
async fn post_settings(
    State(state): State<ApiState>,
    body: Result<Json<Value>, axum::extract::rejection::JsonRejection>,
) -> axum::response::Response {
    let Ok(Json(request)) = body else {
        return error(StatusCode::BAD_REQUEST, "Invalid JSON body");
    };
    let base = request
        .get("baseUrl")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if base.is_empty() {
        return error(StatusCode::BAD_REQUEST, "baseUrl is required");
    }
    let url = if base.ends_with("/v1") {
        base.to_owned()
    } else {
        format!("{base}/v1")
    };
    let mut config = read_config().unwrap_or_default();
    let providers = config.entry("providers").or_insert_with(|| json!({}));
    if !providers.is_object() {
        *providers = json!({});
    }
    let providers = providers.as_object_mut().expect("object inserted");
    let old = providers.remove(OLD_PROVIDER);
    let previous = providers
        .get(PROVIDER)
        .or(old.as_ref())
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let caller = request
        .get("apiKey")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let stored = previous
        .get("apiKey")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let key = if !caller.is_empty() && !is_placeholder(caller) {
        caller.to_owned()
    } else if !stored.is_empty() && !is_placeholder(stored) {
        stored.to_owned()
    } else {
        state
            .repo
            .get_api_keys()
            .ok()
            .and_then(|keys| {
                keys.into_iter()
                    .find(|key| key.is_active == 1)
                    .map(|key| key.key.trim().to_owned())
            })
            .unwrap_or_default()
    };
    let mut provider = previous;
    provider.insert("baseUrl".into(), json!(url));
    provider.insert("apiKey".into(), json!(key));
    if !provider
        .get("api")
        .and_then(Value::as_str)
        .is_some_and(|api| !api.trim().is_empty())
    {
        provider.insert("api".into(), json!("openai-completions"));
    }
    provider.insert(
        "models".into(),
        json!(normalize_models(
            &request,
            &provider.get("models").cloned().unwrap_or(Value::Null)
        )),
    );
    providers.insert(PROVIDER.into(), Value::Object(provider));
    let path = choose_path();
    let mut bytes = match serde_json::to_vec_pretty(&Value::Object(config)) {
        Ok(bytes) => bytes,
        Err(_) => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to update pi settings",
            );
        }
    };
    if !bytes.ends_with(b"\n") {
        bytes.push(b'\n');
    }
    if atomic(&path, &bytes).is_err() {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to update pi settings",
        );
    }
    Json(json!({"success": true, "message": "Pi settings applied! Use /model in Pi to select the Busbar model.", "configPath": path})).into_response()
}
fn normalize_models(request: &Value, previous: &Value) -> Vec<Value> {
    let default_id = "provider/model-id";
    let old = previous
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let id = item
                .as_str()
                .or_else(|| item.get("id").and_then(Value::as_str))?
                .trim();
            (!id.is_empty()).then(|| {
                (
                    id.to_owned(),
                    item.as_object()
                        .cloned()
                        .unwrap_or_else(|| Map::from_iter([("id".into(), json!(id))])),
                )
            })
        })
        .collect::<std::collections::HashMap<_, _>>();
    let mut requested = request
        .get("models")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if requested.is_empty() {
        requested.push(json!(
            request
                .get("model")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(default_id)
        ));
    }

    requested.into_iter().filter_map(|entry| {
        let mut incoming = match entry { Value::String(id) if !id.trim().is_empty() => Map::from_iter([("id".into(), json!(id.trim()))]), Value::Object(map) => map, _ => return None };
        let id = incoming.get("id").and_then(Value::as_str).filter(|id| !id.trim().is_empty()).unwrap_or(default_id).to_owned();
        let old_model = old.get(&id).cloned().unwrap_or_default();
        let incoming_model = incoming.clone();
        let mut merged = old_model.clone();
        merged.append(&mut incoming);
        let name = incoming_name(&incoming_model, &old, &id);
        let mut entry = json!({"id": id, "name": name,
            "contextWindow": cap(merged.get("contextWindow"), old_model.get("contextWindow"), 200000, 2_000_000),
            "maxTokens": cap(merged.get("maxTokens"), old_model.get("maxTokens"), 64000, 200000)});
        if let Some(input) = sanitize_input(merged.get("input")) { entry["input"] = input; }
        if let Some(reasoning) = merged.get("reasoning").and_then(Value::as_bool)
            && reasoning { entry["reasoning"] = json!(true); }
        if entry.get("reasoning").and_then(Value::as_bool) == Some(true)
            && let Some(levels) = merged.get("thinkingLevelMap").and_then(Value::as_object) {
                let allowed = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];
                let map = levels.iter().filter(|(key, value)| allowed.contains(&key.as_str()) && (value.is_string() || value.is_null())).map(|(k,v)| (k.clone(),v.clone())).collect::<Map<_,_>>();
                if !map.is_empty() { entry["thinkingLevelMap"] = Value::Object(map); }
            }
        Some(entry)
    }).collect()
}
fn incoming_name(
    merged: &Map<String, Value>,
    old: &std::collections::HashMap<String, Map<String, Value>>,
    id: &str,
) -> String {
    let incoming_name = merged
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty() && *name != id);
    incoming_name
        .or_else(|| {
            old.get(id)
                .and_then(|previous| previous.get("name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
        })
        .unwrap_or(id)
        .to_owned()
}

fn cap(primary: Option<&Value>, secondary: Option<&Value>, fallback: i64, max: i64) -> i64 {
    [primary, secondary]
        .into_iter()
        .flatten()
        .filter_map(|value| {
            value
                .as_i64()
                .or_else(|| value.as_f64().map(|number| number as i64))
        })
        .find(|n| *n > 0 && *n <= max)
        .unwrap_or(fallback)
}
fn sanitize_input(input: Option<&Value>) -> Option<Value> {
    let values = input?.as_array()?;
    let mut seen = std::collections::HashSet::new();
    let clean = values
        .iter()
        .filter_map(Value::as_str)
        .filter(|value| matches!(*value, "text" | "image") && seen.insert(*value))
        .collect::<Vec<_>>();
    (!clean.is_empty()).then(|| json!(clean))
}

async fn delete_settings() -> axum::response::Response {
    let path = choose_path();
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Json(json!({"success": true, "message": "No config file to reset"}))
                .into_response();
        }
        Err(_) => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to reset pi settings",
            );
        }
    };
    let Ok(mut config) = serde_json::from_slice::<Map<String, Value>>(&bytes) else {
        return Json(json!({"success": true, "message": "Busbar removed from Pi"}))
            .into_response();
    };
    if let Some(providers) = config.get_mut("providers").and_then(Value::as_object_mut) {
        providers.remove(PROVIDER);
        providers.remove(OLD_PROVIDER);
        if providers.is_empty() {
            config.remove("providers");
        }
        let mut output = match serde_json::to_vec_pretty(&Value::Object(config)) {
            Ok(value) => value,
            Err(_) => {
                return error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Failed to reset pi settings",
                );
            }
        };
        if !output.ends_with(b"\n") {
            output.push(b'\n');
        }
        if atomic(&path, &output).is_err() {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to reset pi settings",
            );
        }
    }
    Json(json!({"success": true, "message": "Busbar removed from Pi"})).into_response()
}
#[cfg(test)]
#[path = "tools_pi_test.rs"]
mod ports;
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_normalization_keeps_saved_name_and_caps() {
        let previous = json!([{"id":"m1","name":"Hand set","contextWindow":300000,"maxTokens":20000,"reasoning":true}]);
        let incoming = json!({"models":[{"id":"m1","name":"m1","contextWindow":0,"maxTokens":25000,"reasoning":false}]});
        let models = normalize_models(&incoming, &previous);
        assert_eq!(models[0]["name"], "Hand set");
        assert_eq!(models[0]["contextWindow"], 300000);
        assert_eq!(models[0]["maxTokens"], 25000);
        assert!(models[0].get("reasoning").is_none());
    }

    #[test]
    fn model_inputs_dedupe_and_default_idless_models() {
        let incoming =
            json!({"models":[{"id":"","name":"Default","input":["text","image","text","audio"]}]});
        let models = normalize_models(&incoming, &Value::Null);
        assert_eq!(models[0]["id"], "provider/model-id");
        assert_eq!(models[0]["name"], "Default");
        assert_eq!(models[0]["input"], json!(["text", "image"]));
    }
}
