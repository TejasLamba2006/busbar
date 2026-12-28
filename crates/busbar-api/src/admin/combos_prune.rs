//! Go `dashboard/combos_prune.go` and `models_disabled.go` helpers: strip deleted models and
//! providers out of every combo, best effort (the delete itself already succeeded).

use crate::ApiState;
use serde_json::Value;
use std::collections::HashSet;

/// Exact spellings that name `provider` inside combo entries (`<key>/<model>`), without
/// crossing into unrelated providers.
fn provider_identity_keys(state: &ApiState, provider: &str) -> HashSet<String> {
    let mut keys = HashSet::new();
    if provider.is_empty() {
        return keys;
    }
    keys.insert(provider.to_owned());
    let mut is_custom_node = false;
    if let Ok(prefixes) = state.repo.get_provider_node_prefix_map() {
        for (node, prefix) in &prefixes {
            if node == provider && !prefix.is_empty() {
                keys.insert(prefix.clone());
                is_custom_node = true;
            }
            if prefix == provider {
                keys.insert(node.clone());
                is_custom_node = true;
            }
        }
    }
    if !is_custom_node {
        let canon = busbar_providers::registry::resolve_alias(provider);
        if !canon.is_empty() {
            keys.insert(canon.to_owned());
            keys.insert(busbar_providers::registry::provider_alias(canon).to_owned());
        }
    }
    keys
}

fn prune(state: &ApiState, provider: &str, what: &str, drop: impl Fn(&str) -> bool) {
    // Our own pruning is not a user edit of a default combo.
    let untouched = super::default_combos::untouched_defaults(state);
    match state.repo.prune_combo_models(drop) {
        Ok(0) => {}
        Ok(combos) => tracing::info!(provider, combos, "pruned deleted {what} from combos"),
        Err(error) => tracing::warn!(provider, %error, "prune deleted {what} failed"),
    }
    super::default_combos::rebaseline(state, &untouched);
    super::default_combos::refresh_best_effort(state);
}

/// Go `pruneDeletedModelsFromCombosBestEffort`.
pub(crate) fn prune_deleted_models(state: &ApiState, provider: &str, model_ids: &[String]) {
    if provider.is_empty() || model_ids.is_empty() {
        return;
    }
    let keys = provider_identity_keys(state, provider);
    let mut models = HashSet::new();
    for id in model_ids {
        let id = id.trim();
        if id.is_empty() {
            continue;
        }
        models.insert(id.to_owned());
        for key in &keys {
            if let Some(rest) = id
                .strip_prefix(key.as_str())
                .and_then(|rest| rest.strip_prefix('/'))
                .filter(|rest| !rest.is_empty())
            {
                models.insert(rest.to_owned());
            }
        }
    }
    if models.is_empty() {
        return;
    }
    prune(state, provider, "models", |entry| {
        entry
            .split_once('/')
            .is_some_and(|(p, m)| keys.contains(p) && models.contains(m))
    });
}

/// Go `isKeylessProvider`: runs without connection rows, so it is never pruned.
fn is_keyless(provider: &str) -> bool {
    let config = busbar_providers::registry::get(provider)
        .or_else(|| busbar_providers::registry::get(busbar_providers::registry::resolve_alias(provider)));
    config.is_some_and(|c| c.no_auth || c.default_api_key.is_some_and(|key| !key.is_empty()))
}

/// Go `pruneDeletedProviderFromCombosBestEffort`: the last connection of `provider` is gone.
pub(crate) fn prune_deleted_provider(state: &ApiState, provider: &str) {
    if provider.is_empty() || is_keyless(provider) {
        return;
    }
    let keys = provider_identity_keys(state, provider);
    prune(state, provider, "provider", |entry| {
        entry.split_once('/').is_some_and(|(p, _)| keys.contains(p))
    });
}

/// Go `extractModelInfoFromCustomRow`: provider alias and model id of one `customModels` row.
pub(crate) fn custom_row_info(key: &str, value: &str) -> (String, String) {
    let mut parts = key.split('|');
    if let (Some(provider), Some(model)) = (parts.next(), parts.next()) {
        return (provider.to_owned(), model.to_owned());
    }
    if let Ok(row) = serde_json::from_str::<Value>(value)
        && let Some(object) = row.as_object()
    {
        let field = |name: &str| object.get(name).and_then(Value::as_str).unwrap_or_default().to_owned();
        return (field("providerAlias"), field("id"));
    }
    (String::new(), key.to_owned())
}

/// Go `appendDisabledModels`: models of a deleted row stop being advertised.
pub(crate) fn append_disabled_models(state: &ApiState, provider: &str, model_ids: &[String]) {
    if provider.is_empty() || model_ids.is_empty() {
        return;
    }
    let mut existing: Vec<String> = state
        .repo
        .get_kv("disabledModels", provider)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    let before = existing.len();
    for id in model_ids {
        let id = id.trim();
        if !id.is_empty() && !existing.iter().any(|seen| seen == id) {
            existing.push(id.to_owned());
        }
    }
    if existing.len() != before {
        let _ = state
            .repo
            .set_kv("disabledModels", provider, &serde_json::json!(existing).to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{call, test_state};
    use axum::http::StatusCode;
    use serde_json::json;

    async fn combo_models(state: &crate::ApiState, id: &str) -> serde_json::Value {
        let (_, list) = call(state, "GET", "/api/combos", None).await;
        // Go `Combo.Models` is a JSON-encoded string on the wire.
        let row = list.as_array().unwrap().iter().find(|row| row["id"] == id).unwrap();
        serde_json::from_str(row["models"].as_str().unwrap()).unwrap()
    }

    async fn combo(state: &crate::ApiState, models: serde_json::Value) -> String {
        let body = json!({"name":"mix","models":models,"strategy":"fallback"});
        let (status, created) = call(state, "POST", "/api/combos", Some(&body.to_string())).await;
        assert_eq!(status, StatusCode::OK, "{created}");
        created["id"].as_str().unwrap().to_owned()
    }

    // Go `HandleDeleteConnection`: the last connection of a provider takes its combo members along.
    #[tokio::test]
    async fn deleting_last_connection_prunes_provider_from_combos() {
        let (_file, state) = test_state();
        state.repo.update_settings_raw(json!({"requireLogin": false}).as_object().unwrap()).unwrap();
        let create = json!({"id":"conn-1","provider":"openai","authType":"apikey","name":"a","apiKey":"sk-1"});
        let (status, body) = call(&state, "POST", "/api/connections", Some(&create.to_string())).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let id = combo(&state, json!(["openai/gpt-4o", "cc/claude-x"])).await;
        let (status, body) = call(&state, "DELETE", "/api/connections/conn-1", None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(combo_models(&state, &id).await, json!(["cc/claude-x"]));
    }

    // Go `HandleDeleteCustomModel`: the deleted model leaves combos and is marked disabled.
    #[tokio::test]
    async fn deleting_custom_model_prunes_combos_and_disables_it() {
        let (_file, state) = test_state();
        state.repo.update_settings_raw(json!({"requireLogin": false}).as_object().unwrap()).unwrap();
        let model = json!({"providerAlias":"cc","id":"mine","type":"llm","name":"Mine"});
        let (status, body) = call(&state, "POST", "/api/models/custom", Some(&model.to_string())).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let id = combo(&state, json!(["cc/mine", "cc/other"])).await;
        let (status, body) = call(&state, "DELETE", "/api/models/custom/cc%7Cmine%7Cllm", None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(combo_models(&state, &id).await, json!(["cc/other"]));
        assert_eq!(state.repo.get_kv("disabledModels", "cc").unwrap(), r#"["mine"]"#);
    }

    // Go `HandleDeleteProviderModels`: every imported model of the node leaves the combos.
    #[tokio::test]
    async fn deleting_provider_models_prunes_combos() {
        let (_file, state) = test_state();
        state.repo.update_settings_raw(json!({"requireLogin": false}).as_object().unwrap()).unwrap();
        let model = json!({"providerAlias":"cc","id":"mine","type":"llm","name":"Mine"});
        call(&state, "POST", "/api/models/custom", Some(&model.to_string())).await;
        let id = combo(&state, json!(["cc/mine", "cc/other"])).await;
        let (status, body) = call(&state, "DELETE", "/api/providers/cc/models", None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(combo_models(&state, &id).await, json!(["cc/other"]));
    }
}
