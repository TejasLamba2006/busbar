use serde_json::Value;

/// Returns deployment names owned by a pool-mode Azure connection.
pub fn get_azure_deployment_pool(data: Option<&Value>) -> Option<Vec<String>> {
    let data = data?.as_object()?;
    if data.get("deploymentMode").and_then(Value::as_str) != Some("pool") {
        return None;
    }
    Some(
        data.get("enabledModels")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect(),
    )
}

/// Reports whether the connection owns the requested fixed or pooled deployment.
pub fn azure_deployment_owns_model(data: Option<&Value>, model: &str) -> bool {
    let Some(data) = data.and_then(Value::as_object) else {
        return false;
    };
    if model.is_empty() {
        return false;
    }
    if data.get("deploymentMode").and_then(Value::as_str) == Some("pool") {
        return data
            .get("enabledModels")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::trim)
            .any(|name| name == model);
    }
    data.get("deployment").and_then(Value::as_str) == Some(model)
}
