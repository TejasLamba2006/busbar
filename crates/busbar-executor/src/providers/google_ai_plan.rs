use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt;
use busbar_core::{ClientFormat, Error, Result};
use busbar_providers::registry::ProviderFormat;
use serde_json::{Value, json};

use crate::{ExecRequest, ExecResponse, Executor, OpenAiExecutor};

pub struct GoogleAiPlanExecutor;

#[async_trait]
impl Executor for GoogleAiPlanExecutor {
    async fn execute(&self, mut req: ExecRequest) -> Result<ExecResponse> {
        if req.client_format == ClientFormat::Claude {
            req.body = busbar_translator::claude::translate_claude_to_openai_request_for(
                &req.body,
                &req.provider,
                &req.model,
            );
        } else if req.client_format == ClientFormat::Responses {
            req.body = serde_json::from_slice(
                &busbar_translator::responses::responses_to_chat_request(&serde_json::to_vec(
                    &req.body,
                )?)?
                .body,
            )?;
        }
        req.body = gemini_to_interactions(&req.model, &req.body)?;
        let base = req
            .conn_data
            .get("baseUrl")
            .or_else(|| req.conn_data.get("base_url"))
            .and_then(Value::as_str)
            .unwrap_or("https://generativelanguage.googleapis.com/v1beta");
        let mut url = url::Url::parse(base)
            .map_err(|error| Error::bad_request(format!("invalid Google AI plan URL: {error}")))?;
        url.set_path(&format!(
            "{}/interactions:createPerUserQuota",
            url.path().trim_end_matches('/')
        ));
        req.upstream.url = url.to_string();
        req.upstream.format = ProviderFormat::OpenAi;
        req.upstream.auth_header = Some("Authorization".into());
        req.upstream.auth_scheme = busbar_providers::registry::AuthScheme::Bearer;
        req.upstream.headers.retain(|(name, _)| {
            !matches!(
                name.to_ascii_lowercase().as_str(),
                "x-goog-api-key" | "x-goog-user-project" | "dpop" | "authorization"
            )
        });
        req.upstream
            .headers
            .push(("User-Agent".into(), "opencode/2.5.1".into()));
        let wants_stream = req.stream;
        req.stream = true;
        req.body["stream"] = json!(true);
        req.body["store"] = json!(false);
        req.body["model"] = json!(clean_model(&req.model));
        req.client_format = ClientFormat::Chat;
        let retry_request = req.clone();
        let model = req.model.clone();
        let mut response = OpenAiExecutor.execute(req).await?;
        if response.status == 403
            && matches!(&response.body, crate::ExecBody::Buffered(body) if permission_propagation(body))
        {
            for delay in [2_u64, 4, 8, 15] {
                tokio::time::sleep(std::time::Duration::from_secs(delay)).await;
                response = OpenAiExecutor.execute(retry_request.clone()).await?;
                if response.status != 403
                    || !matches!(&response.body, crate::ExecBody::Buffered(body) if permission_propagation(body))
                {
                    break;
                }
            }
        }
        if !(200..300).contains(&response.status) {
            let crate::ExecBody::Buffered(body) = &response.body else {
                return Ok(response);
            };
            let classified = classify_status_error(response.status, body, &response.headers);
            response.status = classified.0;
            response.body = crate::ExecBody::Buffered(Bytes::from(serde_json::to_vec(
                &json!({"error":{"message":classified.1,"type":"upstream_error","code":classified.0}}),
            )?));
            return Ok(response);
        }
        if let crate::ExecBody::Buffered(body) = response.body {
            let folded = fold_nonstream(&body, clean_model(&model))?;
            let folded: Value = serde_json::from_slice(&folded)?;
            let response_body = if wants_stream {
                serde_json::to_vec(&folded)?
            } else {
                let (chat, usage) = busbar_translator::gemini::translate_gemini_response_to_openai(
                    &folded,
                    &busbar_translator::gemini::stores::NoStores,
                )?;
                response.metrics.set_usage(usage);
                serde_json::to_vec(&chat)?
            };
            response.body = crate::ExecBody::Buffered(Bytes::from(response_body));
        } else if let crate::ExecBody::Stream(mut stream) = response.body {
            let model = model.clone();
            if !wants_stream {
                let mut raw = Vec::new();
                while let Some(chunk) = stream.next().await {
                    raw.extend_from_slice(&chunk?);
                }
                let folded = fold_nonstream(&raw, clean_model(&model))?;
                let folded: Value = serde_json::from_slice(&folded)?;
                let (chat, usage) = busbar_translator::gemini::translate_gemini_response_to_openai(
                    &folded,
                    &busbar_translator::gemini::stores::NoStores,
                )?;
                response.metrics.set_usage(usage);
                response.body = crate::ExecBody::Buffered(Bytes::from(serde_json::to_vec(&chat)?));
                return Ok(response);
            }
            response.body = crate::ExecBody::Stream(Box::pin(async_stream::try_stream! {
                let mut parser = busbar_core::sse::SseParser::new();
                let mut fold = InteractionFold::new(clean_model(&model));
                while let Some(chunk) = stream.next().await {
                    for event in parser.push(&chunk?) {
                        if let Ok(parsed) = serde_json::from_str::<Value>(&event.data) {
                            let output = fold.feed(&parsed);
                            if let Some((status, body)) = fold.failure.take() { Err(Error::Upstream {status, body})?; }
                            if let Some(value) = output {
                                yield Bytes::from(format!("data: {}\n\n", value));
                            }
                        }
                    }
                }
                for event in parser.finish() {
                    if let Ok(parsed) = serde_json::from_str::<Value>(&event.data) {
                        let output = fold.feed(&parsed);
                        if let Some((status, body)) = fold.failure.take() { Err(Error::Upstream {status, body})?; }
                        if let Some(value) = output {
                            yield Bytes::from(format!("data: {}\n\n", value));
                        }
                    }
                }
                if !fold.completed { Err(Error::Upstream {status:502, body:"google-ai-plan: stream ended before the interaction completed".into()})?; }
                yield Bytes::from_static(b"data: [DONE]\n\n");
            }));
        }
        Ok(response)
    }
}

#[path = "google_ai_plan_response.rs"]
mod response;
use response::{InteractionFold, classify_status_error, fold_nonstream, permission_propagation};

const SKIP_THOUGHT_SIGNATURE: &str = "skip_thought_signature_validator";
pub(super) const PACKED_SIGNATURE_PREFIX: &str = "gaip1:";

fn gemini_to_interactions(model: &str, body: &Value) -> Result<Value> {
    let object = body
        .as_object()
        .ok_or_else(|| Error::bad_request("Google AI plan Gemini body must be an object"))?;
    let model = clean_model(model);
    let mut system_instruction = String::new();
    let mut input = Vec::new();
    if let Some(parts) = object
        .get("systemInstruction")
        .and_then(|value| value.get("parts"))
        .and_then(Value::as_array)
    {
        let text = parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .filter(|text| !text.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        system_instruction = text;
    }
    if let Some(turns) = object.get("contents").and_then(Value::as_array) {
        let mut call_sequence = 0;
        let mut unanswered: std::collections::HashMap<&str, std::collections::VecDeque<String>> =
            std::collections::HashMap::new();
        for turn in turns {
            let role = turn.get("role").and_then(Value::as_str).unwrap_or_default();
            let parts = turn
                .get("parts")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default();
            if role == "model" {
                let mut thoughts = Vec::new();
                let mut calls = Vec::new();
                let mut texts = Vec::new();
                for part in parts {
                    let signature = part
                        .get("thoughtSignature")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if let Some(call) = part.get("functionCall") {
                        let (preceding, own) = unpack_signature(signature);
                        thoughts.extend(
                            preceding
                                .into_iter()
                                .map(|signature| json!({"type":"thought","signature":signature})),
                        );
                        calls.push((call, own));
                    } else if part.get("thought").and_then(Value::as_bool) == Some(true)
                        || (part
                            .get("text")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .is_empty()
                            && !signature.is_empty())
                    {
                        if is_real_signature(signature) {
                            let mut thought = json!({"type":"thought","signature":signature});
                            if part.get("thought").and_then(Value::as_bool) == Some(true)
                                && let Some(text) = part
                                    .get("text")
                                    .and_then(Value::as_str)
                                    .filter(|text| !text.trim().is_empty())
                            {
                                thought["summary"] = json!([{"type":"text","text":text}]);
                            }
                            thoughts.push(thought);
                        }
                    } else if let Some(text) = part
                        .get("text")
                        .and_then(Value::as_str)
                        .filter(|text| !text.trim().is_empty())
                    {
                        texts.push(text);
                    }
                }
                let signed_turn = !thoughts.is_empty();
                input.extend(thoughts);
                if !texts.is_empty() {
                    input.push(json!({"type":"model_output","content":texts.into_iter().map(|text|json!({"type":"text","text":text})).collect::<Vec<_>>()}));
                }
                let mut signed_turn = signed_turn;
                for (call, own) in calls {
                    let name = call.get("name").and_then(Value::as_str).unwrap_or_default();
                    let id = call
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|id| !id.is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| {
                            call_sequence += 1;
                            format!("call_{call_sequence}")
                        });
                    let signature = if own.is_empty() && !signed_turn {
                        SKIP_THOUGHT_SIGNATURE
                    } else {
                        own
                    };
                    signed_turn |= !own.is_empty();
                    if call
                        .get("id")
                        .and_then(Value::as_str)
                        .is_none_or(str::is_empty)
                    {
                        unanswered.entry(name).or_default().push_back(id.clone());
                    }
                    let mut function_call = json!({"type":"function_call","id":id,"name":call.get("name"),"arguments":call.get("args").filter(|args|args.is_object()).cloned().unwrap_or_else(||json!({}))});
                    if !signature.is_empty() {
                        function_call["signature"] = json!(signature);
                    }
                    input.push(function_call);
                }
                continue;
            }
            let mut content = Vec::new();
            for part in parts {
                if let Some(text) = part
                    .get("text")
                    .and_then(Value::as_str)
                    .filter(|text| !text.trim().is_empty())
                {
                    content.push(json!({"type":"text","text":text}));
                }
                for (key, kind) in [("inlineData", "inline"), ("fileData", "file")] {
                    let Some(data) = part.get(key) else { continue };
                    let mime = data
                        .get("mimeType")
                        .and_then(Value::as_str)
                        .filter(|mime| !mime.is_empty())
                        .unwrap_or("application/octet-stream");
                    let media_kind = mime
                        .split_once('/')
                        .map(|(kind, _)| kind)
                        .filter(|kind| matches!(*kind, "image" | "audio" | "video"))
                        .unwrap_or("document");
                    let mut media = json!({"type":media_kind,"mime_type":mime});
                    if kind == "inline" {
                        if let Some(data) = data.get("data") {
                            media["data"] = data.clone();
                        }
                    } else if let Some(uri) = data.get("fileUri") {
                        media["uri"] = uri.clone();
                    }
                    content.push(media);
                }
                if let Some(call) = part.get("functionResponse") {
                    if !content.is_empty() {
                        input.push(
                            json!({"type":"user_input","content":std::mem::take(&mut content)}),
                        );
                    }
                    let name = call.get("name").and_then(Value::as_str).unwrap_or_default();
                    let call_id = call
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|id| !id.is_empty())
                        .map(str::to_owned)
                        .or_else(|| {
                            unanswered
                                .get_mut(name)
                                .and_then(std::collections::VecDeque::pop_front)
                        })
                        .unwrap_or_else(|| {
                            call_sequence += 1;
                            format!("call_{call_sequence}")
                        });
                    let result = call
                        .get("response")
                        .and_then(|value| value.get("result"))
                        .cloned()
                        .unwrap_or(Value::Null);
                    input.push(json!({"type":"function_result","call_id":call_id,"name":call.get("name"),"result":flatten_result(result),"is_error":false}));
                }
            }
            if !content.is_empty() {
                input.push(json!({"type":"user_input","content":content}));
            }
        }
    }
    let mut out =
        json!({"model":model,"input":input,"stream":true,"store":false,"generation_config":{}});
    if !system_instruction.is_empty() {
        out["system_instruction"] = json!(system_instruction);
    }
    if let Some(generation) = object.get("generationConfig")
        && let Some(config) = out
            .get_mut("generation_config")
            .and_then(Value::as_object_mut)
    {
        for (source, target) in [
            ("maxOutputTokens", "max_output_tokens"),
            ("temperature", "temperature"),
            ("topP", "top_p"),
            ("stopSequences", "stop_sequences"),
        ] {
            if let Some(value) = generation.get(source) {
                config.insert(target.into(), value.clone());
            }
        }
        if let Some(thinking) = generation.get("thinkingConfig") {
            if let Some(level) = thinking.get("thinkingLevel").and_then(Value::as_str) {
                config.insert("thinking_level".into(), json!(level.to_ascii_lowercase()));
            }
            if thinking
                .get("includeThoughts")
                .and_then(Value::as_bool)
                .unwrap_or(true)
            {
                config.insert("thinking_summaries".into(), json!("auto"));
            }
        }
    }
    if let Some(function_config) = object
        .get("toolConfig")
        .and_then(|config| config.get("functionCallingConfig"))
    {
        let mode = function_config
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_ascii_lowercase();
        let choice = match mode.as_str() {
            "none" => Some(json!("none")),
            "any" => {
                let names = function_config
                    .get("allowedFunctionNames")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .filter(|name| !name.is_empty())
                    .collect::<Vec<_>>();
                if names.is_empty() {
                    Some(json!("any"))
                } else {
                    Some(json!({"allowed_tools":{"mode":"any","tools":names}}))
                }
            }
            _ => None,
        };
        if let Some(choice) = choice {
            out["generation_config"]["tool_choice"] = choice;
        }
    }
    if let Some(tools) = object.get("tools").and_then(Value::as_array) {
        let declarations = tools
            .iter()
            .filter_map(|tool| tool.get("functionDeclarations").and_then(Value::as_array))
            .flatten()
            .map(|tool| {
                let mut declaration = json!({"type":"function","name":tool.get("name")});
                if let Some(description) = tool
                    .get("description")
                    .and_then(Value::as_str)
                    .filter(|description| !description.is_empty())
                {
                    declaration["description"] = json!(description);
                }
                declaration["parameters"] = tool
                    .get("parameters")
                    .filter(|parameters| !parameters.is_null())
                    .cloned()
                    .unwrap_or_else(|| json!({"type":"object","properties":{}}));
                declaration
            })
            .collect::<Vec<_>>();
        if !declarations.is_empty() {
            out["tools"] = json!(declarations);
        }
    }
    Ok(out)
}

fn clean_model(model: &str) -> &str {
    let model = model.strip_prefix("models/").unwrap_or(model);
    let model = model.split_once('/').map_or(model, |(_, model)| model);
    model.split_once('(').map_or(model, |(model, _)| model)
}

fn is_real_signature(signature: &str) -> bool {
    !signature.is_empty()
        && signature != SKIP_THOUGHT_SIGNATURE
        && signature != busbar_translator::gemini::DEFAULT_THINKING_SIGNATURE
        && !signature.starts_with(PACKED_SIGNATURE_PREFIX)
}

fn unpack_signature(signature: &str) -> (Vec<&str>, &str) {
    let Some(packed) = signature.strip_prefix(PACKED_SIGNATURE_PREFIX) else {
        return if is_real_signature(signature) {
            (Vec::new(), signature)
        } else {
            (Vec::new(), "")
        };
    };
    let (thoughts, own) = packed.split_once(':').unwrap_or(("", ""));
    (
        thoughts
            .split(',')
            .filter(|thought| is_real_signature(thought))
            .collect(),
        if is_real_signature(own) { own } else { "" },
    )
}

fn flatten_result(mut result: Value) -> Value {
    while let Some(object) = result.as_object() {
        if object.len() != 1 {
            break;
        }
        let Some(next) = object.get("result").filter(|next| !next.is_null()) else {
            break;
        };
        result = next.clone();
    }
    result
}

#[cfg(test)]
#[path = "p1_google_ai_plan.rs"]
mod p1_google_ai_plan;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interactions_body_keeps_request_contract() {
        let body = json!({
            "systemInstruction":{"parts":[{"text":"be terse"}]},
            "contents":[
                {"role":"user","parts":[{"text":"what is in this image"},{"inlineData":{"mimeType":"image/png","data":"AAA="}},{"fileData":{"mimeType":"application/pdf","fileUri":"https://example.com/a.pdf"}},{"inlineData":{"mimeType":"audio/ogg","data":"BBB="}}]},
                {"role":"model","parts":[{"text":"partial answer"},{"functionCall":{"id":"call_1","name":"lookup","args":{"q":"weather"}},"thoughtSignature":"gaip1:signed-thought:call-own"}]},
                {"role":"user","parts":[{"functionResponse":{"id":"call_1","name":"lookup","response":{"result":{"result":"sunny"}}}}]}
            ],
            "tools":[{"functionDeclarations":[{"name":"lookup","description":"look it up","parameters":{"type":"object"}}]}],
            "toolConfig":{"functionCallingConfig":{"mode":"ANY","allowedFunctionNames":["lookup"]}},
            "generationConfig":{"thinkingConfig":{"thinkingLevel":"HIGH","includeThoughts":true},"maxOutputTokens":2048,"temperature":0.5,"topP":0.9,"stopSequences":["END"]}
        });
        let result = gemini_to_interactions("google/gemini-pro", &body).unwrap();
        assert_eq!(result["model"], "gemini-pro");
        assert_eq!(result["store"], false);
        assert_eq!(result["system_instruction"], "be terse");
        assert_eq!(result["input"][0]["type"], "user_input");
        assert_eq!(result["input"][0]["content"][1]["type"], "image");
        assert_eq!(result["input"][0]["content"][2]["type"], "document");
        assert_eq!(result["input"][0]["content"][3]["type"], "audio");
        assert_eq!(result["input"][1]["type"], "thought");
        assert_eq!(result["input"][2]["type"], "model_output");
        assert_eq!(result["input"][3]["type"], "function_call");
        assert_eq!(result["input"][3]["signature"], "call-own");
        assert_eq!(result["input"][4]["result"], "sunny");
        assert_eq!(result["generation_config"]["thinking_level"], "high");
        assert_eq!(result["generation_config"]["thinking_summaries"], "auto");
        assert_eq!(
            result["generation_config"]["tool_choice"]["allowed_tools"]["tools"][0],
            "lookup"
        );
    }

    #[test]
    fn strips_placeholder_signatures_and_flattens_tool_results() {
        assert_eq!(unpack_signature(SKIP_THOUGHT_SIGNATURE), (Vec::new(), ""));
        assert_eq!(
            flatten_result(json!({"result":{"result":"ok"}})),
            json!("ok")
        );
    }
}
