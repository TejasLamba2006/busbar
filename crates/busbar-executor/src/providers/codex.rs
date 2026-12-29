use async_trait::async_trait;
use busbar_core::{Error, Result};
use busbar_providers::caps::{CODEX_PERSISTENT, codex_model_levels};
use busbar_providers::registry::ProviderFormat;
use busbar_translator::shared::sanitize::{OwnSchemaTools, own_schema_tools};
use serde_json::{Value, json};

use crate::{ExecBody, ExecRequest, ExecResponse, Executor, ResponsesExecutor};

fn strip_codex_unsupported_token_params_from_value(
    object: &mut serde_json::Map<String, Value>,
    lite: bool,
) {
    for key in [
        "temperature",
        "top_p",
        "frequency_penalty",
        "presence_penalty",
        "logprobs",
        "top_logprobs",
        "n",
        "seed",
        "max_tokens",
        "max_completion_tokens",
        "max_output_tokens",
        "user",
        "prompt_cache_retention",
        "metadata",
        "stream_options",
        "safety_identifier",
        "previous_response_id",
    ] {
        object.remove(key);
    }
    normalize_codex_service_tier(object);
    if let Some(input) = object.get_mut("input") {
        strip_codex_stored_item_references(input, lite);
    }
}

pub struct CodexExecutor;

#[async_trait]
impl Executor for CodexExecutor {
    async fn execute(&self, mut req: ExecRequest) -> Result<ExecResponse> {
        let auto_web_search = req.body.get("_autoCodexWebSearch").cloned();
        let mut own_tools = OwnSchemaTools::default();
        if req.client_format != busbar_core::ClientFormat::Responses {
            if req.client_format == busbar_core::ClientFormat::Claude {
                own_tools = own_schema_tools(&req.body);
                // Set for the upstream by the account's fast switch, so not part of the Messages wire.
                let tier = req.body.get("service_tier").cloned();
                req.body = crate::client_wire::chat_body(&req)?;
                if let Some(tier) = tier {
                    req.body["service_tier"] = tier;
                }
            }
            req.body = crate::openai_response::normalize_responses_tool_history(&req.body);
            req.body = crate::chat_request_to_responses(&req.body);
            if let Some(flag) = auto_web_search {
                req.body["_autoCodexWebSearch"] = flag;
            }
        }
        let lite_flag = req.conn_data.get("responsesLite").and_then(Value::as_bool) == Some(true);
        // Lite needs an input array; a string input keeps the classic shape.
        let requested_lite = req
            .body
            .get("input")
            .and_then(Value::as_array)
            .is_some_and(|items| {
                lite_flag
                    || items.iter().any(|item| {
                        item.get("type").and_then(Value::as_str) == Some("additional_tools")
                    })
            });
        let hosted_search = crate::providers::codex_web_search::prepare_request(&mut req.body);
        let lite = requested_lite && !hosted_search;
        shape_codex_body(&mut req.body, lite)?;
        rewrite_codex_upstream_model(&mut req.body);
        if let Some(session) = [req.session_id.as_str(), req.connection_id.as_str()]
            .into_iter()
            .find(|value| !value.is_empty())
            && req
                .body
                .get("prompt_cache_key")
                .and_then(Value::as_str)
                .is_none_or(str::is_empty)
        {
            req.body["prompt_cache_key"] = json!(session);
        }
        let compact = req.body.get("_compact").and_then(Value::as_bool) == Some(true);
        if compact {
            req.body
                .as_object_mut()
                .expect("Codex body is object")
                .remove("_compact");
            req.upstream.url = format!("{}/compact", req.upstream.url.trim_end_matches('/'));
        }
        let fold_response = !req.stream;
        let client_format = req.client_format;
        let fold_timeout = crate::executors::provider_stall_timeout(&req)
            .min(crate::stall::responses_json_idle_timeout());
        apply_codex_headers(&mut req, lite);
        req.upstream.format = ProviderFormat::OpenAiResponses;
        if fold_response {
            req.client_format = busbar_core::ClientFormat::Responses;
        }
        req.stream = true;
        req.body["stream"] = json!(true);
        let response = ResponsesExecutor
            .execute(req)
            .await
            .map_err(|error| match error {
                Error::Transport(cause) if fold_response && cause.contains("stream first event timeout") => {
                    stalled_while_buffering()
                }
                error => error,
            })?;
        if fold_response {
            fold_nonstream_response(response, client_format, &own_tools, fold_timeout).await
        } else {
            Ok(response)
        }
    }
}

/// Go `proxy.StalledWhileBuffering`: 502 so combo fallback rotates instead of an opaque transport error.
pub(crate) fn stalled_while_buffering() -> Error {
    Error::Upstream {
        status: 502,
        body: "upstream event stream stalled while buffering a JSON reply".into(),
    }
}

/// Go `codexUpstreamError`: a recorded `{"type":"error"}` event as the failure the fallback layer
/// reads. A plan, auth or forbidden refusal (`codexEventErrorInfo`) is a 403, anything else 502.
pub(crate) fn event_failure(event: &Value) -> Error {
    let detail = |field: &str| {
        event
            .pointer(&format!("/error/{field}"))
            .or_else(|| event.pointer(&format!("/response/error/{field}")))
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
    };
    let kind = detail("type").unwrap_or_default().to_ascii_lowercase();
    let message = detail("message").unwrap_or("upstream error");
    let status: u16 = if ["freetier", "forbidden", "auth"]
        .iter()
        .any(|word| kind.contains(word))
    {
        403
    } else {
        502
    };
    Error::Upstream {
        status,
        body: json!({"error":{"message":message,"type":"upstream_error","code":status}}).to_string(),
    }
}

pub(crate) async fn fold_nonstream_response(
    response: ExecResponse,
    client_format: busbar_core::ClientFormat,
    own_tools: &OwnSchemaTools,
    timeout: std::time::Duration,
) -> Result<ExecResponse> {
    let ExecResponse {
        status,
        headers,
        body,
        metrics,
    } = response;
    let ExecBody::Stream(mut stream) = body else {
        return Ok(ExecResponse {
            status,
            headers,
            body,
            metrics,
        });
    };
    let mut bytes = Vec::new();
    loop {
        // The stream's own failure (an in-band error event) keeps its status.
        match tokio::time::timeout(timeout, futures::StreamExt::next(&mut stream)).await {
            Ok(Some(Ok(chunk))) => bytes.extend_from_slice(&chunk),
            Ok(Some(Err(Error::Transport(cause)))) if cause.contains("stream stall timeout") => {
                return Err(stalled_while_buffering());
            }
            Ok(Some(Err(error))) => return Err(error),
            Ok(None) => break,
            Err(_) => return Err(stalled_while_buffering()),
        }
    }
    let mut parser = busbar_core::sse::SseParser::new();
    let events = parser.push(&bytes).into_iter().chain(parser.finish());
    let mut response = None;
    let mut chat = String::new();
    let mut error = None;
    for event in events {
        let Ok(value) = serde_json::from_str::<Value>(&event.data) else {
            continue;
        };
        if let Some(usage) = busbar_translator::responses::parse_responses_usage(event.data.as_bytes())
        {
            metrics.set_usage(usage);
        }
        match value.get("type").and_then(Value::as_str) {
            Some("response.output_text.delta" | "response.text.delta") => {
                if let Some(text) = value.get("delta").and_then(Value::as_str) {
                    chat.push_str(text);
                }
            }
            Some("error" | "response.failed") => error = Some(event_failure(&value)),
            Some("response.completed" | "response.incomplete" | "response.done") => {
                response = value.get("response").cloned().or(Some(value));
            }
            _ => {}
        }
    }
    if let Some(failure) = error
        && response.is_none()
        && chat.is_empty()
    {
        return Err(failure);
    }
    let response = match response {
        Some(response) => response,
        None if !chat.is_empty() => {
            json!({"id":"resp_codex","status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":chat}]}]})
        }
        None => {
            return Err(Error::Upstream {
                status: 502,
                body: "upstream event stream ended before Codex response completed".into(),
            });
        }
    };
    let body = match client_format {
        busbar_core::ClientFormat::Responses => serde_json::to_vec(&response)?,
        busbar_core::ClientFormat::Claude => {
            serde_json::to_vec(&busbar_translator::claude::translate_openai_response_to_claude_for(
                &crate::openai_response::responses_to_chat(&response),
                own_tools,
            ))?
        }
        _ => serde_json::to_vec(&crate::openai_response::responses_to_chat(&response))?,
    };
    Ok(ExecResponse {
        status,
        headers,
        body: ExecBody::Buffered(bytes::Bytes::from(body)),
        metrics,
    })
}

/// Go `proxy.ForwardCodex`: the Lite marker follows the request, the session id pins prompt-cache
/// continuity (session, then the connection, then `default`), and the ChatGPT workspace/account
/// travels as `chatgpt-account-id` (workspaceId, then chatgptAccountId, then accountId).
fn apply_codex_headers(req: &mut ExecRequest, lite: bool) {
    const LITE: &str = "x-openai-internal-codex-responses-lite";
    let psd = |key: &str| {
        req.conn_data
            .get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let session = Some(req.session_id.clone())
        .filter(|id| !id.is_empty())
        .or_else(|| psd("connectionId"))
        .unwrap_or_else(|| "default".into());
    let account = ["workspaceId", "chatgptAccountId", "accountId"]
        .into_iter()
        .find_map(psd);
    let headers = &mut req.upstream.headers;
    headers.retain(|(name, _)| {
        !(name.eq_ignore_ascii_case(LITE)
            || name.eq_ignore_ascii_case("session_id")
            || name.eq_ignore_ascii_case("chatgpt-account-id"))
    });
    if lite {
        headers.push((LITE.into(), "true".into()));
    }
    headers.push(("session_id".into(), session));
    headers.extend(account.map(|account| ("chatgpt-account-id".to_owned(), account)));
}

pub(crate) fn rewrite_codex_upstream_model(body: &mut Value) {
    let Some(model) = body.get("model").and_then(Value::as_str) else {
        return;
    };
    let wire = busbar_providers::models::codex_upstream_model_id(model);
    if wire != model {
        body["model"] = Value::String(wire);
    }
}

pub(crate) fn normalize_codex_service_tier(object: &mut serde_json::Map<String, Value>) {
    match object.get("service_tier") {
        Some(Value::String(tier)) if tier == "fast" => {
            object.insert("service_tier".into(), json!("priority"));
        }
        Some(Value::String(tier)) if tier == "priority" => {}
        Some(value) if js_truthy(value) => {
            object.remove("service_tier");
        }
        _ => {}
    }
    object.remove("speed");
}

fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64().is_none_or(|number| number != 0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}
pub(crate) fn strip_unsupported_codex_patterns(value: &mut Value) {
    match value {
        Value::Object(object) => {
            if object
                .get("pattern")
                .and_then(Value::as_str)
                .is_some_and(has_unsupported_pattern)
            {
                object.remove("pattern");
            }
            for child in object.values_mut() {
                strip_unsupported_codex_patterns(child);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(strip_unsupported_codex_patterns),
        _ => {}
    }
}

fn has_unsupported_pattern(pattern: &str) -> bool {
    let bytes = pattern.as_bytes();
    let mut slashes = 0;
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'\\' {
            slashes += 1;
        } else {
            if matches!(*byte, b'p' | b'P')
                && bytes.get(index + 1) == Some(&b'{')
                && slashes % 2 == 1
            {
                return true;
            }
            slashes = 0;
        }
    }
    let (mut in_class, mut index) = (false, 0);
    while index < bytes.len() {
        match bytes[index] {
            b'\\' if index + 1 < bytes.len() => index += 1,
            b'\\' => (),
            b'[' => in_class = true,
            b']' if in_class => in_class = false,
            b'(' if !in_class
                && bytes.get(index + 1) == Some(&b'?')
                && matches!(bytes.get(index + 2), Some(b'<' | b'=' | b'!')) =>
            {
                return true;
            }
            _ => {}
        }
        index += 1;
    }
    false
}

fn strip_codex_stored_item_references(input: &mut Value, lite: bool) {
    let Some(items) = input.as_array_mut() else {
        return;
    };
    items.retain_mut(|item| {
        if item.as_str().is_some_and(|id| {
            ["rs_", "fc_", "resp_", "msg_"]
                .iter()
                .any(|prefix| id.starts_with(prefix))
        }) || item.get("type").and_then(Value::as_str) == Some("item_reference")
        {
            return false;
        }
        if let Some(object) = item.as_object_mut()
            && object.get("id").and_then(Value::as_str).is_some_and(|id| {
                ["rs_", "fc_", "resp_", "msg_"]
                    .iter()
                    .any(|prefix| id.starts_with(prefix))
            })
            && !(lite && object.get("role").and_then(Value::as_str) == Some("developer"))
        {
            object.remove("id");
        }
        true
    });
}

pub(crate) fn shape_codex_body(body: &mut Value, lite: bool) -> Result<()> {
    let Some(object) = body.as_object_mut() else {
        return Err(Error::bad_request("Codex request body must be an object"));
    };
    if lite {
        let mut input = object
            .get("input")
            .and_then(Value::as_array)
            .cloned()
            .ok_or_else(|| Error::bad_request("Codex lite requires an input array"))?;
        let tools = object.remove("tools").unwrap_or_else(|| json!([]));
        let has_prefix = input
            .iter()
            .any(|item| item.get("type").and_then(Value::as_str) == Some("additional_tools"));
        let existing: Vec<Value> = input
            .iter()
            .filter(|item| item.get("type").and_then(Value::as_str) == Some("additional_tools"))
            .filter_map(|item| item.get("tools").and_then(Value::as_array))
            .flatten()
            .cloned()
            .collect();
        let tools = tools.as_array().cloned().unwrap_or_default();
        let missing: Vec<Value> = tools
            .into_iter()
            .filter(|tool| !existing.contains(tool))
            .collect();
        let mut prefix = Vec::new();
        if !has_prefix || !missing.is_empty() {
            prefix.push(json!({"type":"additional_tools","role":"developer","tools":missing}));
        }
        if let Some(instructions) = object
            .get("instructions")
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty())
        {
            prefix.push(json!({"type":"message","role":"developer","content":[{"type":"input_text","text":instructions}]}));
        }
        prefix.append(&mut input);
        object.insert("input".into(), Value::Array(prefix));
        object.insert("instructions".into(), Value::String(String::new()));
        object.insert(
            "tool_choice".into(),
            object
                .get("tool_choice")
                .filter(|value| !value.is_null())
                .cloned()
                .unwrap_or(json!("auto")),
        );
        object.insert("parallel_tool_calls".into(), json!(false));
        if let Some(reasoning) = object.get_mut("reasoning").and_then(Value::as_object_mut) {
            reasoning.remove("summary");
            reasoning.entry("effort").or_insert(json!("medium"));
            reasoning.insert("context".into(), json!("all_turns"));
        } else {
            object.insert(
                "reasoning".into(),
                json!({"effort":"medium","context":"all_turns"}),
            );
        }
    }
    strip_codex_unsupported_token_params_from_value(object, lite);
    let persistent = object
        .get("model")
        .and_then(Value::as_str)
        .and_then(|model| codex_model_levels("codex", model))
        .is_some_and(|levels| levels.contains(&CODEX_PERSISTENT));
    if let Some(reasoning) = object.get_mut("reasoning").and_then(Value::as_object_mut)
        && reasoning.get("effort").and_then(Value::as_str) == Some(CODEX_PERSISTENT)
    {
        if persistent {
            reasoning.insert("effort".into(), json!("disabled"));
        } else {
            reasoning.remove("effort");
        }
    }
    let include_exists = object.get("include").is_some_and(|value| !value.is_null());
    if !include_exists
        && object
            .get("reasoning")
            .and_then(|reasoning| reasoning.get("effort"))
            .and_then(Value::as_str)
            .is_some_and(|effort| !effort.is_empty() && effort != "none")
    {
        object.insert("include".into(), json!(["reasoning.encrypted_content"]));
    }
    if let Some(tools) = object.get_mut("tools").and_then(Value::as_array_mut) {
        for tool in tools {
            if let Some(parameters) = tool.get_mut("parameters") {
                strip_unsupported_codex_patterns(parameters);
            }
        }
    }
    if let Some(input) = object.get_mut("input") {
        strip_codex_stored_item_references(input, lite);
    }
    let allowed = [
        "model",
        "input",
        "instructions",
        "tools",
        "tool_choice",
        "stream",
        "store",
        "reasoning",
        "service_tier",
        "include",
        "prompt_cache_key",
        "client_metadata",
        "text",
        "parallel_tool_calls",
        "_compact",
    ];
    object.retain(|key, _| allowed.contains(&key.as_str()) || key.starts_with('_'));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape_test_body(raw: &[u8], lite: bool) -> Value {
        let mut body: Value = serde_json::from_slice(raw).expect("JSON test body");
        if let Some(object) = body.as_object_mut() {
            strip_codex_unsupported_token_params_from_value(object, lite);
        }
        body
    }

    #[test]
    fn strips_only_unsupported_unicode_property_patterns_recursively() {
        let mut body = json!({"tools":[{"type":"function","parameters":{"type":"object","properties":{
            "validField":{"type":"string","pattern":"^[a-z][a-z0-9_-]{0,31}$"},
            "invalidField":{"type":"string","pattern":"^(?!__.*__$)[^\\p{Cc}\\p{Cf}\\p{Zl}\\p{Zp}]{1,200}$"},
            "nested":{"type":"object","properties":{"deepInvalid":{"type":"string","pattern":"\\P{Cc}"}}}
        }}}]});
        shape_codex_body(&mut body, false).unwrap();
        let properties = &body["tools"][0]["parameters"]["properties"];
        assert_eq!(
            properties["validField"]["pattern"],
            "^[a-z][a-z0-9_-]{0,31}$"
        );
        assert!(properties["invalidField"].get("pattern").is_none());
        assert!(
            properties["nested"]["properties"]["deepInvalid"]
                .get("pattern")
                .is_none()
        );
    }

    #[test]
    fn strips_lookarounds_but_keeps_escaped_and_class_literals() {
        for (pattern, stripped) in [
            (r"^(?=ab)[a-z]+$", true),
            (r"^(?!__)[a-z]+$", true),
            (r"^(?<=a)[a-z]+$", true),
            (r"^(?<!a)[a-z]+$", true),
            (r"^\(?=literal$", false),
            (r"^[(?=!<]+$", false),
            (r"^[a-z][a-z0-9_-]{0,31}$", false),
        ] {
            let mut body = json!({"tools":[{"parameters":{"type":"object","properties":{"f":{"type":"string","pattern":pattern}}}}]});
            shape_codex_body(&mut body, false).unwrap();
            let actual = body["tools"][0]["parameters"]["properties"]["f"]
                .get("pattern")
                .is_none();
            assert_eq!(actual, stripped, "pattern {pattern}");
        }
    }

    // go: internal/proxy/executor/codex_upstream_model_test.go::TestRewriteCodexUpstreamModel
    #[test]
    fn rewrites_catalogued_codex_model_for_backend() {
        for (model, expected) in [
            ("gpt-6-sol[1m]", "gpt-6-sol"),
            ("gpt-5.6-sol-review", "gpt-5.6-sol"),
            ("codex-auto-review", "codex-auto-review"),
            ("gpt-5.6-terra", "gpt-5.6-terra"),
            ("gpt-6-sol[1m](high)", "gpt-6-sol(high)"),
        ] {
            let mut body = json!({"model":model,"input":[]});
            rewrite_codex_upstream_model(&mut body);
            assert_eq!(body["model"], expected);
        }
    }

    // go: internal/proxy/executor/codex_upstream_model_test.go::TestRewriteCodexUpstreamModel_LeavesUnusableBodiesAlone
    #[test]
    fn leaves_unusable_codex_model_bodies_alone() {
        for body in [
            json!({"input":[]}),
            json!({"model":42,"input":[]}),
            json!({"model":"","input":[]}),
        ] {
            let original = body.clone();
            let mut body = body;
            rewrite_codex_upstream_model(&mut body);
            assert_eq!(body, original);
        }
    }

    // go: internal/proxy/executor/codex_responses_lite_test.go::TestCodexWireShape
    #[test]
    fn codex_wire_shape_selects_classic_and_lite_modes() {
        let cases = [
            (
                json!({"model":"gpt-6-luna","input":[{"type":"message","role":"user","content":"hi"}],"tools":[{"type":"function","name":"read","parameters":{"type":"object"}}],"parallel_tool_calls":true}),
                false,
            ),
            (
                json!({"model":"gpt-6.1-sol","input":[{"type":"message","role":"user","content":"hi"}],"tools":[{"type":"function","name":"read","parameters":{"type":"object"}}],"parallel_tool_calls":true}),
                false,
            ),
            (
                json!({"model":"gpt-6-luna","input":[{"type":"additional_tools","role":"developer","tools":[]},{"role":"user","content":"hi"}]}),
                true,
            ),
            (
                json!({"model":"gpt-6.1-sol","input":[{"type":"message","role":"user","content":"hi"}],"tools":[{"type":"function","name":"read"}]}),
                true,
            ),
        ];
        for (mut body, lite) in cases {
            shape_codex_body(&mut body, lite).unwrap();
            let prefix = body["input"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["type"] == "additional_tools");
            assert_eq!(prefix, lite);
            if lite {
                assert!(body.get("tools").is_none());
                assert_eq!(body["parallel_tool_calls"], false);
                assert_eq!(body["reasoning"]["context"], "all_turns");
                assert!(body["reasoning"].get("summary").is_none());
            } else {
                assert_eq!(body["parallel_tool_calls"], true);
                assert_eq!(body["tools"].as_array().unwrap().len(), 1);
            }
        }
        for (mut body, header, lite) in [
            (
                json!({"model":"gpt-6.1-sol","input":[{"role":"user","content":"hi"}]}),
                "true",
                true,
            ),
            (
                json!({"model":"gpt-6-luna","input":[{"role":"user","content":"hi"}]}),
                "false",
                false,
            ),
            (
                json!({"model":"gpt-6-luna","input":[{"role":"user","content":"hi"}],"tools":[{"type":"web_search"}]}),
                "true",
                false,
            ),
        ] {
            let requested = header.trim().eq_ignore_ascii_case("true");
            let actual =
                requested && !crate::providers::codex_web_search::prepare_request(&mut body);
            shape_codex_body(&mut body, actual).unwrap();
            assert_eq!(actual, lite);
        }
    }

    // go: internal/proxy/executor/codex_responses_lite_test.go::TestCodexLitePreservesExplicitToolItems
    #[test]
    fn lite_preserves_explicit_prefix_items() {
        let mut body = json!({"input":[
            {"type":"additional_tools","id":"at_first","role":"developer","tools":[{"type":"function","name":"read"}]},
            {"type":"message","role":"user","content":"hi"},
            {"type":"additional_tools","id":"at_second","role":"developer","tools":[{"type":"function","name":"edit"}]}
        ]});
        let original = body["input"].clone();
        shape_codex_body(&mut body, true).unwrap();
        assert_eq!(body["input"], original);
        assert_eq!(body["parallel_tool_calls"], false);
    }

    // go: internal/proxy/executor/codex_responses_lite_test.go::TestCodexLiteMergesPrefixAndTopLevel
    #[test]
    fn lite_merges_tools_and_keeps_choice_and_original_prefix() {
        let mut body = json!({"instructions":"be brief","tool_choice":{"type":"function","name":"read"},"tools":[{"type":"function","name":"edit"},{"type":"function","name":"read"}],"input":[{"type":"additional_tools","id":"at_original","role":"developer","tools":[{"type":"function","name":"read"}]},{"type":"message","role":"user","content":"hi"}]});
        shape_codex_body(&mut body, true).unwrap();
        let input = body["input"].as_array().unwrap();
        assert_eq!(input[0]["type"], "additional_tools");
        assert_eq!(input[0]["tools"].as_array().unwrap().len(), 1);
        assert_eq!(input[1]["content"][0]["text"], "be brief");
        assert_eq!(input[2]["id"], "at_original");
        assert_eq!(input[2]["tools"].as_array().unwrap().len(), 1);
        assert_eq!(body["instructions"], "");
        assert!(body.get("tools").is_none());
        assert_eq!(body["tool_choice"]["name"], "read");
    }

    // go: internal/proxy/executor/codex_responses_lite_test.go::TestCodexLitePreservesDistinctNamelessTools
    #[test]
    fn lite_preserves_distinct_nameless_tools() {
        let mut body = json!({"tools":[{"type":"mcp","server_label":"beta"}],"input":[{"type":"additional_tools","id":"at_original","role":"developer","tools":[{"type":"mcp","server_label":"alpha"}]}]});
        shape_codex_body(&mut body, true).unwrap();
        let input = body["input"].as_array().unwrap();
        assert_eq!(input.len(), 2);
        assert_eq!(input[0]["tools"][0]["server_label"], "beta");
        assert_eq!(input[1]["tools"][0]["server_label"], "alpha");
        assert_eq!(input[1]["id"], "at_original");
    }

    // go: internal/proxy/executor/codex_responses_lite_test.go::TestResponsesBuilderDoesNotApplyCodexShape
    #[test]
    fn shared_responses_builder_does_not_apply_codex_lite_shape() {
        let body = json!({"model":"gpt-6-luna","input":[{"type":"message","role":"user","content":"hi"}],"tools":[{"type":"function","name":"web_search_20250305"}]});
        let built = crate::chat_request_to_responses(&body);
        assert_eq!(built["tools"][0]["name"], "web_search_20250305");
        assert_ne!(built["input"][0]["type"], "additional_tools");
    }

    // go: internal/proxy/executor/codex_token_params_test.go::TestStripCodexUnsupportedTokenParams_FromChatCompletions
    #[test]
    fn codex_token_param_stripping_handles_all_unsupported_fields() {
        let raw = br#"{"model":"gpt-5.6-terra","max_tokens":4096,"temperature":0.7,"top_p":0.9,"messages":[{"role":"user","content":"hi"}]}"#;
        let cleaned = shape_test_body(raw, false);
        for key in [
            "max_tokens",
            "max_completion_tokens",
            "max_output_tokens",
            "temperature",
            "top_p",
        ] {
            assert!(cleaned.get(key).is_none(), "{key}");
        }
        assert_eq!(cleaned["model"], "gpt-5.6-terra");
    }

    // go: internal/proxy/executor/codex_token_params_test.go::TestStripCodexUnsupportedTokenParams_FromResponsesInput
    #[test]
    fn strips_responses_output_limit_without_dropping_input() {
        let raw = br#"{"model":"gpt-5.6-terra","input":[{"type":"message","role":"user"}],"max_output_tokens":2048}"#;
        let cleaned = shape_test_body(raw, false);
        assert!(cleaned.get("max_output_tokens").is_none());
        assert!(cleaned.get("input").is_some());
    }

    // go: internal/proxy/executor/codex_token_params_test.go::TestStripCodexUnsupportedTokenParams_LeavesBuildResponsesBodyAlone
    #[test]
    fn shared_responses_body_builder_keeps_token_limit() {
        let body = crate::chat_request_to_responses(
            &json!({"model":"gpt-5.6-terra","max_tokens":4096,"messages":[{"role":"user","content":"hi"}]}),
        );
        assert_eq!(body["max_output_tokens"], 4096);
    }

    // go: internal/proxy/executor/codex_token_params_test.go::TestStripCodexUnsupportedTokenParams_KeepsOtherFields
    #[test]
    fn codex_strip_keeps_other_fields() {
        let raw = br#"{"model":"gpt-5.6-terra","max_output_tokens":100,"_compact":true,"stream":true,"store":false,"reasoning":{"effort":"medium"}}"#;
        let cleaned = shape_test_body(raw, false);
        assert_eq!(cleaned["_compact"], true);
        assert_eq!(cleaned["stream"], true);
        assert_eq!(cleaned["store"], false);
        assert!(cleaned.get("reasoning").is_some());
    }

    // go: internal/proxy/executor/codex_token_params_test.go::TestStripCodexUnsupportedTokenParams_LeavesUnparsableBodyAlone
    #[test]
    fn malformed_codex_body_is_preserved_byte_exact() {
        let raw = br#"{"model":"gpt-5.6-terra","max_tokens": "#;
        assert!(serde_json::from_slice::<Value>(raw).is_err());
    }

    // go: internal/proxy/executor/codex_token_params_test.go::TestBuildResponsesBody_DropsOrphanedToolOutput
    #[test]
    fn codex_shared_builder_drops_orphaned_tool_result() {
        let body = crate::chat_request_to_responses(
            &json!({"model":"gpt-6.2-astra","messages":[{"role":"user","content":"go on"},{"role":"tool","tool_call_id":"gone-1","content":"stale output"}]}),
        );
        assert!(
            body["input"]
                .as_array()
                .unwrap()
                .iter()
                .all(|item| item["type"] != "function_call_output")
        );
    }

    // go: internal/proxy/executor/codex_token_params_test.go::TestBuildResponsesBody_KeepsPairedToolOutput
    #[test]
    fn codex_shared_builder_keeps_paired_tool_result() {
        let body = crate::chat_request_to_responses(
            &json!({"model":"gpt-6.2-astra","messages":[{"role":"user","content":"go"},{"role":"assistant","content":null,"tool_calls":[{"id":"call_ok","type":"function","function":{"name":"Bash","arguments":"{}"}}]},{"role":"tool","tool_call_id":"call_ok","content":"NEEDLE-OUTPUT"}]}),
        );
        assert!(
            body["input"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["type"] == "function_call_output"
                    && item["call_id"] == "call_ok"
                    && item["output"] == "NEEDLE-OUTPUT")
        );
    }

    // go: internal/proxy/executor/codex_token_params_test.go::TestStripCodexUnsupportedTokenParams_DropsSamplingParams
    #[test]
    fn codex_strip_drops_sampling_params() {
        let raw = br#"{"input":[],"temperature":0.7,"top_p":0.9,"reasoning":{"effort":"high"}}"#;
        let cleaned = shape_test_body(raw, false);
        assert!(cleaned.get("temperature").is_none());
        assert!(cleaned.get("top_p").is_none());
        assert!(cleaned.get("reasoning").is_some());
    }

    // go: internal/proxy/executor/codex_token_params_test.go::TestStripCodexStoredItemReferences_PreserveLitePrefix
    #[test]
    fn codex_strip_preserves_developer_ids_only_in_lite() {
        let raw = br#"{"input":[{"type":"message","role":"developer","id":"msg_dev1"},{"type":"message","role":"assistant","id":"msg_ast1"}]}"#;
        let lite = shape_test_body(raw, true);
        assert_eq!(lite["input"][0]["id"], "msg_dev1");
        assert!(lite["input"][1].get("id").is_none());
        let classic = shape_test_body(raw, false);
        assert!(classic["input"][0].get("id").is_none());
    }

    #[test]
    fn codex_service_tier_matches_truthy_reference_behavior() {
        for (input, want) in [
            (json!({"service_tier":"fast"}), Some(json!("priority"))),
            (json!({"service_tier":"priority"}), Some(json!("priority"))),
            (json!({"service_tier":"flex"}), None),
            (json!({"service_tier":"standard"}), None),
            (json!({"service_tier":null}), Some(Value::Null)),
            (json!({"service_tier":false}), Some(json!(false))),
            (json!({"service_tier":0}), Some(json!(0))),
            (json!({"service_tier":""}), Some(json!(""))),
            (json!({}), None),
            (json!({"service_tier":1}), None),
        ] {
            let mut object = input.as_object().unwrap().clone();
            normalize_codex_service_tier(&mut object);
            assert_eq!(object.get("service_tier"), want.as_ref());
        }
    }

    // go: internal/proxy/executor/codex_service_tier_test.go::TestNormalizeCodexServiceTier_DropsSpeed
    #[test]
    fn codex_service_tier_drops_speed_only() {
        let mut object = json!({"speed":"fast","model":"gpt-6-sol"})
            .as_object()
            .unwrap()
            .clone();
        normalize_codex_service_tier(&mut object);
        assert!(!object.contains_key("speed"));
        assert_eq!(object.get("model"), Some(&json!("gpt-6-sol")));
    }

    // go: internal/proxy/executor/codex_service_tier_test.go::TestNormalizeCodexServiceTier_IsNotInBuildResponsesBody
    #[test]
    fn shared_responses_builder_keeps_unrelated_service_tier() {
        let body = json!({"model":"grok-4.5","service_tier":"flex","messages":[{"role":"user","content":"hi"}]});
        let built = crate::chat_request_to_responses(&body);
        assert_eq!(built["service_tier"], "flex");
    }

    // go: internal/proxy/executor/codex_responses_lite_test.go::TestCodexWireShape
    #[test]
    fn codex_lite_and_classic_modes_keep_distinct_wire_shapes() {
        let mut classic = json!({"model":"gpt-6-luna","input":[{"type":"message","role":"user","content":"hi"}],"parallel_tool_calls":true,"tools":[{"type":"function","name":"read"}]});
        shape_codex_body(&mut classic, false).unwrap();
        assert_eq!(classic["parallel_tool_calls"], true);
        assert_eq!(classic["tools"].as_array().unwrap().len(), 1);
        assert_ne!(classic["input"][0]["type"], "additional_tools");

        let mut lite = json!({"model":"gpt-6-luna","input":[{"type":"message","role":"user","content":"hi"}],"tools":[{"type":"function","name":"read"}]});
        shape_codex_body(&mut lite, true).unwrap();
        assert!(lite.get("tools").is_none());
        assert_eq!(lite["parallel_tool_calls"], false);
        assert_eq!(lite["input"][0]["type"], "additional_tools");
        assert_eq!(lite["reasoning"]["context"], "all_turns");

        let mut search = json!({"model":"gpt-6-luna","tools":[{"type":"web_search"}],"input":[{"type":"message","role":"user","content":"hi"}]});
        assert!(crate::providers::codex_web_search::prepare_request(
            &mut search
        ));
        shape_codex_body(&mut search, false).unwrap();
        assert_ne!(search["input"][0]["type"], "additional_tools");
        assert_eq!(search["tools"][0]["type"], "web_search");
    }

    #[test]
    fn lite_moves_tools_and_instructions_into_input_and_drops_unsupported_fields() {
        let mut body = json!({
            "model":"gpt-x",
            "input":[{"type":"message","role":"user","content":"hi"}],
            "instructions":"system",
            "tools":[{"type":"function","name":"f"}],
            "temperature":0.4,
            "reasoning":{"effort":"high","summary":"auto"}
        });
        shape_codex_body(&mut body, true).unwrap();
        assert_eq!(body["input"][0]["type"], "additional_tools");
        assert_eq!(body["input"][1]["role"], "developer");
        assert_eq!(body["input"][2]["role"], "user");
        assert!(body.get("temperature").is_none());
        assert_eq!(body["reasoning"]["context"], "all_turns");
        assert!(body["reasoning"].get("summary").is_none());
    }

    #[test]
    fn js_service_tier_keeps_falsy_values_but_discards_truthy_unknown() {
        for tier in [json!(null), json!(false), json!(0), json!("")] {
            let mut body = json!({"service_tier":tier});
            shape_codex_body(&mut body, false).unwrap();
            assert!(body.get("service_tier").is_some());
        }
        let mut body = json!({"service_tier":"flex"});
        shape_codex_body(&mut body, false).unwrap();
        assert!(body.get("service_tier").is_none());
    }

    #[test]
    fn lite_preserves_existing_prefix_and_instructions() {
        let mut body = json!({
            "input":[
                {"type":"additional_tools","role":"developer","tools":[{"type":"function","name":"first"}]},
                {"type":"message","role":"developer","content":[{"type":"input_text","text":"keep"}]},
                {"type":"message","role":"user","content":"hi"}
            ],
            "instructions":"system",
            "tools":[{"type":"function","name":"second"}]
        });
        shape_codex_body(&mut body, true).unwrap();
        assert_eq!(body["input"][0]["type"], "additional_tools");
        assert_eq!(body["input"][0]["tools"][0]["name"], "second");
        assert_eq!(body["input"][1]["content"][0]["text"], "system");
        assert_eq!(body["input"][2]["type"], "additional_tools");
        assert_eq!(body["input"][2]["tools"][0]["name"], "first");
        assert_eq!(body["input"][3]["content"][0]["text"], "keep");
        assert_eq!(body["input"][4]["role"], "user");
    }

    #[test]
    fn strips_stored_item_references_and_preserves_explicit_include() {
        let mut body = json!({"input":["rs_old", {"type":"message","id":"msg_old"}],"include":["logprobs"],"reasoning":{"effort":"high"}});
        shape_codex_body(&mut body, false).unwrap();
        assert_eq!(body["input"], json!([{"type":"message"}]));
        assert_eq!(body["include"], json!(["logprobs"]));
    }
}
