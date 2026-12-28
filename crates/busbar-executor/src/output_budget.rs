use serde_json::Value;

/// Go `clampOpenCodeOutputBudget`: the floor for a body on one of the OpenCode lanes; reasoning
/// and the ceiling come from the capability table, not a model list.
pub(crate) fn clamp_open_code_output_budget(body: &mut Value, provider: &str, clean_model: &str) {
    let caps = busbar_providers::caps::get_capabilities_for_model(provider, clean_model);
    clamp_output_budget(body, caps.reasoning, caps.max_output);
}

/// Go `includeStreamUsage`: asks a streaming upstream to report token counts. A caller that
/// already set `stream_options` keeps its own value.
pub(crate) fn include_stream_usage(body: &mut Value) {
    let Some(object) = body.as_object_mut() else {
        return;
    };
    if object.get("stream_options").is_none_or(Value::is_null) {
        object.insert(
            "stream_options".into(),
            serde_json::json!({"include_usage": true}),
        );
    }
}

pub(crate) fn clamp_output_budget(body: &mut Value, reasoning: bool, ceiling: u32) {
    let Some(object) = body.as_object_mut() else {
        return;
    };
    let mut floor = if reasoning { 5120 } else { 512 };
    let ceiling = if ceiling == 0 { 131_072 } else { ceiling };
    floor = floor.min(ceiling);
    for key in ["max_tokens", "max_output_tokens", "max_completion_tokens"] {
        if let Some(budget) = object
            .get(key)
            .and_then(Value::as_f64)
            .filter(|budget| budget.is_finite())
            && budget < f64::from(floor)
        {
            object.insert(key.to_owned(), Value::from(floor));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raises_only_existing_small_budgets_and_respects_model_cap() {
        let mut body = serde_json::json!({"max_tokens": 100, "max_completion_tokens": 9000});
        clamp_output_budget(&mut body, true, 4096);
        assert_eq!(body["max_tokens"], 4096);
        assert_eq!(body["max_completion_tokens"], 9000);
        let mut absent = serde_json::json!({"messages": []});
        clamp_output_budget(&mut absent, true, 0);
        assert!(absent.get("max_tokens").is_none());
    }
}
