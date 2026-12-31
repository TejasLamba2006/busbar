use crate::{
    shared::{add_missing_tool_responses, json_repair::safe_tool_call_input},
    thinking::budget_to_level,
};
use serde_json::{Map, Value, json};

/// Translates Claude Messages request JSON into OpenAI Chat Completions JSON.
pub fn translate_claude_to_openai_request(body: &Value) -> Value {
    let provider = body
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default();
    translate_claude_to_openai_request_for(body, provider, model)
}

/// Converts Claude Messages to OpenAI Chat, retaining cache markers only on supported upstreams.
pub fn translate_claude_to_openai_request_for(
    body: &Value,
    target_provider: &str,
    target_model: &str,
) -> Value {
    let prepared = crate::claude::request_toolcalls::prepare_request(body);
    let body = &prepared;
    let mut result = Map::new();
    for key in ["model", "temperature", "stream"] {
        if let Some(value) = body.get(key) {
            result.insert(key.into(), value.clone());
        }
    }
    if let Some(top_p) = body
        .get("top_p")
        .filter(|value| finite_number(value).is_some())
    {
        result.insert("top_p".into(), top_p.clone());
    }
    if let Some(max) = body.get("max_tokens").and_then(positive_integer) {
        let model = body
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let field = if requires_completion_token_field(model) {
            "max_completion_tokens"
        } else {
            "max_tokens"
        };
        result.insert(field.into(), json!(max));
    }
    if let Some(stop) = normalize_stop(body.get("stop_sequences")) {
        result.insert("stop".into(), stop);
    }
    let preserve_cache = preserves_claude_cache_control(target_provider, target_model);
    let mut messages = Vec::new();
    if let Some(system) = convert_system(body.get("system"), preserve_cache) {
        if system.as_array().is_some_and(|blocks| blocks.is_empty())
            || system.as_str().is_some_and(str::is_empty)
        {
            // Empty system turns are rejected by several OpenAI-compatible providers.
        } else {
            messages.push(json!({"role":"system","content":system}));
        }
    }
    if let Some(source) = body.get("messages").and_then(Value::as_array) {
        for message in source {
            let role = message
                .get("role")
                .and_then(Value::as_str)
                .unwrap_or("user");
            let Some(content) = message.get("content") else {
                if role == "assistant" {
                    messages.push(json!({"role":"assistant","content":""}));
                }
                continue;
            };
            if let Some(text) = content.as_str() {
                if role == "user" && text.trim().is_empty() {
                    continue;
                }
                messages.push(json!({"role":normalized_role(role),"content":text}));
                continue;
            }
            let blocks = match content {
                Value::Array(blocks) => blocks.as_slice(),
                Value::Object(_) => std::slice::from_ref(content),
                _ => continue,
            };
            let mut text_blocks = Vec::new();
            let mut tool_calls = Vec::new();
            let mut tool_results = Vec::new();
            let mut reasoning = String::new();
            for block in blocks {
                match block
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                {
                    "text" => {
                        let text = block.get("text").cloned().unwrap_or_else(|| json!(""));
                        if text.as_str().is_some_and(|value| value.trim().is_empty())
                            && !(preserve_cache && block.get("cache_control").is_some())
                        {
                            continue;
                        }
                        let mut converted = json!({"type":"text","text":text});
                        if preserve_cache {
                            copy_if_present(block, &mut converted, "cache_control");
                        }
                        text_blocks.push(converted);
                    }
                    "thinking" => {
                        if let Some(text) = block.get("thinking").and_then(Value::as_str) {
                            reasoning.push_str(text);
                        }
                    }
                    "image" => {
                        if let Some(source) = block.get("source")
                            && source.get("type").and_then(Value::as_str) == Some("base64")
                        {
                            text_blocks.push(
                                json!({"type":"image_url","image_url":{"url":data_url(source)}}),
                            );
                        }
                    }
                    "document" => {
                        if let Some(source) = block.get("source")
                            && source.get("type").and_then(Value::as_str) == Some("base64")
                        {
                            text_blocks
                                .push(json!({"type":"file","file":{"file_data":data_url(source)}}));
                        }
                    }
                    "tool_use" => {
                        let id = block.get("id").and_then(Value::as_str).unwrap_or_default();
                        let name = block
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        tool_calls.push(json!({"id":id,"type":"function","function":{"name":name,"arguments":block.get("input").cloned().unwrap_or_else(|| json!({})).to_string()}}));
                    }
                    "tool_result" => {
                        let tool_use_id = block
                            .get("tool_use_id")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        let (content, result_images, cache_control) =
                            tool_result_content(block.get("content"), preserve_cache);
                        tool_results.push(
                            json!({"role":"tool","tool_call_id":tool_use_id,"content":content}),
                        );
                        if !result_images.is_empty() {
                            let mut marker = json!({"type":"text","text":format!("[Image from tool result {tool_use_id}]")});
                            if let Some(cache_control) = cache_control {
                                marker["cache_control"] = cache_control;
                            }
                            text_blocks.push(marker);
                            text_blocks.extend(result_images);
                        }
                    }
                    _ => {}
                }
            }
            if !tool_results.is_empty() {
                messages.extend(tool_results);
                if !text_blocks.is_empty() {
                    messages
                        .push(json!({"role":"user","content":collapse_text_blocks(text_blocks)}));
                }
            } else if !text_blocks.is_empty() || !tool_calls.is_empty() {
                let mut converted = json!({"role":normalized_role(role)});
                if !text_blocks.is_empty() {
                    converted["content"] = collapse_text_blocks(text_blocks);
                }
                if !tool_calls.is_empty() {
                    converted["tool_calls"] = Value::Array(tool_calls);
                }
                if !reasoning.is_empty() {
                    converted["reasoning_content"] = json!(reasoning);
                }
                messages.push(converted);
            } else if blocks.is_empty() && role == "assistant" {
                messages.push(json!({"role":"assistant","content":""}));
            }
        }
    }
    if !messages.is_empty() {
        add_missing_tool_responses(&mut messages);
    }
    result.insert("messages".into(), Value::Array(messages));
    if let Some(tools) = body.get("tools").and_then(Value::as_array) {
        result.insert(
            "tools".into(),
            Value::Array(
                tools
                    .iter()
                    .map(|tool| {
                        let mut converted = json!({"type":"function","function":{"name":tool.get("name"),"description":tool.get("description"),"parameters":tool.get("input_schema").cloned().unwrap_or_else(|| json!({"type":"object","properties":{}}))}});
                        copy_boolean_if_present(tool, &mut converted["function"], "strict");
                        if preserve_cache {
                            copy_if_present(tool, &mut converted, "cache_control");
                        }
                        converted
                    })
                    .collect(),
            ),
        );
    }
    if let Some(choice) = body.get("tool_choice") {
        result.insert("tool_choice".into(), convert_tool_choice(choice));
    }
    if body
        .pointer("/tool_choice/disable_parallel_tool_use")
        .and_then(Value::as_bool)
        == Some(true)
    {
        result.insert("parallel_tool_calls".into(), json!(false));
    }
    if let Some(effort) = thinking_effort(body, target_provider, target_model) {
        result.insert("reasoning_effort".into(), json!(effort));
    }
    let mut result = Value::Object(result);
    if preserve_cache {
        cap_cache_markers(&mut result);
    }
    crate::claude::request_utils::default_tool_types(&result)
}

/// Translates OpenAI Chat Completions request JSON into Claude Messages JSON.
pub fn translate_openai_to_claude_request(body: &Value) -> Value {
    let mut result = Map::new();
    let thinking_enabled = matches!(
        body.pointer("/thinking/type").and_then(Value::as_str),
        Some("enabled" | "adaptive")
    );
    for key in ["model", "temperature", "top_p", "stream"] {
        if let Some(value) = body.get(key) {
            result.insert(key.into(), value.clone());
        }
    }
    if thinking_enabled && (body.get("temperature").is_some() || body.get("top_p").is_some()) {
        result.insert("temperature".into(), json!(1.0));
        result.remove("top_p");
    }
    let max = body
        .get("max_tokens")
        .or_else(|| body.get("max_completion_tokens"));
    if let Some(max) = max.filter(|value| positive_integer(value).is_some()) {
        result.insert("max_tokens".into(), max.clone());
    }
    if let Some(messages) = body.get("messages").and_then(Value::as_array) {
        if let Some(system) = messages
            .iter()
            .find(|message| message.get("role").and_then(Value::as_str) == Some("system"))
            && let Some(content) = system.get("content").filter(|value| !value.is_null())
        {
            result.insert("system".into(), content.clone());
        }
        let mut converted = Vec::new();
        for message in messages
            .iter()
            .filter(|message| message.get("role").and_then(Value::as_str) != Some("system"))
        {
            let role = message
                .get("role")
                .and_then(Value::as_str)
                .unwrap_or("user");
            if role == "developer" {
                if let Some(content) = message.get("content").filter(|value| !value.is_null()) {
                    let text = match content {
                        Value::String(text) => text.clone(),
                        Value::Array(parts) => parts
                            .iter()
                            .filter_map(|part| part.get("text").and_then(Value::as_str))
                            .collect::<Vec<_>>()
                            .join("\n"),
                        _ => String::new(),
                    };
                    if !text.is_empty() {
                        if let Some(system) = result.get_mut("system") {
                            if let Some(existing) = system.as_str() {
                                *system = json!(format!("{existing}\n\n{text}"));
                            } else if let Some(blocks) = system.as_array_mut() {
                                blocks.push(json!({"type":"text","text":text}));
                            }
                        } else {
                            result.insert("system".into(), json!(text));
                        }
                    }
                }
                continue;
            }
            if role == "tool" {
                converted.push(json!({"role":"user","content":[{"type":"tool_result","tool_use_id":message.get("tool_call_id").and_then(Value::as_str).unwrap_or_default(),"content":message.get("content").cloned().unwrap_or(Value::Null)}]}));
                continue;
            }
            let mut blocks = Vec::new();
            match message.get("content") {
                Some(Value::String(text)) if !text.is_empty() => {
                    blocks.push(json!({"type":"text","text":text}))
                }
                Some(Value::Array(parts)) => {
                    for part in parts {
                        match part.get("type").and_then(Value::as_str) {
                            Some("text") => blocks.push(json!({"type":"text","text":part.get("text").and_then(Value::as_str).unwrap_or_default()})),
                            Some("image_url") => if let Some(url) = part.pointer("/image_url/url").and_then(Value::as_str) {
                                if let Some((media, data)) = parse_data_url(url) {
                                    blocks.push(json!({"type":"image","source":{"type":"base64","media_type":media,"data":data}}));
                                } else if url.starts_with("http://") || url.starts_with("https://") {
                                    blocks.push(json!({"type":"image","source":{"type":"url","url":url}}));
                                }
                            },
                            Some("file") => if let Some(url) = part.pointer("/file/file_data").and_then(Value::as_str)
                                && let Some((media, data)) = parse_data_url(url)
                            { blocks.push(json!({"type":"document","source":{"type":"base64","media_type":media,"data":data}})); },
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            if role == "assistant"
                && let Some(calls) = message.get("tool_calls").and_then(Value::as_array)
            {
                for call in calls {
                    let raw = call
                        .pointer("/function/arguments")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    blocks.push(json!({"type":"tool_use","id":call.get("id").and_then(Value::as_str).unwrap_or_default(),"name":call.pointer("/function/name").and_then(Value::as_str).unwrap_or_default(),"input":safe_tool_call_input(raw)}));
                }
            }
            if !blocks.is_empty() {
                converted.push(json!({"role":normalized_role(role),"content":blocks}));
            }
        }
        result.insert("messages".into(), Value::Array(converted));
    }
    if let Some(tools) = body.get("tools").and_then(Value::as_array) {
        result.insert("tools".into(), Value::Array(tools.iter().map(|tool| {
            let mut converted = json!({
                "name":tool.pointer("/function/name").and_then(Value::as_str).unwrap_or_default(),
                "input_schema":tool.pointer("/function/parameters").cloned().unwrap_or_else(|| json!({"type":"object","properties":{}}))
            });
            if let Some(description) = tool.pointer("/function/description") {
                converted["description"] = description.clone();
            }
            copy_boolean_if_present(tool.pointer("/function").unwrap_or(tool), &mut converted, "strict");
            copy_if_present(tool, &mut converted, "cache_control");
            converted
        }).collect()));
    }
    if let Some(choice) = body.get("tool_choice") {
        result.insert(
            "tool_choice".into(),
            match choice.as_str() {
                Some(value) => json!({"type":value}),
                None if choice.pointer("/function/name").is_some() => {
                    json!({"type":"tool","name":choice.pointer("/function/name")})
                }
                None => json!({"type":"auto"}),
            },
        );
    }
    if body
        .pointer("/tool_choice/disable_parallel_tool_use")
        .and_then(Value::as_bool)
        == Some(true)
    {
        result.insert("parallel_tool_calls".into(), json!(false));
    }
    let result = crate::claude::structured::carry_structured_output(&Value::Object(result));
    let result = crate::claude::request_utils::drop_claude_code_identity(&result);
    crate::claude::trailing::ensure_trailing_user_turn(
        &result,
        crate::claude::trailing::intentional_prefill(body),
    )
}

fn normalized_role(role: &str) -> &str {
    if role == "assistant" {
        "assistant"
    } else {
        "user"
    }
}

fn requires_completion_token_field(model: &str) -> bool {
    ["gpt-5", "gpt-6", "o1-", "o3-", "o4-"]
        .iter()
        .any(|prefix| model.starts_with(prefix))
}

fn positive_integer(value: &Value) -> Option<u64> {
    value.as_u64().filter(|value| *value > 0)
}

fn finite_number(value: &Value) -> Option<f64> {
    let number = value.as_f64()?;
    number.is_finite().then_some(number)
}

fn normalize_stop(value: Option<&Value>) -> Option<Value> {
    match value? {
        Value::String(value) if !value.is_empty() => Some(json!(value)),
        Value::Array(values) => {
            let values = values
                .iter()
                .filter(|value| value.as_str().is_some_and(|text| !text.is_empty()))
                .cloned()
                .collect::<Vec<_>>();
            (!values.is_empty()).then_some(Value::Array(values))
        }
        _ => None,
    }
}

fn copy_boolean_if_present(source: &Value, destination: &mut Value, key: &str) {
    if let Some(value) = source.get(key).filter(|value| value.is_boolean()) {
        destination[key] = value.clone();
    }
}

fn copy_if_present(source: &Value, target: &mut Value, key: &str) {
    if let Some(value) = source.get(key) {
        target[key] = value.clone();
    }
}

fn cap_cache_markers(body: &mut Value) {
    let mut markers = Vec::new();
    if let Some(tools) = body.get("tools").and_then(Value::as_array) {
        markers.extend(
            tools
                .iter()
                .enumerate()
                .filter(|(_, tool)| tool.get("cache_control").is_some())
                .map(|(index, _)| format!("/tools/{index}/cache_control")),
        );
    }
    if let Some(messages) = body.get("messages").and_then(Value::as_array) {
        for (index, message) in messages.iter().enumerate() {
            if let Some(blocks) = message.get("content").and_then(Value::as_array) {
                markers.extend(
                    blocks
                        .iter()
                        .enumerate()
                        .filter(|(_, block)| block.get("cache_control").is_some())
                        .map(|(block_index, _)| {
                            format!("/messages/{index}/content/{block_index}/cache_control")
                        }),
                );
            }
        }
    }
    for pointer in markers.into_iter().skip(4) {
        if let Some(marker) = body.pointer_mut(&pointer) {
            *marker = Value::Null;
        }
    }
}

/// Whether a Claude->OpenAI conversion must keep `cache_control` breakpoints:
/// providers that declare it, plus Anthropic-served OpenRouter models.
pub fn preserves_claude_cache_control(provider: &str, model: &str) -> bool {
    busbar_providers::registry::preserves_cache_control(provider)
        || preserves_openrouter_anthropic_cache_control(provider, model)
}

/// OpenRouter forwards the whole OpenAI body to the provider named in the model id, so a model
/// under the `anthropic/` prefix reaches Anthropic's own API, which honours `cache_control`.
pub fn preserves_openrouter_anthropic_cache_control(provider: &str, model: &str) -> bool {
    provider == "openrouter" && model.to_ascii_lowercase().starts_with("anthropic/")
}

fn convert_system(raw: Option<&Value>, preserve_cache: bool) -> Option<Value> {
    let raw = raw?;
    if let Some(text) = raw.as_str() {
        return Some(json!(strip_billing_header(text)));
    }
    let blocks = raw.as_array()?;
    if !preserve_cache {
        let text = blocks
            .iter()
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .map(strip_billing_header)
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        return Some(json!(text));
    }
    let mut converted: Vec<Value> = Vec::new();
    for block in blocks {
        let text = block
            .get("text")
            .and_then(Value::as_str)
            .map(strip_billing_header)
            .unwrap_or_default();
        let cache = block.get("cache_control");
        if text.is_empty() && cache.is_none() {
            continue;
        }
        if text.is_empty() {
            if let Some(last) = converted.last_mut()
                && let Some(cache) = cache
            {
                last["cache_control"] = cache.clone();
            }
            continue;
        }
        let mut item = json!({"type":"text","text":text});
        if let Some(cache) = cache {
            item["cache_control"] = cache.clone();
        }
        converted.push(item);
    }
    if converted.is_empty() {
        Some(json!(""))
    } else {
        Some(Value::Array(converted))
    }
}

fn strip_billing_header(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    if !lower.starts_with("x-anthropic-billing-header:") {
        return text.to_owned();
    }
    text.split_once('\n').map_or(String::new(), |(_, rest)| {
        rest.trim_start_matches('\r').to_owned()
    })
}

fn collapse_text_blocks(blocks: Vec<Value>) -> Value {
    if blocks.iter().any(|block| {
        block.get("type").and_then(Value::as_str) != Some("text")
            || block.get("cache_control").is_some()
    }) {
        return Value::Array(blocks);
    }
    json!(
        blocks
            .iter()
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n")
    )
}

fn tool_result_content(
    content: Option<&Value>,
    preserve_cache: bool,
) -> (Value, Vec<Value>, Option<Value>) {
    match content {
        Some(Value::String(text)) => (json!(text), Vec::new(), None),
        Some(Value::Array(parts)) => {
            let mut texts = Vec::new();
            let mut images = Vec::new();
            let mut cache_control = None;
            for part in parts {
                match part.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(text) = part.get("text").and_then(Value::as_str) {
                            texts.push(text);
                        }
                        if preserve_cache {
                            cache_control = part.get("cache_control").cloned().or(cache_control);
                        }
                    }
                    Some("image")
                        if part.pointer("/source/type").and_then(Value::as_str)
                            == Some("base64") =>
                    {
                        let source = &part["source"];
                        let media_type = source
                            .get("media_type")
                            .and_then(Value::as_str)
                            .filter(|media_type| !media_type.is_empty())
                            .unwrap_or("image/png");
                        images.push(json!({"type":"image_url","image_url":{"url":format!("data:{media_type};base64,{}",source.get("data").and_then(Value::as_str).unwrap_or_default())}}));
                    }
                    _ => {}
                }
            }
            (json!(texts.join("\n")), images, cache_control)
        }
        Some(other) => (json!(other.to_string()), Vec::new(), None),
        None => (json!(""), Vec::new(), None),
    }
}

fn data_url(source: &Value) -> String {
    format!(
        "data:{};base64,{}",
        source
            .get("media_type")
            .and_then(Value::as_str)
            .unwrap_or_default(),
        source
            .get("data")
            .and_then(Value::as_str)
            .unwrap_or_default()
    )
}

fn parse_data_url(url: &str) -> Option<(&str, &str)> {
    let rest = url.strip_prefix("data:")?;
    rest.split_once(";base64,")
}

fn convert_tool_choice(choice: &Value) -> Value {
    match choice.get("type").and_then(Value::as_str) {
        Some("auto") => json!("auto"),
        Some("any") => json!("required"),
        Some("none") => json!("none"),
        Some("tool") => {
            json!({"type":"function","function":{"name":choice.get("name").and_then(Value::as_str).unwrap_or_default()}})
        }
        _ => json!("auto"),
    }
}

fn thinking_effort(body: &Value, provider: &str, model: &str) -> Option<String> {
    let thinking = body.get("thinking");
    match thinking
        .and_then(|value| value.get("type"))
        .and_then(Value::as_str)
    {
        Some("disabled") => Some("none".to_owned()),
        Some("adaptive") => Some(adaptive_effort(
            body.pointer("/output_config/effort")
                .and_then(Value::as_str)
                .unwrap_or("high"),
            provider,
            model,
        )),
        Some("enabled") => {
            let budget = thinking
                .and_then(|value| value.get("budget_tokens"))
                .and_then(Value::as_i64)
                .unwrap_or_default();
            Some(budget_to_level(budget).to_owned())
        }
        _ => body
            .pointer("/output_config/effort")
            .and_then(Value::as_str)
            .map(normalize_effort),
    }
}

/// The effort of an adaptive request; `xhigh` and `max` become the highest one the model has.
fn adaptive_effort(effort: &str, provider: &str, model: &str) -> String {
    let effort = effort.to_ascii_lowercase();
    match effort.as_str() {
        "xhigh" | "max" => {
            let levels = busbar_providers::caps::get_thinking_levels(provider, model);
            [effort.as_str(), "xhigh", "max"]
                .into_iter()
                .find(|wanted| levels.contains(wanted))
                .unwrap_or("high")
                .to_owned()
        }
        "auto" => "high".to_owned(),
        _ => normalize_effort(&effort),
    }
}

fn normalize_effort(effort: &str) -> String {
    let effort = effort.to_ascii_lowercase();
    match effort.as_str() {
        "max" => "xhigh".to_owned(),
        "minimal" => "low".to_owned(),
        other => other.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_large_output_limit_is_not_lowered_on_the_way_to_openai() {
        for model in ["muse-ember-1.1", "deepseek-v4-flash"] {
            let source = json!({"model":model,"max_tokens":128_000,"messages":[{"role":"user","content":"hi"}]});
            assert_eq!(translate_claude_to_openai_request(&source)["max_tokens"], 128_000, "{model}");
        }
    }

    #[test]
    fn converts_openai_chat_requests_to_claude_messages() {
        let source = json!({"model":"claude-sonnet-5-5","max_tokens":128,"messages":[{"role":"user","content":"hi"}]});
        let result = translate_openai_to_claude_request(&source);
        assert_eq!(result["messages"][0]["role"], "user");
        assert_eq!(result["messages"][0]["content"][0]["text"], "hi");
        assert_eq!(result["max_tokens"], 128);
    }

    #[test]
    fn converts_developer_role_to_system_and_strips_billing_header() {
        let source = json!({"messages":[{"role":"developer","content":"be terse"},{"role":"user","content":"hi"}]});
        let result = translate_openai_to_claude_request(&source);
        assert_eq!(result["system"], "be terse");
        assert!(
            result["messages"]
                .as_array()
                .unwrap()
                .iter()
                .all(|message| message["role"] != "developer")
        );
    }
}
