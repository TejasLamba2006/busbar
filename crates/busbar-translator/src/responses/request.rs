//! Responses request envelope conversion.
use super::{
    RequestTranslation, allowed_tools,
    items::{additional_tools, convert_items, normalize_input},
    missing_role::missing_role_parameter,
    namespaces::{self, Namespaces},
    tools::convert_tools,
};
use busbar_core::{Error, Result};
use serde_json::{Map, Value, json};

/// Convert Responses request JSON bytes to Chat Completions or preserve body unchanged.
pub fn responses_to_chat_request(body: &[u8]) -> Result<RequestTranslation> {
    let mut envelope: Value = serde_json::from_slice(body)?;
    let Some(object) = envelope.as_object_mut() else {
        return Ok(RequestTranslation {
            body: body.to_vec(),
            custom_tool_names: vec![],
            namespaced: Default::default(),
            converted: false,
        });
    };
    let Some(input) = object.get("input").cloned().filter(|v| !v.is_null()) else {
        return Ok(RequestTranslation {
            body: body.to_vec(),
            custom_tool_names: vec![],
            namespaced: Default::default(),
            converted: false,
        });
    };
    let Some(items) = normalize_input(&input) else {
        return Ok(RequestTranslation {
            body: body.to_vec(),
            custom_tool_names: vec![],
            namespaced: Default::default(),
            converted: false,
        });
    };
    if let Value::Array(raw_items) = &input
        && let Some(parameter) = missing_role_parameter(raw_items)
    {
        return Err(Error::bad_request(format!(
            "missing message role: Missing required parameter: '{parameter}'"
        )));
    }
    let mut tools = object
        .get("tools")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    tools.extend(additional_tools(&items));
    let namespaces = Namespaces::of(&tools);
    let (messages, mut custom_tool_names) =
        convert_items(&items, object.get("instructions"), &namespaces);
    convert_tools(object, tools, &namespaces, &mut custom_tool_names)?;
    choose_namespaced(object, &namespaces)?;
    allowed_tools::filter(object)?;
    for key in [
        "input",
        "instructions",
        "include",
        "prompt_cache_key",
        "store",
        "client_metadata",
    ] {
        object.remove(key);
    }
    if let Some(limit) = object.remove("max_output_tokens") {
        object.entry("max_tokens").or_insert(limit);
    }
    if let Some(reasoning) = object.remove("reasoning")
        && let Some(effort) = reasoning.get("effort")
    {
        object.insert("reasoning_effort".into(), effort.clone());
    }
    object.insert("messages".into(), Value::Array(messages));
    Ok(RequestTranslation {
        body: serde_json::to_vec(&envelope)?,
        custom_tool_names,
        namespaced: namespaces.into_wire_names(),
        converted: true,
    })
}

/// A choice naming a namespaced tool names it as it was sent.
fn choose_namespaced(object: &mut Map<String, Value>, namespaces: &Namespaces) -> Result<()> {
    let Some(choice) = object
        .get("tool_choice")
        .filter(|choice| matches!(choice["type"].as_str(), Some("function" | "custom")))
    else {
        return Ok(());
    };
    let Some(namespace) = namespaces::namespace_of(choice, "namespace") else {
        return Ok(());
    };
    let name = namespaces
        .wire(&namespace, namespaces::bare_name(choice))
        .ok_or_else(|| Error::bad_request("invalid tool choice"))?;
    let chosen = json!({"type":"function","function":{"name":name}});
    object.insert("tool_choice".into(), chosen);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_instructions_tokens_reasoning_and_response_only_fields() {
        let converted = responses_to_chat_request(br#"{"input":"hi","instructions":"be terse","include":["reasoning.encrypted_content"],"store":false,"prompt_cache_key":"abc","client_metadata":{"a":1},"max_output_tokens":512,"reasoning":{"effort":"high","summary":"auto"}}"#).unwrap();
        let body: Value = serde_json::from_slice(&converted.body).unwrap();
        assert_eq!(
            body["messages"][0],
            json!({"role":"system","content":"be terse"})
        );
        assert_eq!(body["max_tokens"], 512);
        assert_eq!(body["reasoning_effort"], "high");
        for key in [
            "input",
            "instructions",
            "include",
            "store",
            "prompt_cache_key",
            "client_metadata",
            "max_output_tokens",
            "reasoning",
        ] {
            assert!(body.get(key).is_none(), "Responses field {key} leaked");
        }

        let converted =
            responses_to_chat_request(br#"{"input":"hi","max_output_tokens":512,"max_tokens":64}"#)
                .unwrap();
        let body: Value = serde_json::from_slice(&converted.body).unwrap();
        assert_eq!(body["max_tokens"], 64);
    }

    #[test]
    fn merges_body_and_input_tools_and_preserves_tool_choice() {
        let converted = responses_to_chat_request(br#"{"input":[{"type":"additional_tools","tools":[{"type":"function","name":"from_input","parameters":{"type":"object"}}]},{"type":"message","role":"user","content":"hi"}],"tools":[{"type":"function","name":"from_body","parameters":{"type":"object"}}],"tool_choice":{"type":"function","name":"from_body"}}"#).unwrap();
        let body: Value = serde_json::from_slice(&converted.body).unwrap();
        assert_eq!(body["tools"].as_array().unwrap().len(), 2);
        assert_eq!(body["tools"][0]["function"]["name"], "from_body");
        assert_eq!(body["tools"][1]["function"]["name"], "from_input");
        assert_eq!(
            body["tool_choice"],
            json!({"type":"function","name":"from_body"})
        );
        assert!(body.get("input").is_none());

        let no_tools = responses_to_chat_request(br#"{"input":"hi"}"#).unwrap();
        let body: Value = serde_json::from_slice(&no_tools.body).unwrap();
        assert!(body.get("tools").is_none());
    }

    #[test]
    fn converts_custom_tool_declaration_and_call_metadata() {
        let converted = responses_to_chat_request(br#"{"input":[{"type":"custom_tool_call","call_id":"c1","name":"exec","input":"ls -la"}],"tools":[{"type":"custom","name":"exec","description":"run a program","format":{"syntax":"js","definition":"// js"}}]}"#).unwrap();
        let body: Value = serde_json::from_slice(&converted.body).unwrap();
        assert_eq!(converted.custom_tool_names, ["exec"]);
        let function = &body["tools"][0]["function"];
        assert_eq!(function["name"], "exec");
        assert!(function.get("type").is_none());
        assert_eq!(function["description"], "run a program\n\njs\n// js");
        assert!(function["parameters"]["properties"].get("input").is_some());
        assert_eq!(
            body["messages"][0]["tool_calls"][0]["function"]["arguments"],
            r#"{"input":"ls -la"}"#
        );
        assert!(body.get("_customToolNames").is_none());
    }

    #[test]
    fn allowed_tool_modes_filter_exact_declarations_or_fail_closed() {
        let tools = r#"[{"type":"function","name":"get_weather","parameters":{"type":"object"}},{"type":"function","name":"delete_db","parameters":{"type":"object"}},{"type":"custom","name":"exec","description":"Run shell"},{"type":"namespace","name":"mcp__node_repl","tools":[{"type":"function","name":"js","parameters":{"type":"object"}}]},{"type":"web_search"}]"#;
        for (choice, expected) in [
            (
                r#"{"type":"allowed_tools","mode":"required","tools":[{"type":"function","name":"get_weather"}]}"#,
                "required",
            ),
            (
                r#"{"type":"allowed_tools","mode":"auto","tools":[{"type":"function","name":"get_weather"}]}"#,
                "auto",
            ),
            (
                r#"{"type":"allowed_tools","tools":[{"type":"function","name":"get_weather"}]}"#,
                "auto",
            ),
            (
                r#"{"type":"allowed_tools","mode":"any","tools":[{"type":"function","name":"get_weather"}]}"#,
                "required",
            ),
            (
                r#"{"type":"allowed_tools","mode":"none","tools":[{"type":"function","name":"get_weather"}]}"#,
                "none",
            ),
            (
                r#"{"type":"allowed_tools","allowed_tools":{"mode":"required","tools":[{"type":"function","function":{"name":"get_weather"}}]}}"#,
                "required",
            ),
            (
                r#"{"type":"allowed_tools","mode":"auto","tools":[{"type":"custom","name":"exec"}]}"#,
                "auto",
            ),
        ] {
            let request = format!(r#"{{"input":"hi","tools":{tools},"tool_choice":{choice}}}"#);
            let converted = responses_to_chat_request(request.as_bytes()).unwrap();
            let body: Value = serde_json::from_slice(&converted.body).unwrap();
            assert_eq!(body["tool_choice"], expected, "{choice}");
            assert_eq!(body["tools"].as_array().unwrap().len(), 1, "{choice}");
        }

        for choice in [
            r#"{"type":"allowed_tools","mode":"auto","tools":[{"type":"web_search_preview_2025_03_11"}]}"#,
            r#"{"type":"allowed_tools","tools":[]}"#,
            r#"{"type":"allowed_tools","mode":"auto","tools":[{"type":"function","name":"missing_tool"}]}"#,
            r#"{"type":"allowed_tools","mode":"required","tools":[{"type":"web_search"}]}"#,
            r#"{"type":"allowed_tools","mode":"bogus","tools":[{"type":"function","name":"get_weather"}]}"#,
            r#"{"type":"allowed_tools","mode":"auto","tools":[{"type":"namespace","name":"mcp__node_repl"}]}"#,
            r#"{"type":"allowed_tools","mode":"auto","tools":[{"type":"namespace","namespace":"mcp__node_repl"}]}"#,
            r#"{"type":"allowed_tools","mode":"auto","tools":[{"type":"function","name":"js","namespace":"mcp__node_repl"}]}"#,
            r#"{"type":"allowed_tools","mode":"auto","tools":[{"type":"function","name":"js","namespace_name":"mcp__node_repl"}]}"#,
            r#"{"type":"allowed_tools","mode":"auto","tools":[{"type":"function","name":"js","namespace":""}]}"#,
            r#"{"type":"allowed_tools","mode":"auto","tools":[{"type":"function","name":"js","namespace":"   "}]}"#,
            r#"{"type":"allowed_tools","mode":"auto","tools":[{"type":"function","name":"js","namespace":123}]}"#,
            r#"{"type":"allowed_tools","mode":"auto","tools":[{"type":"function","function":{"name":"js","namespace":"mcp__node_repl"}}]}"#,
            r#"{"type":"allowed_tools","mode":"auto","tools":[{"type":"custom","custom":{"name":"exec","namespace_name":"mcp__node_repl"}}]}"#,
        ] {
            let request = format!(r#"{{"input":"hi","tools":{tools},"tool_choice":{choice}}}"#);
            assert!(
                responses_to_chat_request(request.as_bytes()).is_err(),
                "must fail closed: {choice}"
            );
        }
        let absent =
            responses_to_chat_request(format!(r#"{{"input":"hi","tools":{tools}}}"#).as_bytes())
                .unwrap();
        let body: Value = serde_json::from_slice(&absent.body).unwrap();
        assert!(body.get("tool_choice").is_none());
        assert_eq!(body["tools"].as_array().unwrap().len(), 4);
    }
}
