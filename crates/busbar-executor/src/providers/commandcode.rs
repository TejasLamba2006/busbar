use async_trait::async_trait;
use bytes::Bytes;
use busbar_core::{ClientFormat, Error, Result};
use serde_json::{Value, json};

#[path = "commandcode_identity.rs"]
mod commandcode_identity;

use crate::{
    ClaudeExecutor, ExecBody, ExecMetrics, ExecRequest, ExecResponse, Executor, OpenAiExecutor,
    ResponsesExecutor, shared_http_pool,
};

pub struct CommandCodeExecutor;

#[async_trait]
impl Executor for CommandCodeExecutor {
    async fn execute(&self, mut req: ExecRequest) -> Result<ExecResponse> {
        let base = req
            .conn_data
            .get("baseUrl")
            .and_then(Value::as_str)
            .unwrap_or(&req.upstream.url);
        if req.provider == "commandcode-goat" {
            let model = goat_model(&req.body, &req.model);
            if model.is_empty() {
                return Err(Error::bad_request("ForwardCommandcodeGoat: missing model"));
            }
            // Go `ForwardCommandcodeGoat`: a Messages or Responses client stays on its own wire
            // when the model's lanes include it, whichever lane the catalogue prefers.
            let mut target = busbar_providers::models::commandcode_goat_target(&model);
            match req.client_format {
                ClientFormat::Claude
                    if super::opencode_forward::serves_messages_endpoint("commandcode-goat", &model) =>
                {
                    target = busbar_providers::models::WireFormat::Claude;
                }
                ClientFormat::Responses
                    if busbar_providers::models::get_model_formats("commandcode-goat", &model).is_some_and(
                        |formats| formats.supports_format(busbar_providers::models::WireFormat::OpenAiResponses),
                    ) =>
                {
                    target = busbar_providers::models::WireFormat::OpenAiResponses;
                }
                _ => {}
            }
            let path = match target {
                busbar_providers::models::WireFormat::Claude => {
                    ("/messages", busbar_providers::registry::ProviderFormat::Claude)
                }
                busbar_providers::models::WireFormat::OpenAiResponses => (
                    "/responses",
                    busbar_providers::registry::ProviderFormat::OpenAiResponses,
                ),
                _ => (
                    "/chat/completions",
                    busbar_providers::registry::ProviderFormat::OpenAi,
                ),
            };
            let mut url = url::Url::parse(base).map_err(|error| {
                Error::bad_request(format!("invalid Command Code base URL: {error}"))
            })?;
            let url_path = url.path();
            let prefix = ["/chat/completions", "/responses", "/messages"]
                .iter()
                .find_map(|ending| url_path.strip_suffix(ending))
                .unwrap_or(url_path);
            url.set_path(&format!(
                "{}/{}",
                prefix.trim_end_matches('/'),
                path.0.trim_start_matches('/')
            ));
            req.upstream.url = url.to_string();
            req.upstream.format = path.1;
            let dial = goat_dial_headers(
                path.1 == busbar_providers::registry::ProviderFormat::Claude,
                &req.upstream.headers,
                &req.body,
                &req.session_id,
                &req.connection_id,
            );
            req.upstream
                .headers
                .retain(|(name, _)| !dial.iter().any(|(added, _)| added.eq_ignore_ascii_case(name)));
            req.upstream.headers.extend(dial);
            if goat_zdr(&req.conn_data) {
                req.upstream.headers.push(("x-cmd-zdr".into(), "1".into()));
            }
            req.upstream.auth_header = Some("Authorization".into());
            req.upstream.auth_scheme = busbar_providers::registry::AuthScheme::Bearer;
            req.body["model"] = json!(model);
            if path.1 == busbar_providers::registry::ProviderFormat::OpenAiResponses {
                if req.client_format != ClientFormat::Responses {
                    req.body = crate::chat_request_to_responses(&req.body);
                }
                req.body["model"] = json!(model);
                return ResponsesExecutor.execute(req).await;
            }
            if path.1 == busbar_providers::registry::ProviderFormat::Claude {
                if req.client_format != ClientFormat::Claude {
                    req.body = busbar_translator::claude::translate_openai_to_claude_request(&req.body);
                }
                req.body["model"] = json!(model);
                return ClaudeExecutor.execute(req).await;
            }
            return OpenAiExecutor.execute(req).await;
        }
        let go = req.provider == "commandcode-go";
        let path = if go { "/v1/generate" } else { "/alpha/generate" };
        let mut url = url::Url::parse(base)
            .map_err(|error| Error::bad_request(format!("invalid Command Code URL: {error}")))?;
        url.set_path(path);
        req.upstream.url = url.to_string();
        req.upstream.format = busbar_providers::registry::ProviderFormat::OpenAi;
        let model = req
            .body
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or(&req.model)
            .to_owned();
        let session =
            commandcode_identity::session_key(&req.body, &req.session_id, &req.connection_id);
        if req.client_format == ClientFormat::Claude {
            req.body = busbar_translator::claude::translate_claude_to_openai_request_for(
                &req.body,
                &req.provider,
                &model,
            );
        } else if req.client_format == ClientFormat::Responses {
            req.body = serde_json::from_slice(
                &busbar_translator::responses::responses_to_chat_request(&serde_json::to_vec(
                    &req.body,
                )?)?
                .body,
            )?;
        }
        req.body = build_commandcode_body(&req.body, &model, &session)?;
        // Go `forwardCommandcodeOnce` / `setCommandCodeGoHeaders`: the CLI identity the lane
        // dials with, beneath anything the connection configures. x-session-id mirrors the
        // body's threadId, as the official CLI does.
        let thread = req.body["threadId"].as_str().unwrap_or_default().to_owned();
        for (name, value) in cli_identity_headers(go, &thread) {
            default_header(&mut req.upstream.headers, name, &value);
        }
        let client_stream = req.stream;
        req.upstream
            .headers
            .retain(|(name, _)| !name.eq_ignore_ascii_case("accept"));
        req.upstream
            .headers
            .push(("Accept".into(), "text/event-stream".into()));
        req.stream = true;
        // Go `isCommandcodeRetryable`: a 502/503/504 answer, or a non-stream fold that found no
        // completion (Go `handleCommandcodeNonStream`, a 502), is retried twice with a linear backoff.
        let mut attempt = 0;
        loop {
            let result = match execute_commandcode(&req).await {
                Ok(response) if !client_stream => fold_non_stream(response).await,
                other => other,
            };
            let retryable = match &result {
                Ok(response) => matches!(response.status, 502..=504),
                Err(Error::Upstream { status, .. }) => matches!(status, 502..=504),
                Err(_) => false,
            };
            if attempt >= commandcode_identity::MAX_RETRIES || !retryable {
                return result;
            }
            attempt += 1;
            tokio::time::sleep(retry_backoff(attempt)).await;
        }
    }
}

/// Folds the NDJSON-turned-SSE relay of a `stream:false` request into one `chat.completion`, held to
/// the same answer checks as every buffered reply (Go `handleCommandcodeNonStream`, `jsonResponse`).
async fn fold_non_stream(mut response: ExecResponse) -> Result<ExecResponse> {
    if let ExecBody::Stream(mut stream) = response.body {
        use futures::StreamExt;
        let mut output = Vec::new();
        while let Some(chunk) = stream.next().await {
            output.extend_from_slice(&chunk?);
        }
        let completion = super::codebuddy::sse_to_openai_json(&output).ok_or_else(|| Error::Upstream {
            status: 502,
            body: crate::peek::NO_COMPLETION.into(),
        })?;
        let folded = serde_json::to_vec(&completion)?;
        match crate::anti_flaky::zero_content_probe() {
            Some(can_fallback) if crate::anti_flaky::is_flaky_response(&folded) => {
                if can_fallback {
                    return Err(Error::Upstream {
                        status: 502,
                        body: crate::anti_flaky::flaky_failure_body(crate::anti_flaky::flaky_response_reason(&folded)),
                    });
                }
            }
            _ => {
                if let Some((status, body)) = crate::completion::empty_upstream_error(&folded) {
                    return Err(Error::Upstream { status, body });
                }
            }
        }
        response.body = ExecBody::Buffered(Bytes::from(folded));
    }
    Ok(response)
}

/// Status and message of a CommandCode `error` stream event (Go `ParseCommandCodeError`): an explicit
/// 4xx/5xx code wins; a default 503 is re-mapped from well-known words in the message.
pub(crate) fn parse_commandcode_error(event: &Value) -> (u16, String) {
    let valid = |value: Option<&Value>| {
        value
            .and_then(Value::as_f64)
            .filter(|code| (400.0..=599.0).contains(code))
            .map(|code| code as u16)
    };
    let mut message = "CommandCode upstream error".to_owned();
    let mut status = 503;
    match event.get("error") {
        Some(Value::Object(error)) => {
            if let Some(text) = error.get("message").and_then(Value::as_str).filter(|text| !text.is_empty()) {
                message = text.to_owned();
            }
            if let Some(code) = valid(error.get("statusCode")).or_else(|| valid(error.get("status"))) {
                status = code;
            }
        }
        Some(Value::String(text)) if !text.is_empty() => message = text.clone(),
        Some(_) => {}
        None => {
            if let Some(text) = event.get("message").and_then(Value::as_str).filter(|text| !text.is_empty()) {
                message = text.to_owned();
            }
        }
    }
    if let Some(code) = valid(event.get("statusCode")) {
        status = code;
    }
    if status == 503 {
        let lower = message.to_lowercase();
        let has = |words: &[&str]| words.iter().any(|word| lower.contains(word));
        status = if has(&["rate limit", "too many requests"]) {
            429
        } else if has(&["unauthorized", "invalid api key", "authentication"]) {
            401
        } else if has(&["payment required", "billing"]) {
            402
        } else if has(&["quota", "forbidden", "permission"]) {
            403
        } else if has(&["not found"]) {
            404
        } else {
            503
        };
    }
    (status, message)
}

fn commandcode_usage(usage: &Value) -> Value {
    let number = |value: Option<&Value>| -> u64 {
        value
            .and_then(Value::as_u64)
            .or_else(|| {
                value
                    .and_then(Value::as_f64)
                    .filter(|number| *number >= 0.0 && number.fract() == 0.0)
                    .map(|number| number as u64)
            })
            .unwrap_or_default()
    };
    // Go `commandcodeTokenField`: the AI SDK names first, the older spellings second; absent stays absent.
    let present = |keys: [&str; 2]| keys.into_iter().find_map(|key| usage.get(key).filter(|v| v.is_number()));
    let details = usage.get("inputTokenDetails");
    let nested_read = number(details.and_then(|details| details.get("cacheReadTokens")));
    let nested_write = number(details.and_then(|details| details.get("cacheWriteTokens")));
    let cached = if nested_read > 0 {
        nested_read
    } else {
        number(usage.get("cachedInputTokens"))
    };
    let mut result = json!({});
    if let Some(input) = present(["inputTokens", "promptTokens"]) {
        result["prompt_tokens"] = json!(number(Some(input)));
    }
    if let Some(output) = present(["outputTokens", "completionTokens"]) {
        result["completion_tokens"] = json!(number(Some(output)));
    }
    if cached > 0 {
        result["prompt_tokens_details"] = json!({"cached_tokens":cached});
    }
    if nested_write > 0 {
        result["cache_creation_input_tokens"] = json!(nested_write);
    }
    let reasoning = number(usage.get("reasoningTokens"));
    if reasoning > 0 {
        result["completion_tokens_details"] = json!({"reasoning_tokens":reasoning});
    }
    // Prompt tokens stay the upstream's own input count: the cache counters ride beside it, and
    // the total is the upstream's own unless it sent none.
    if result.as_object().is_some_and(|fields| !fields.is_empty()) {
        let total = usage.get("totalTokens").filter(|v| v.is_number()).map_or_else(
            || {
                result["prompt_tokens"].as_u64().unwrap_or_default()
                    + result["completion_tokens"].as_u64().unwrap_or_default()
            },
            |total| number(Some(total)),
        );
        result["total_tokens"] = json!(total);
    }
    result
}

#[derive(Default)]
struct CommandcodeStreamState {
    id: String,
    model: String,
    index: usize,
    tool_index: usize,
    tools: std::collections::HashMap<String, usize>,
    output_len: usize,
    finish_reason: Option<String>,
    usage: Option<Value>,
    error_event: Option<Value>,
    finished: bool,
}

/// The CLI version the `commandcode-go` lane reports (Go `commandCodeGoCLIVersion`).
pub(crate) const COMMANDCODE_GO_CLI_VERSION: &str = "1.96.2";

/// One step of the retry backoff in milliseconds (Go `time.Duration(attempt+1) * time.Second`);
/// tests shrink it.
pub(crate) static RETRY_STEP_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1000);

fn retry_backoff(attempt: usize) -> std::time::Duration {
    std::time::Duration::from_millis(
        RETRY_STEP_MS.load(std::sync::atomic::Ordering::Relaxed) * attempt as u64,
    )
}

/// Go `setCommandCodeGoHeaders` and the plain lane's equivalents: the CLI identity the lane dials
/// with (the bearer key travels separately). No session id means no `x-session-id` at all, since an
/// empty header would look like a session upstream.
fn cli_identity_headers(go: bool, thread: &str) -> Vec<(&'static str, String)> {
    let mut headers = Vec::new();
    if !thread.is_empty() {
        headers.push(("x-session-id", thread.to_owned()));
    }
    headers.push(("x-project-slug", commandcode_identity::PROJECT_SLUG.clone()));
    headers.push(("User-Agent", "cli".to_owned()));
    let version = if go { COMMANDCODE_GO_CLI_VERSION } else { "1.96.1" };
    headers.push(("x-command-code-version", version.to_owned()));
    headers.push(("x-cli-environment", "production".to_owned()));
    if !go {
        headers.push(("x-cli-surface", "cli".to_owned()));
    }
    headers.push(("x-taste-learning", "false".to_owned()));
    headers
}

/// Adds `name` unless the headers already carry it: configured values beat the identity defaults.
fn default_header(headers: &mut Vec<(String, String)>, name: &str, value: &str) {
    if !headers.iter().any(|(existing, _)| existing.eq_ignore_ascii_case(name)) {
        headers.push((name.to_owned(), value.to_owned()));
    }
}

async fn execute_commandcode(req: &ExecRequest) -> Result<ExecResponse> {
    let url = req.upstream.url.clone();
    let client = shared_http_pool()
        .egress_client(req.proxy_url.as_deref(), "rustls", &url, &req.conn_data)
        .await?;
    let mut request = client.post(&url).json(&req.body);
    if let Some(name) = &req.upstream.auth_header {
        request = request.header(
            name,
            match req.upstream.auth_scheme {
                busbar_providers::registry::AuthScheme::Bearer => format!("Bearer {}", req.credential),
                busbar_providers::registry::AuthScheme::Raw => req.credential.clone(),
            },
        );
    }
    let mut headers = http::HeaderMap::new();
    for (name, value) in &req.upstream.headers {
        let name = http::header::HeaderName::from_bytes(name.as_bytes())
            .map_err(|error| Error::bad_request(error.to_string()))?;
        let value = http::header::HeaderValue::from_str(value)
            .map_err(|error| Error::bad_request(error.to_string()))?;
        headers.insert(name, value);
    }
    request = request.headers(headers);
    let response = request
        .send()
        .await
        .map_err(|error| Error::Transport(error.to_string()))?;
    let status = response.status().as_u16();
    let response_headers = response.headers().clone();
    let metrics = std::sync::Arc::new(ExecMetrics::default());
    if !(200..300).contains(&status) {
        let body = response
            .bytes()
            .await
            .map_err(|error| Error::Transport(error.to_string()))?;
        return Ok(ExecResponse {
            status,
            headers: response_headers,
            body: ExecBody::Buffered(body),
            metrics,
        });
    }
    Ok(ExecResponse {
        status,
        headers: response_headers,
        body: ExecBody::Stream(commandcode_stream(
            futures::StreamExt::map(response.bytes_stream(), |chunk| {
                chunk.map_err(|error| Error::Transport(error.to_string()))
            }),
            req.model.clone(),
            metrics.clone(),
            req.started,
        )),
        metrics,
    })
}

/// The longest NDJSON frame relayed, the shared SSE ceiling (Go `scanner.Buffer(.., 10 MiB)`).
const MAX_FRAME: usize = 10 * 1024 * 1024;

/// Go `handleCommandcodeStream`: Command Code's NDJSON frames become OpenAI chat chunks. A frame
/// past [`MAX_FRAME`] is refused rather than buffered without limit: the answer so far is closed
/// with a finish chunk and `[DONE]`, then the stream fails.
fn commandcode_stream(
    mut stream: impl futures::Stream<Item = Result<Bytes>> + Unpin + Send + 'static,
    model: String,
    stream_metrics: std::sync::Arc<ExecMetrics>,
    started: std::time::Instant,
) -> crate::ByteStream {
    let output = async_stream::try_stream! {
        use futures::StreamExt;
        let mut oversized = false;
        let mut pending = Vec::<u8>::new();
        let mut state = CommandcodeStreamState { model, ..Default::default() };
        'frames: while let Some(chunk) = stream.next().await {
            pending.extend_from_slice(&chunk?);
            while let Some(end) = pending.iter().position(|byte| *byte == b'\n') {
                if end >= MAX_FRAME {
                    oversized = true;
                    break 'frames;
                }
                let mut line = pending.drain(..=end).collect::<Vec<_>>();
                if line.last() == Some(&b'\n') { line.pop(); }
                if line.last() == Some(&b'\r') { line.pop(); }
                let line = line.strip_prefix(b"data:").unwrap_or(&line);
                let line = line.strip_prefix(b" ").unwrap_or(line);
                if line.is_empty() || line == b"[DONE]" { continue; }
                let Ok(event) = serde_json::from_slice::<Value>(line) else { continue; };
                let kind = event.get("type").and_then(Value::as_str).unwrap_or("");
                if kind == "error" {
                    commandcode_event(&event, &mut state);
                    let (error_status, message) = parse_commandcode_error(&event);
                    yield crate::sse_error::build_stream_error(error_status, &message, crate::sse_error::StreamErrorFormat::OpenAi);
                    return;
                }
                for chunk in commandcode_event(&event, &mut state) {
                    stream_metrics.mark_ttft(started);
                    if let Some(usage) = &state.usage {
                        stream_metrics.set_usage(busbar_translator::claude::parse_openai_usage(&commandcode_usage(usage)));
                    }
                    yield Bytes::from(format!("data: {chunk}\n\n"));
                }
            }
            if pending.len() >= MAX_FRAME {
                oversized = true;
                break;
            }
        }
                if !oversized
                    && !pending.is_empty()
                    && let Ok(event) = serde_json::from_slice::<Value>(&pending)
                {
                    for chunk in commandcode_event(&event, &mut state) {
                        yield Bytes::from(format!("data: {chunk}\n\n"));
                    }
                }
        if !state.finished {
            let finish = serde_json::to_string(&json!({"id":state.id,"object":"chat.completion.chunk","model":state.model,"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}))?;
            yield Bytes::from(format!("data: {finish}\n\n"));
        }
        yield Bytes::from_static(b"data: [DONE]\n\n");
        if let Some(usage) = state.usage {
            stream_metrics.set_usage(busbar_translator::claude::parse_openai_usage(&commandcode_usage(&usage)));
        }
        if oversized {
            Err(Error::Transport("commandcode: upstream frame exceeds the 10 MiB limit".into()))?;
        }
    };
    Box::pin(output)
}

fn build_commandcode_chunk(
    state: &CommandcodeStreamState,
    delta: Value,
    finish_reason: Option<&str>,
) -> Value {
    let mut chunk = json!({
        "id": state.id,
        "object": "chat.completion.chunk",
        "model": state.model,
        "choices": [{"index": 0, "delta": delta}],
    });
    if let Some(reason) = finish_reason {
        chunk["choices"][0]["finish_reason"] = json!(reason);
    }
    chunk
}
fn commandcode_event(event: &Value, state: &mut CommandcodeStreamState) -> Vec<String> {
    let kind = event.get("type").and_then(Value::as_str).unwrap_or("");
    let mut result = Vec::new();
    let mut delta = json!({});
    match kind {
        "text-delta" => {
            let text = event
                .get("text")
                .or_else(|| event.get("delta"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if text.is_empty() {
                return result;
            }
            state.output_len += text.len();
            delta["content"] = json!(text);
        }
        "reasoning-delta" => {
            let text = event.get("text").and_then(Value::as_str).unwrap_or("");
            if text.is_empty() {
                return result;
            }
            delta["reasoning_content"] = json!(text);
        }
        "tool-input-start" => {
            let id = event
                .get("id")
                .or_else(|| event.get("toolCallId"))
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("call_{}", state.tool_index));
            let index = *state.tools.entry(id.clone()).or_insert_with(|| {
                let index = state.tool_index;
                state.tool_index += 1;
                index
            });
            delta["tool_calls"] = json!([{"index":index,"id":id,"type":"function","function":{"name":event.get("toolName").and_then(Value::as_str).unwrap_or(""),"arguments":""}}]);
        }
        "tool-input-delta" => {
            let id = event
                .get("id")
                .or_else(|| event.get("toolCallId"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let Some(index) = state.tools.get(id) else {
                return result;
            };
            delta["tool_calls"] = json!([{"index":index,"id":id,"function":{"arguments":event.get("delta").and_then(Value::as_str).unwrap_or("")}}]);
        }
        "tool-call" => {
            let id = event
                .get("toolCallId")
                .and_then(Value::as_str)
                .unwrap_or("");
            if id.is_empty() || state.tools.contains_key(id) {
                return result;
            }
            let index = state.tool_index;
            state.tool_index += 1;
            state.tools.insert(id.to_owned(), index);
            delta["tool_calls"] = json!([{"index":index,"id":id,"type":"function","function":{"name":event.get("toolName").and_then(Value::as_str).unwrap_or(""),"arguments":event.get("input").map(|value| if value.is_string(){value.as_str().unwrap_or("").to_owned()} else {value.to_string()}).unwrap_or_else(||"{}".into())}}]);
        }
        "finish-step" => {
            state.finish_reason = event
                .get("finishReason")
                .and_then(Value::as_str)
                .map(commandcode_finish_reason);
            state.usage = event.get("usage").cloned();
            return result;
        }
        "error" => {
            state.error_event = Some(event.clone());
            state.finished = true;
            return result;
        }
        "finish" => {
            state.finished = true;
            let reason = state
                .finish_reason
                .clone()
                .or_else(|| {
                    event
                        .get("finishReason")
                        .and_then(Value::as_str)
                        .map(commandcode_finish_reason)
                })
                .unwrap_or_else(|| "stop".into());
            state.usage = event.get("totalUsage").cloned().or(state.usage.clone());
            let mut chunk = build_commandcode_chunk(state, json!({}), Some(&reason));
            if let Some(usage) = state.usage.as_ref().map(commandcode_usage)
                && usage.as_object().is_some_and(|fields| !fields.is_empty())
            {
                chunk["usage"] = usage;
            }
            result.push(chunk.to_string());
            return result;
        }
        _ => return result,
    }
    if state.index == 0 {
        delta["role"] = json!("assistant");
    }
    state.index += 1;
    state.id = if state.id.is_empty() {
        format!("chatcmpl-{}", uuid::Uuid::new_v4())
    } else {
        state.id.clone()
    };
    result.push(build_commandcode_chunk(state, delta, None).to_string());
    result
}

fn commandcode_finish_reason(reason: &str) -> String {
    match reason {
        "tool-calls" | "tool_use" => "tool_calls".into(),
        "content-filter" => "content_filter".into(),
        "error" | "" => "stop".into(),
        other => other.to_owned(),
    }
}

fn valid_session_header(id: &str) -> bool {
    !id.is_empty()
        && id != "null"
        && id != "undefined"
        && id.len() <= 256
        && id.bytes().all(|byte| (b' '..=b'~').contains(&byte))
}

/// Go `commandcodeGoatModel`: the id the upstream published, without the provider prefix a caller
/// may have typed or the thinking suffix. The body's model wins over the request's.
fn goat_model(body: &Value, fallback: &str) -> String {
    let model = body.get("model").and_then(Value::as_str).unwrap_or(fallback);
    super::opencode_forward::strip_prefix(model, &["commandcode-goat", "cmc-goat"])
}

/// Go `commandcodeGoatZDR`: the connection's zero-data-retention opt-in, read from
/// `providerSpecificData` as a bool, `"true"`/`"1"`, or a non-zero number.
fn goat_zdr(conn_data: &serde_json::Map<String, Value>) -> bool {
    match conn_data.get("zdr") {
        Some(Value::Bool(enabled)) => *enabled,
        Some(Value::String(text)) => text.trim().eq_ignore_ascii_case("true") || text == "1",
        Some(Value::Number(number)) => number.as_f64().is_some_and(|number| number != 0.0),
        _ => false,
    }
}

/// Go `commandcodeGoatDial`'s header rules for one lane request: `/messages` defaults
/// `anthropic-version`, and `CommandCode-Session-Id` carries the conversation id (the caller's
/// valid session, else a UUID derived from the body), never an account-wide or per-request one.
/// An invalid id is omitted rather than sent.
fn goat_dial_headers(
    messages_lane: bool,
    existing: &[(String, String)],
    body: &Value,
    session_id: &str,
    connection_id: &str,
) -> Vec<(String, String)> {
    let mut added = Vec::new();
    if messages_lane
        && !existing
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("anthropic-version"))
    {
        added.push(("anthropic-version".to_owned(), "2023-06-01".to_owned()));
    }
    let id = if valid_session_header(session_id) {
        session_id.to_owned()
    } else {
        // Body-derived keys can hold NUL bytes or exceed 256 chars: a UUID is always valid ASCII.
        let key = commandcode_identity::session_key(body, "", connection_id);
        if key.is_empty() { String::new() } else { commandcode_identity::session_uuid(&key) }
    };
    if valid_session_header(&id) {
        added.push(("CommandCode-Session-Id".to_owned(), id));
    }
    added
}

/// Go `sanitizeCommandcodeGoatChatBody`: the Provider API rejects null, missing or empty content on
/// user and system turns (tool turns accept `""`), foreign block types must be plain text, and the
/// OpenAI `reasoning_effort: "none"` answers 400 (its own `"off"` is refused by models that cannot
/// turn thinking off), so `"none"` is dropped and the model runs at its default. Reports whether
/// the body changed.
// shortcut: the live catalog does not say which models accept "off"; send "off" per model once it does.
pub(crate) fn sanitize_goat_chat_body(body: &mut Value) -> bool {
    let Some(request) = body.as_object_mut() else {
        return false;
    };
    let mut changed = false;
    if request.get("reasoning_effort").and_then(Value::as_str) == Some("none") {
        request.remove("reasoning_effort");
        changed = true;
    }
    let Some(Value::Array(messages)) = request.get_mut("messages") else {
        return changed;
    };
    let mut cleaned = Vec::with_capacity(messages.len());
    for mut message in std::mem::take(messages) {
        let Some(fields) = message.as_object_mut() else {
            cleaned.push(message);
            continue;
        };
        let role = fields.get("role").and_then(Value::as_str).unwrap_or_default().to_owned();
        let strict = role == "user" || role == "system";
        // A turn left without content: tool turns get "", user and system turns are dropped.
        let emptied = |fields: &mut serde_json::Map<String, Value>, changed: &mut bool| -> bool {
            *changed = true;
            if strict {
                return false;
            }
            fields.insert("content".into(), json!(""));
            true
        };
        match fields.get("content").cloned() {
            None | Some(Value::Null) => {
                if role == "tool" {
                    fields.insert("content".into(), json!(""));
                    changed = true;
                } else if strict {
                    changed = true;
                    continue;
                }
            }
            Some(Value::String(text)) => {
                if text.is_empty() && strict {
                    changed = true;
                    continue;
                }
            }
            Some(Value::Array(parts)) => {
                let mut clean = Vec::with_capacity(parts.len());
                let mut parts_changed = false;
                for part in parts {
                    match part {
                        Value::String(text) => {
                            clean.push(json!({"type": "text", "text": text}));
                            parts_changed = true;
                        }
                        Value::Object(part) => {
                            let kind = part.get("type").and_then(Value::as_str).map(str::to_owned);
                            match kind.as_deref() {
                                Some("text" | "image_url") => clean.push(Value::Object(part)),
                                Some("tool_result") => {
                                    let text = part.get("content").and_then(Value::as_str).unwrap_or_default();
                                    clean.push(json!({"type": "text", "text": text}));
                                    parts_changed = true;
                                }
                                _ => {
                                    let text = part.get("text").and_then(Value::as_str).map(str::to_owned);
                                    let text = text.unwrap_or_else(|| Value::Object(part).to_string());
                                    clean.push(json!({"type": "text", "text": text}));
                                    parts_changed = true;
                                }
                            }
                        }
                        other => {
                            let text = match &other {
                                Value::Null => "<nil>".to_owned(),
                                Value::Bool(flag) => flag.to_string(),
                                Value::Number(number) => number.to_string(),
                                _ => other.to_string(),
                            };
                            clean.push(json!({"type": "text", "text": text}));
                            parts_changed = true;
                        }
                    }
                }
                if clean.is_empty() {
                    if !emptied(fields, &mut changed) {
                        continue;
                    }
                } else if parts_changed {
                    fields.insert("content".into(), Value::Array(clean));
                    changed = true;
                }
            }
            Some(_) => {}
        }
        cleaned.push(message);
    }
    *messages = cleaned;
    changed
}

/// Go `buildCommandcodeBodyForSession`: a client-supplied `params` has to be an object.
fn build_commandcode_body(body: &Value, model: &str, session: &str) -> Result<Value> {
    if body.get("params").is_some_and(|params| !params.is_object()) {
        return Err(Error::bad_request("buildCommandcodeBody: params must be an object"));
    }
    Ok(commandcode_body(body, model, session))
}

fn commandcode_body(body: &Value, model: &str, session: &str) -> Value {
    let source = body
        .get("params")
        .filter(|value| value.is_object())
        .unwrap_or(body);
    let messages = source
        .get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut system = Vec::new();
    let mut output = Vec::new();
    let mut tool_names = std::collections::HashMap::new();
    for message in &messages {
        if message.get("role").and_then(Value::as_str) == Some("assistant")
            && let Some(calls) = message.get("tool_calls").and_then(Value::as_array)
        {
            for call in calls {
                let id = call.get("id").and_then(Value::as_str).unwrap_or("");
                let name = call
                    .pointer("/function/name")
                    .and_then(Value::as_str)
                    .or_else(|| call.get("name").and_then(Value::as_str))
                    .unwrap_or("");
                if !id.is_empty() && !name.is_empty() {
                    tool_names.insert(id.to_owned(), name.to_owned());
                }
            }
        }
    }
    for message in messages {
        let role = message
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("user");
        let content = flatten(message.get("content"));
        match role {
            "system" | "developer" => {
                if !content.is_empty() {
                    system.push(content);
                }
            }
            "tool" => {
                let id = message
                    .get("tool_call_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let name = message
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|name| !name.is_empty())
                    .or_else(|| tool_names.get(id).map(String::as_str))
                    .unwrap_or("unknown");
                let failed = message.get("is_error").and_then(Value::as_bool) == Some(true)
                    || message.get("status").and_then(Value::as_str) == Some("error");
                output.push(json!({"role":"tool","content":[{"type":"tool-result","toolCallId":id,"toolName":name,"output":{"type":if failed{"error-text"}else{"text"},"value":content}}]}));
            }
            "assistant" => {
                let mut blocks = Vec::new();
                let reasoning = message
                    .get("reasoning_content")
                    .or_else(|| message.get("thought"))
                    .or_else(|| message.get("reasoning"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if !reasoning.trim().is_empty() {
                    blocks.push(json!({"type":"reasoning","text":reasoning}));
                }
                if !content.is_empty() {
                    blocks.push(json!({"type":"text","text":content}));
                }
                if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
                    for call in calls {
                        let id = call
                            .get("id")
                            .and_then(Value::as_str)
                            .or_else(|| call.pointer("/function/id").and_then(Value::as_str))
                            .unwrap_or("");
                        let name = call
                            .pointer("/function/name")
                            .and_then(Value::as_str)
                            .or_else(|| call.get("name").and_then(Value::as_str))
                            .unwrap_or("");
                        let args = call
                            .pointer("/function/arguments")
                            .or_else(|| call.get("input"))
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        // Go `commandcodeParseToolArguments`.
                        let input = match args {
                            Value::Null => json!({}),
                            Value::String(text) if text.trim().is_empty() => json!({}),
                            Value::String(text) => match serde_json::from_str::<Value>(text.trim()) {
                                Ok(Value::Null) => json!({}),
                                Ok(parsed @ (Value::Object(_) | Value::Array(_))) => parsed,
                                Ok(scalar) => json!({"value":scalar}),
                                Err(_) => json!({"raw":text}),
                            },
                            other => other,
                        };
                        blocks.push(json!({"type":"tool-call","toolCallId":id,"toolName":name,"input":input}));
                    }
                }
                if blocks.is_empty() {
                    blocks.push(json!({"type":"text","text":""}));
                }
                output.push(json!({"role":"assistant","content":blocks}));
            }
            _ => output.push(json!({"role":"user","content":user_content_blocks(message.get("content"))})),
        }
    }
    // An empty session key yields a random thread id, as a last resort.
    let thread = commandcode_identity::session_uuid(session);
    let mut max_tokens = source
        .get("max_tokens")
        .filter(|value| !value.is_null())
        .or_else(|| {
            body.get("max_output_tokens")
                .filter(|value| !value.is_null())
        })
        .or_else(|| {
            body.get("max_completion_tokens")
                .filter(|value| !value.is_null())
        })
        .cloned()
        .unwrap_or_else(|| {
            // Command Code's own table has one number for all models, so the model's limit is looked
            // up without a provider too.
            json!(["commandcode", "commandcode-go", ""]
                .map(|provider| busbar_providers::caps::default_claude_max_tokens(provider, model))
                .into_iter()
                .min())
        });
    if max_tokens.as_u64().is_some_and(|value| value > 200_000) {
        max_tokens = json!(200_000);
    }
    let mut params = json!({"model":model,"messages":output,"max_tokens":max_tokens,"stream":true,"temperature":source.get("temperature").filter(|value| !value.is_null()).cloned().unwrap_or(json!(0.3))});
    if !system.is_empty() {
        params["system"] = json!(system.join("\n\n"));
    } else if let Some(system) = source.get("system") {
        params["system"] = system.clone();
    }
    if let Some(top_p) = source.get("top_p").filter(|value| !value.is_null()) {
        params["top_p"] = top_p.clone();
    }
    if let Some(tools) = source.get("tools").and_then(Value::as_array) {
        let projected: Vec<Value> = tools
            .iter()
            .filter_map(|tool| {
                let function = tool.get("function").unwrap_or(tool);
                let name = function.get("name")?.clone();
                let mut result = json!({"name":name});
                if let Some(desc) = function.get("description") {
                    result["description"] = desc.clone();
                }
                if let Some(schema) = function
                    .get("parameters")
                    .or_else(|| function.get("input_schema"))
                {
                    result["input_schema"] = schema.clone();
                }
                Some(result)
            })
            .collect();
        if !projected.is_empty() {
            params["tools"] = json!(projected);
        }
    }
    if let Some(effort) = source
        .get("reasoning_effort")
        .or_else(|| source.pointer("/output_config/effort"))
        .or_else(|| source.pointer("/reasoning/effort"))
        .and_then(Value::as_str)
    {
        let effort = match effort.to_ascii_lowercase().as_str() {
            "off" | "low" | "medium" | "high" | "xhigh" | "max" => effort.to_ascii_lowercase(),
            "auto" => "high".into(),
            "minimal" => "low".into(),
            _ => String::new(),
        };
        if !effort.is_empty() {
            params["reasoning_effort"] = json!(effort);
        }
    }
    let mut envelope = json!({
        "threadId": thread,
        "memory": null,
        "taste": null,
        "skills": null,
        "permissionMode": "standard",
        "config": {
            "workingDir": commandcode_identity::WORKING_DIR.as_str(),
            "date": chrono::Utc::now().format("%Y-%m-%d").to_string(),
            "environment": busbar_providers::registry::node_platform_for(std::env::consts::OS),
            "structure": [],
            "isGitRepo": false,
            "currentBranch": "",
            "mainBranch": "",
            "gitStatus": "",
            "recentCommits": [],
        },
        "params": params,
    });
    for key in ["memory", "taste", "skills", "permissionMode", "config"] {
        if let Some(value) = body.get(key) {
            envelope[key] = value.clone();
        }
    }
    // A pre-wrapped request keeps its own thread id.
    if body.get("params").is_some_and(Value::is_object)
        && let Some(thread) = body.get("threadId")
    {
        envelope["threadId"] = thread.clone();
    }
    envelope
}

/// Go `parseDataURIMime`.
fn data_uri_mime(uri: &str) -> &str {
    match uri.strip_prefix("data:").and_then(|rest| rest.find(';')) {
        Some(end) if end > 0 => &uri[5..5 + end],
        _ => "image/png",
    }
}

/// Go `toCommandcodeImageBlock`: only an inline image survives; the provider takes no remote URL.
fn image_block(part: &Value) -> Option<Value> {
    let block = |image: &str, mime: &str| {
        Some(json!({"type":"image","image":image,"mimeType":mime,"mediaType":mime}))
    };
    match part.get("type").and_then(Value::as_str)? {
        "image_url" => {
            let url = match part.get("image_url")? {
                Value::String(url) => url,
                Value::Object(object) => object.get("url")?.as_str()?,
                _ => return None,
            };
            url.starts_with("data:").then(|| block(url, data_uri_mime(url))).flatten()
        }
        "image" => {
            if let Some(image) = part.get("image").and_then(Value::as_str).filter(|i| i.starts_with("data:")) {
                let mime = part.get("mimeType").and_then(Value::as_str).filter(|m| !m.is_empty());
                return block(image, mime.unwrap_or_else(|| data_uri_mime(image)));
            }
            let source = part.get("source")?;
            let data = source.get("data").and_then(Value::as_str).filter(|d| !d.is_empty())?;
            let mime = source.get("media_type").and_then(Value::as_str).filter(|m| !m.is_empty()).unwrap_or("image/png");
            block(&format!("data:{mime};base64,{data}"), mime)
        }
        _ => None,
    }
}

/// Go `commandcodeUserContentBlocks`: the provider never takes a raw string as content, so a user
/// turn is always a block array, and unusable content becomes one empty text block.
fn user_content_blocks(content: Option<&Value>) -> Vec<Value> {
    let text = |text: &str| json!({"type":"text","text":text});
    let blocks: Vec<Value> = match content {
        None | Some(Value::Null) => return vec![text("")],
        Some(Value::String(content)) => return vec![text(content)],
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| match part {
                Value::String(part) => Some(text(part)),
                Value::Object(_) => match part.get("text").and_then(Value::as_str) {
                    Some(part_text) if part.get("type").and_then(Value::as_str) == Some("text") => Some(text(part_text)),
                    part_text => image_block(part).or_else(|| part_text.map(text)),
                },
                _ => None,
            })
            .collect(),
        Some(other) => return vec![text(&other.to_string())],
    };
    if blocks.is_empty() { vec![text("")] } else { blocks }
}

fn flatten(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| {
                part.get("text")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| part.as_str().map(str::to_owned))
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Some(Value::Null) | None => String::new(),
        Some(value) => value.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, body::Bytes, extract::State, http::HeaderMap, routing::post};
    use std::sync::{Arc, Mutex};
    type SeenCommandcodeRequests = Arc<Mutex<Vec<(String, String, String)>>>;

    // go: internal/proxy/executor/commandcode_request_test.go::TestCommandcodeNullFieldsAreAbsent
    #[test]
    fn commandcode_null_fields_use_defaults_and_are_omitted() {
        let body = commandcode_body(
            &json!({"messages":[],"max_tokens":null,"temperature":null,"top_p":null,"reasoning_effort":null}),
            "m",
            "s",
        );
        assert_eq!(body["params"]["max_tokens"], 64_000);
        assert_eq!(body["params"]["temperature"], 0.3);
        assert!(body["params"].get("top_p").is_none());
        assert!(body["params"].get("reasoning_effort").is_none());
    }

    // go: internal/proxy/executor/commandcode_request_test.go::TestBuildCommandcodeBody_ConvertsToolsToAnthropicShape
    // go: internal/proxy/executor/commandcode_request_test.go::TestBuildCommandcodeBody_ParamsWhitelist
    // go: internal/proxy/executor/commandcode_request_test.go::TestBuildCommandcodeBody_NoToolsKeyWhenAbsent
    #[test]
    fn commandcode_projects_only_supported_tool_params() {
        let body = commandcode_body(
            &json!({"messages":[],"tools":[{"type":"function","function":{"name":"lookup","description":"Weather","parameters":{"type":"object"},"strict":true}}],"stream_options":{"include_usage":true},"metadata":{"k":"v"},"tool_choice":"auto","max_output_tokens":2048,"reasoning_effort":"medium","top_p":0.9}),
            "m",
            "s",
        );
        let params = &body["params"];
        assert_eq!(params["tools"], json!([{"name":"lookup","description":"Weather","input_schema":{"type":"object"}}]));
        assert_eq!(params["max_tokens"], 2048);
        assert_eq!(params["temperature"], 0.3);
        assert_eq!(params["top_p"], 0.9);
        assert_eq!(params["stream"], true);
        for key in ["stream_options", "metadata", "tool_choice", "max_output_tokens"] {
            assert!(params.get(key).is_none(), "unexpected {key}");
        }
        let absent = commandcode_body(&json!({"messages":[]}), "m", "s");
        assert!(absent["params"].get("tools").is_none());
    }

    // go: internal/proxy/executor/commandcode_request_test.go::TestBuildCommandcodeBody_WhitelistsAPreWrappedParams
    #[test]
    fn commandcode_filters_pre_wrapped_params() {
        let input = json!({"model":"requested","params":{"model":"bad","max_tokens":4096,"system":"rules","extra":"no","messages":[{"role":"user","content":[{"type":"text","text":"hi"}]}]}});
        let body = commandcode_body(&input, "resolved", "s");
        assert_eq!(body["params"]["model"], "resolved");
        assert_eq!(body["params"]["max_tokens"], 4096);
        assert_eq!(body["params"]["system"], "rules");
        assert!(body["params"].get("extra").is_none());
        assert!(body["params"].get("messages").is_some());
    }

    // go: internal/proxy/executor/commandcode_request_test.go::TestCommandcodeMaxTokensResolution
    // go: internal/proxy/executor/commandcode_request_test.go::TestBuildCommandcodeBody_SingleBudgetFieldOnWire
    #[test]
    fn commandcode_resolves_budget_precedence_and_cap() {
        for (body, want) in [
            (json!({"max_tokens":4096,"max_completion_tokens":2048}), 4096),
            (json!({"max_output_tokens":2048,"max_completion_tokens":4096}), 2048),
            (json!({"max_completion_tokens":4096}), 4096),
            (json!({"max_tokens":null,"max_completion_tokens":3000}), 3000),
            (json!({"max_tokens":384000}), 200000),
            (json!({}), 64_000),
        ] {
            let output = commandcode_body(&body, "m", "s");
            assert_eq!(output["params"]["max_tokens"], want);
            for key in ["max_completion_tokens", "max_output_tokens"] {
                assert!(output["params"].get(key).is_none());
                assert!(output.get(key).is_none());
            }
        }
    }

    // go: internal/proxy/executor/commandcode_request_test.go::TestCommandcodeFinishReasonMappedToOpenAI
    #[test]
    fn commandcode_finish_reason_maps_provider_variants() {
        for (reason, want) in [("tool-calls", "tool_calls"), ("content-filter", "content_filter"), ("stop", "stop"), ("length", "length"), ("error", "stop")] {
            assert_eq!(commandcode_finish_reason(reason), want);
        }
    }

    // go: internal/proxy/executor/commandcode_request_test.go::TestBuildCommandcodeBody_ReasoningBlock
    #[test]
    fn commandcode_reasoning_blocks_drop_blank_content() {
        for (reasoning, expected) in [("thinking", Some("thinking")), (" ", None)] {
            let body = commandcode_body(
                &json!({"messages":[{"role":"assistant","content":"hi","reasoning_content":reasoning}]}),
                "m",
                "s",
            );
            let blocks = body["params"]["messages"][0]["content"].as_array().unwrap();
            let found = blocks.iter().find(|block| block["type"] == "reasoning").and_then(|block| block["text"].as_str());
            assert_eq!(found, expected);
        }
    }
    #[tokio::test]
    async fn commandcode_goat_routes_and_sends_stable_identity() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new().route("/provider/v1/chat/completions", post({
            move |State(seen): State<SeenCommandcodeRequests>, headers: HeaderMap, body: Bytes| {
                async move {
                    seen.lock().unwrap().push((headers.get("authorization").and_then(|value| value.to_str().ok()).unwrap_or("").to_owned(), headers.get("commandcode-session-id").and_then(|value| value.to_str().ok()).unwrap_or("").to_owned(), String::from_utf8_lossy(&body).into_owned()));
                    (http::StatusCode::OK, "{\"id\":\"chatcmpl-1\",\"choices\":[{\"message\":{\"role\":\"assistant\",\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}")
                }
            }
        })).with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let mut request = crate::ExecRequest {
            stream_recovery_enabled: false,
            stream_length_continuation_enabled: false,
            provider: "commandcode-goat".into(),
            model: "zai-org/GLM-5.3".into(),
            upstream: crate::Upstream {
                url: format!("http://{address}/provider/v1/chat/completions"),
                format: busbar_providers::registry::ProviderFormat::OpenAi,
                auth_header: None,
                auth_scheme: busbar_providers::registry::AuthScheme::Bearer,
                headers: Vec::new(),
            },
            credential: "test-key".into(),
            body: json!({"model":"zai-org/GLM-5.3","messages":[{"role":"user","content":"hi"}]}),
            stream: false,
            client_format: ClientFormat::Chat,
            connection_id: "connection".into(),
            auth_type: "apikey".into(),
            api_key_id: "".into(),
            session_id: "conversation".into(),
            conn_data: Default::default(),
            proxy_url: None,
            started: std::time::Instant::now(),
        };
        request
            .conn_data
            .insert("allowPrivateNetworking".into(), json!(true));
        CommandCodeExecutor.execute(request).await.unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(seen[0].0, "Bearer test-key");
        assert!(!seen[0].1.is_empty());
        assert_eq!(
            serde_json::from_str::<Value>(&seen[0].2).unwrap()["model"],
            "zai-org/GLM-5.3"
        );
    }

    // go: internal/proxy/executor/commandcode_bridge_1885_test.go::TestCommandcodeUsageInputTokenDetails
    // go: internal/proxy/executor/commandcode_request_test.go::TestCommandcodeFinishCarriesCacheUsage
    // go: internal/proxy/executor/commandcode_request_test.go::TestCommandcodeUsageFallsBackToFinishStepAndTotals
    #[test]
    fn commandcode_usage_prefers_nested_cache_counters() {
        for (usage, expected_cached, expected_write) in [
            (
                json!({"inputTokens":100.0,"inputTokenDetails":{"cacheReadTokens":90.0}}),
                90,
                0,
            ),
            (
                json!({"inputTokens":100.0,"inputTokenDetails":{"cacheWriteTokens":40.0}}),
                0,
                40,
            ),
            (
                json!({"inputTokens":100.0,"cachedInputTokens":64.0,"inputTokenDetails":{"cacheReadTokens":90.0,"cacheWriteTokens":40.0}}),
                90,
                40,
            ),
            (
                json!({"inputTokens":100,"inputTokenDetails":{"cacheReadTokens":90,"cacheWriteTokens":40}}),
                90,
                40,
            ),
            (json!({"inputTokens":100.0}), 0, 0),
        ] {
            let normalized = commandcode_usage(&usage);
            assert_eq!(
                normalized
                    .pointer("/prompt_tokens_details/cached_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                expected_cached
            );
            assert_eq!(
                normalized
                    .get("cache_creation_input_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                expected_write
            );
        }
    }

    // go: internal/proxy/executor/commandcode_bridge_1885_test.go::TestCommandcodeFinishCarriesInputTokenDetailsUsage
    #[test]
    fn commandcode_finish_carries_nested_usage_details() {
        let mut state = CommandcodeStreamState::default();
        let chunks = commandcode_event(
            &json!({"type":"finish","finishReason":"stop","totalUsage":{"inputTokens":3033.0,"outputTokens":20.0,"inputTokenDetails":{"cacheReadTokens":2944.0,"cacheWriteTokens":128.0}}}),
            &mut state,
        );
        let finish: Value = serde_json::from_str(&chunks[0]).unwrap();
        assert_eq!(
            finish
                .pointer("/usage/prompt_tokens_details/cached_tokens")
                .and_then(Value::as_u64),
            Some(2944)
        );
        assert_eq!(finish["usage"]["cache_creation_input_tokens"], 128);
    }

    // go: internal/proxy/executor/commandcode_bridge_1885_test.go::TestCommandcodeToolNameFromAssistantToolCalls
    #[test]
    fn commandcode_uses_assistant_tool_name_on_result() {
        let body = commandcode_body(
            &json!({"messages":[{"role":"assistant","tool_calls":[{"id":"call_1","function":{"name":"get_weather","arguments":"{}"}}]},{"role":"tool","tool_call_id":"call_1","content":"24C sunny"}]}),
            "m",
            "s",
        );
        assert_eq!(
            body["params"]["messages"][1]["content"][0]["toolName"],
            "get_weather"
        );
    }

    // go: internal/proxy/executor/commandcode_bridge_1885_test.go::TestCommandcodeEnvelopeFields
    #[test]
    fn commandcode_envelope_carries_provider_fields() {
        let body = commandcode_body(
            &json!({"memory":null,"taste":null,"skills":null,"permissionMode":"standard","messages":[]}),
            "m",
            "s",
        );
        for key in ["memory", "taste", "skills"] {
            assert_eq!(body.get(key), Some(&Value::Null));
        }
        assert_eq!(body["permissionMode"], "standard");
    }

    // go: internal/proxy/executor/commandcode_bridge_1885_test.go::TestCommandcodeToolArgumentsRescue
    // go: internal/proxy/executor/commandcode_bridge_1885_test.go::TestCommandcodeToolNameUnknownFallback
    // go: internal/proxy/executor/commandcode_bridge_1885_test.go::TestCommandcodeFailedToolResultIsErrorText
    #[test]
    fn commandcode_rescues_arguments_and_unknown_tool_name_fallback() {
        // Go table: `args` is the raw JSON text placed in the `arguments` position.
        for (args, expected) in [
            (r#""not json {""#, json!({"raw":"not json {"})),
            (r#""42""#, json!({"value":42})),
            (r#""{\"city\":\"Nairobi\"}""#, json!({"city":"Nairobi"})),
            (r#""[1,2]""#, json!([1, 2])),
            (r#""   ""#, json!({})),
            ("null", json!({})),
        ] {
            let args: Value = serde_json::from_str(args).unwrap();
            let request = json!({"messages":[{"role":"assistant","tool_calls":[{"id":"call-1","type":"function","function":{"name":"run","arguments":args}}]}]});
            let body = commandcode_body(&request, "m", "s");
            assert_eq!(
                body["params"]["messages"][0]["content"][0]["input"],
                expected
            );
        }
        let body = commandcode_body(
            &json!({"messages":[{"role":"tool","tool_call_id":"missing","content":"done"}]}),
            "m",
            "s",
        );
        assert_eq!(
            body["params"]["messages"][0]["content"][0]["toolName"],
            "unknown"
        );
        let body = commandcode_body(
            &json!({"messages":[{"role":"assistant","tool_calls":[{"id":"call-1","function":{"name":"run","arguments":"{}"}}]},{"role":"tool","tool_call_id":"call-1","is_error":true,"content":"bad"}]}),
            "m",
            "s",
        );
        assert_eq!(
            body["params"]["messages"][1]["content"][0]["output"]["type"],
            "error-text"
        );
    }

    // go: internal/proxy/executor/commandcode_bridge_1885_test.go::TestCommandcodeToolNameFromAssistantToolCalls
    #[test]
    fn commandcode_resolves_tool_name_from_assistant_history() {
        let body = commandcode_body(
            &json!({"messages":[{"role":"assistant","tool_calls":[{"id":"call_1","type":"function","function":{"name":"get_weather","arguments":"{}"}}]},{"role":"tool","tool_call_id":"call_1","content":"24C sunny"}]}),
            "m",
            "s",
        );
        assert_eq!(
            body["params"]["messages"][1]["content"][0]["toolName"],
            "get_weather"
        );
        assert_eq!(
            body["params"]["messages"][1]["content"][0]["output"]["type"],
            "text"
        );
    }

    // go: internal/proxy/executor/commandcode_bridge_1885_test.go::TestCommandcodeEffort
    // go: internal/proxy/executor/commandcode_bridge_1885_test.go::TestBuildCommandcodeBodyEffortFromOutputConfig
    #[test]
    fn commandcode_effort_fallback_and_bounds() {
        for (source, expected) in [
            (json!({"reasoning_effort":"high"}), Some("high")),
            (json!({"output_config":{"effort":"medium"}}), Some("medium")),
            (json!({"reasoning":{"effort":"low"}}), Some("low")),
            (
                json!({"reasoning_effort":"high","output_config":{"effort":"low"}}),
                Some("high"),
            ),
            (json!({"reasoning_effort":"auto"}), Some("high")),
            (json!({"reasoning_effort":"minimal"}), Some("low")),
            (json!({"reasoning_effort":"banana"}), None),
            (json!({"reasoning_effort":7}), None),
        ] {
            let body = commandcode_body(&source, "m", "s");
            assert_eq!(
                body["params"]
                    .get("reasoning_effort")
                    .and_then(Value::as_str),
                expected
            );
        }
        let body = commandcode_body(
            &json!({"messages":[],"output_config":{"effort":"auto"}}),
            "m",
            "s",
        );
        assert_eq!(body["params"]["reasoning_effort"], "high");
    }

    // go: internal/proxy/executor/commandcode_bridge_1885_test.go::TestCommandcodeEnvelopeFields
    #[test]
    fn commandcode_envelope_defaults_are_present() {
        let body = commandcode_body(
            &json!({"messages":[{"role":"user","content":"hi"}]}),
            "z-ai/glm-5.3-flash",
            "s",
        );
        for key in ["memory", "taste", "skills"] {
            assert_eq!(body.get(key), Some(&Value::Null), "{key}");
        }
        assert_eq!(body["permissionMode"], "standard");
        assert_eq!(body["config"]["workingDir"], commandcode_identity::WORKING_DIR.as_str());
        assert_eq!(body["config"]["isGitRepo"], false);
        assert!(body.get("model").is_none() && body.get("stream").is_none());
        assert!(body["params"]["stream"].as_bool().unwrap());
    }

    // go: internal/proxy/executor/commandcode_bridge_1885_test.go::TestCommandcodeUsageInputTokenDetails
    #[test]
    fn commandcode_usage_reads_nested_cache_read_and_write_counts() {
        for (usage, cached, write) in [
            (
                json!({"inputTokens":100.0,"inputTokenDetails":{"cacheReadTokens":90.0}}),
                90,
                0,
            ),
            (
                json!({"inputTokens":100.0,"inputTokenDetails":{"cacheWriteTokens":40.0}}),
                0,
                40,
            ),
            (
                json!({"inputTokens":100,"cachedInputTokens":64,"inputTokenDetails":{"cacheReadTokens":90,"cacheWriteTokens":40}}),
                90,
                40,
            ),
            (json!({"inputTokens":100}), 0, 0),
        ] {
            let usage = commandcode_usage(&usage);
            assert_eq!(
                usage
                    .pointer("/prompt_tokens_details/cached_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                cached
            );
            assert_eq!(
                usage
                    .get("cache_creation_input_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                write
            );
        }
    }

    // go: internal/proxy/executor/commandcode_bridge_1885_test.go::TestCommandcodeFinishCarriesInputTokenDetailsUsage
    #[test]
    fn commandcode_finish_chunk_maps_nested_cache_details() {
        let mut state = CommandcodeStreamState::default();
        let chunks = commandcode_event(
            &json!({"type":"finish","finishReason":"stop","totalUsage":{"inputTokens":3033,"outputTokens":20,"inputTokenDetails":{"cacheReadTokens":2944,"cacheWriteTokens":128}}}),
            &mut state,
        );
        let chunk: Value = serde_json::from_str(&chunks[0]).unwrap();
        assert_eq!(
            chunk
                .pointer("/usage/prompt_tokens_details/cached_tokens")
                .and_then(Value::as_u64),
            Some(2944)
        );
        assert_eq!(chunk["usage"]["cache_creation_input_tokens"], 128);
    }

    // go: internal/proxy/executor/commandcode_bridge_1885_test.go::TestCommandcodeToolCallInputFallback
    // go: internal/proxy/executor/commandcode_bridge_1885_test.go::TestCommandcodeToolNameUnknownFallback
    // go: internal/proxy/executor/commandcode_bridge_1885_test.go::TestCommandcodeFailedToolResultIsErrorText
    // go: internal/proxy/executor/commandcode_request_test.go::TestBuildCommandcodeBody_ConvertsToolsToAnthropicShape
    // go: internal/proxy/executor/commandcode_request_test.go::TestCommandcodeMaxTokensResolution
    #[test]
    fn commandcode_converts_tool_calls_and_limits_tokens() {
        let body = commandcode_body(
            &json!({
                "messages":[
                    {"role":"assistant","content":"","tool_calls":[{"id":"c1","function":{"name":"lookup","arguments":"{\\\"q\\\":\\\"city\\\"}"}}]},
                    {"role":"tool","tool_call_id":"c1","content":"sunny"},
                    {"role":"tool","tool_call_id":"missing","content":"failed","status":"error"}
                ],
                "max_output_tokens":384000,
                "reasoning_effort":"minimal",
                "tools":[{"type":"function","function":{"name":"lookup","parameters":{"type":"object"},"strict":true}}]
            }),
            "m",
            "s",
        );
        assert_eq!(body["params"]["max_tokens"], 200000);
        assert_eq!(body["params"]["reasoning_effort"], "low");
        assert_eq!(body["params"]["tools"][0]["input_schema"]["type"], "object");
        assert_eq!(
            body["params"]["messages"][0]["content"][0]["type"],
            "tool-call"
        );
        assert_eq!(
            body["params"]["messages"][1]["content"][0]["toolName"],
            "lookup"
        );
        assert_eq!(
            body["params"]["messages"][2]["content"][0]["output"]["type"],
            "error-text"
        );
    }

    // go: internal/proxy/executor/commandcode_request_test.go::TestCommandcodeConvertMessages
    // go: internal/proxy/executor/commandcode_request_test.go::TestCommandcodeDeveloperRoleFeedsTheSystemPrompt
    #[test]
    fn commandcode_converts_roles_and_keeps_system_and_stable_thread() {
        let body = commandcode_body(
            &json!({"messages":[{"role":"system","content":"rules"},{"role":"user","content":"hi"}]}),
            "model",
            "session",
        );
        assert_eq!(body["params"]["system"], "rules");
        assert_eq!(body["params"]["messages"][0]["content"][0]["text"], "hi");
        assert_eq!(
            body["threadId"],
            commandcode_body(&json!({}), "model", "session")["threadId"]
        );
    }
}

#[cfg(test)]
mod pool_c03_tests {
    use super::*;
    use futures::StreamExt;

    fn ndjson_frames(text: &str) -> String {
        format!(
            "data: {{\"type\":\"text-delta\",\"text\":\"{text}\"}}\ndata: {{\"type\":\"finish\",\"finishReason\":\"stop\"}}\n"
        )
    }

    /// The relayed body and whether the stream ended in an error.
    async fn relay(upstream: String) -> (String, bool) {
        let source = futures::stream::iter([Ok::<Bytes, Error>(Bytes::from(upstream))]);
        let mut output = commandcode_stream(
            source,
            "deepseek-v4".into(),
            std::sync::Arc::new(ExecMetrics::default()),
            std::time::Instant::now(),
        );
        let mut body = String::new();
        while let Some(chunk) = output.next().await {
            match chunk {
                Ok(chunk) => body.push_str(&String::from_utf8_lossy(&chunk)),
                Err(_) => return (body, true),
            }
        }
        (body, false)
    }

    // go: internal/proxy/executor/commandcode_stream_buffer_test.go::TestHandleCommandcodeStream_FrameSizeBounds
    #[tokio::test]
    async fn stream_frame_size_bounds() {
        for (name, size, want_error) in [
            // Past the old 256 KiB line cap, far below the shared ceiling.
            ("large valid frame is relayed", 1usize << 20, false),
            ("frame past the shared ceiling is refused", 11 << 20, true),
        ] {
            let text = "lorem ipsum dolor sit amet ".repeat(size / 27 + 1)[..size].to_owned();
            let (body, failed) = relay(ndjson_frames(&text)).await;
            assert_eq!(failed, want_error, "{name}: stream error");
            assert_eq!(body.contains(&text), !want_error, "{name}: large delta relayed ({} bytes written)", body.len());
            assert!(body.contains("data: [DONE]"), "{name}: stream ended without [DONE]");
        }
    }

    // go: internal/proxy/executor/commandcode_stream_buffer_test.go::TestHandleCommandcodeNonStream_LargeValidFrame
    #[tokio::test]
    async fn non_stream_folds_a_large_valid_frame() {
        let text = "lorem ipsum dolor sit amet ".repeat(40_000); // ~1 MiB
        let (body, failed) = relay(ndjson_frames(&text)).await;
        assert!(!failed);
        let completion = crate::providers::codebuddy::sse_to_openai_json(body.as_bytes()).unwrap();
        assert_eq!(completion["choices"][0]["message"]["content"], text.as_str(), "folded completion does not carry the large delta");
    }

    // go: internal/proxy/executor/commandcode_request_test.go::TestBuildCommandcodeBody_RejectsAPreWrappedParamsThatIsNotAnObject
    #[test]
    fn a_pre_wrapped_params_that_is_not_an_object_is_refused() {
        assert!(build_commandcode_body(&json!({"model":"m","params":"nope"}), "m", "").is_err());
    }

    // go: internal/proxy/executor/commandcode_go_test.go::TestSetCommandCodeGoHeaders
    #[test]
    fn go_lane_headers_omit_a_missing_session() {
        let header = |headers: &[(&str, String)], name: &str| {
            headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.clone())
        };
        // Without a session there is no x-session-id at all: an empty one would look like a session.
        let without = cli_identity_headers(true, "");
        assert_eq!(header(&without, "x-session-id"), None);
        // With one the header carries it, and the lane's CLI identity is intact.
        let with = cli_identity_headers(true, "thread-1");
        assert_eq!(header(&with, "x-session-id").as_deref(), Some("thread-1"));
        assert_eq!(header(&with, "user-agent").as_deref(), Some("cli"));
        assert_eq!(header(&with, "x-command-code-version").as_deref(), Some(COMMANDCODE_GO_CLI_VERSION));
        assert_eq!(header(&with, "x-cli-surface"), None, "the go lane sends no surface header");
    }

    // go: internal/proxy/executor/commandcode_goat_test.go::TestForwardCommandcodeGoat_StripsProviderPrefix
    #[test]
    fn goat_model_drops_provider_prefix_and_thinking_suffix() {
        for raw in ["cmc-goat/zai-org/GLM-5.3", "commandcode-goat/zai-org/GLM-5.3(high)"] {
            assert_eq!(goat_model(&json!({"model": raw}), ""), "zai-org/GLM-5.3", "for {raw:?}");
        }
    }

    // go: internal/proxy/executor/commandcode_goat_test.go::TestCommandcodeGoatDial_OmitsInvalidSessionID
    #[test]
    fn goat_dial_omits_an_invalid_session_id() {
        for session in ["", "null", "undefined", "non-ascii-é", "a".repeat(257).as_str()] {
            let headers = goat_dial_headers(false, &[], &Value::Null, session, "");
            assert!(
                headers.iter().all(|(name, _)| !name.eq_ignore_ascii_case("CommandCode-Session-Id")),
                "upstream should not receive invalid session ID {session:?}: {headers:?}"
            );
        }
    }

    // go: internal/proxy/executor/commandcode_goat_test.go::TestCommandcodeGoatDial_DefaultsAnthropicVersionAndDerivesSessionID
    #[test]
    fn goat_dial_defaults_anthropic_version_and_derives_the_session() {
        let body = json!({"model":"claude-sonnet-5-5","messages":[{"role":"user","content":"hello world"}]});
        let headers = goat_dial_headers(true, &[], &body, "", "");
        let get = |name: &str| headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str());
        assert_eq!(get("anthropic-version"), Some("2023-06-01"), "default anthropic-version");
        let session = get("CommandCode-Session-Id").unwrap_or_default();
        assert!(!session.is_empty(), "expected a derived CommandCode-Session-Id from the body");
        assert!(valid_session_header(session));
        // A caller-supplied version is kept.
        let kept = goat_dial_headers(true, &[("Anthropic-Version".into(), "2024-01-01".into())], &body, "", "");
        assert!(kept.iter().all(|(name, _)| !name.eq_ignore_ascii_case("anthropic-version")));
    }

    fn sanitized(input: Value) -> (Value, bool) {
        let mut body = input;
        let changed = sanitize_goat_chat_body(&mut body);
        (body, changed)
    }

    // go: internal/proxy/executor/commandcode_goat_sanitize_test.go::TestSanitizeCommandcodeGoatChatBody_NullAndArrayContent
    #[test]
    fn goat_sanitize_fixes_null_and_array_content() {
        let (cleaned, changed) = sanitized(json!({
            "model": "deepseek/deepseek-v4.1-flash",
            "messages": [
                {"role": "system", "content": null},
                {"role": "user", "content": null},
                {"role": "user", "content": []},
                {"role": "assistant", "content": null, "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "test", "arguments": "{}"}}]},
                {"role": "tool", "tool_call_id": "c1", "content": null},
                {"role": "tool", "tool_call_id": "c1", "content": []},
                {"role": "user", "content": [{"type": "tool_result", "content": "stdout_res"}]},
                {"role": "user", "content": [{"type": "text", "text": "normal text"}]}
            ]
        }));
        assert!(changed);
        let messages = cleaned["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 5, "empty system and user turns are dropped: {messages:?}");
        // An assistant turn with tool_calls keeps its null content.
        assert_eq!(messages[0]["role"], "assistant");
        assert!(messages[0]["content"].is_null());
        // Empty tool results become "".
        for index in [1, 2] {
            assert_eq!(messages[index]["role"], "tool");
            assert_eq!(messages[index]["content"], "");
        }
        // A tool_result block becomes plain text.
        assert_eq!(messages[3]["content"][0], json!({"type": "text", "text": "stdout_res"}));
        assert_eq!(messages[4]["role"], "user");
        assert_eq!(messages[4]["content"][0]["text"], "normal text");
    }

    // go: internal/proxy/executor/commandcode_goat_sanitize_test.go::TestSanitizeCommandcodeGoatChatBody_DropsEmptyStringUserAndSystem
    #[test]
    fn goat_sanitize_drops_empty_string_user_and_system_turns() {
        let (cleaned, _) = sanitized(json!({
            "model": "meta/muse-ember",
            "messages": [
                {"role": "system", "content": ""},
                {"role": "user"},
                {"role": "user", "content": ""},
                {"role": "user", "content": "hi"}
            ]
        }));
        assert_eq!(cleaned["messages"], json!([{"role": "user", "content": "hi"}]), "only the non-empty user message stays");
    }

    // go: internal/proxy/executor/commandcode_goat_sanitize_test.go::TestSanitizeCommandcodeGoatChatBody_EffortNoneDropped
    #[test]
    fn goat_sanitize_drops_effort_none_only() {
        // The chat lane rejects reasoning_effort "none" with 400 and muse-ember refuses "off", so
        // "none" is dropped; other levels pass unchanged.
        for (input, want) in [
            (json!({"reasoning_effort":"none","messages":[{"role":"user","content":"hi"}]}), None),
            (json!({"reasoning_effort":"none"}), None),
            (json!({"reasoning_effort":"high","messages":[{"role":"user","content":"hi"}]}), Some("high")),
        ] {
            let (cleaned, _) = sanitized(input.clone());
            assert_eq!(cleaned.get("reasoning_effort").and_then(Value::as_str), want, "{input}");
        }
        // A body without a fix is left as it was.
        let untouched = json!({"reasoning_effort":"high","messages":[{"role":"user","content":"hi"}]});
        let (cleaned, changed) = sanitized(untouched.clone());
        assert!(!changed);
        assert_eq!(cleaned, untouched);
    }
}

#[cfg(test)]
mod ports_c10 {
    use super::*;

    // go: internal/proxy/executor/stream_test.go::TestProcessCommandcodeEvent_ToolInputDeltaHasID
    #[test]
    fn tool_input_delta_carries_the_tool_call_id_and_index() {
        // The id lets the client associate the incremental arguments with the call started by tool-input-start.
        let mut state = CommandcodeStreamState {
            id: "chatcmpl-c".into(),
            model: "deepseek".into(),
            tools: std::collections::HashMap::from([("call_1".to_owned(), 0)]),
            ..CommandcodeStreamState::default()
        };
        let out = commandcode_event(&json!({"type":"tool-input-delta","id":"call_1","delta":"\"path\": \"/"}), &mut state);
        assert!(!out.is_empty(), "expected tool-input-delta chunk");
        let chunk: Value = serde_json::from_str(out[0].trim().trim_start_matches("data: ").trim()).unwrap();
        let call = &chunk["choices"][0]["delta"]["tool_calls"][0];
        assert_eq!(call["id"], "call_1", "tool-input-delta: {chunk}");
        assert_eq!(call["index"], 0, "tool-input-delta: {chunk}");
    }
}

#[cfg(test)]
mod ports_c02 {
    use super::*;

    // go: internal/handlers/chat/commandcode_handler_test.go::TestProcessCommandcodeEvent_TextDelta
    #[test]
    fn commandcode_text_delta_updates_chunk_and_output_length() {
        let mut state = CommandcodeStreamState {
            id: "test-id".into(),
            model: "deepseek".into(),
            ..Default::default()
        };
        let chunks = commandcode_event(&json!({"type":"text-delta","text":"Hello world"}), &mut state);
        assert_eq!(chunks.len(), 1);
        assert!(chunks[0].contains("Hello world"));
        assert_eq!(state.output_len, 11);
        assert_eq!(state.index, 1);
    }

    // go: internal/handlers/chat/commandcode_handler_test.go::TestProcessCommandcodeEvent_ReasoningDelta
    #[test]
    fn commandcode_reasoning_delta_emits_reasoning_content() {
        let mut state = CommandcodeStreamState::default();
        let chunks = commandcode_event(&json!({"type":"reasoning-delta","text":"thinking step by step"}), &mut state);
        assert_eq!(chunks.len(), 1);
        assert!(chunks[0].contains("reasoning_content"));
    }

    // go: internal/handlers/chat/commandcode_handler_test.go::TestProcessCommandcodeEvent_ToolInputStart
    #[test]
    fn commandcode_tool_input_start_emits_name_and_advances_index() {
        let mut state = CommandcodeStreamState::default();
        let chunks = commandcode_event(&json!({"type":"tool-input-start","id":"call_123","toolName":"get_weather"}), &mut state);
        assert_eq!(chunks.len(), 1);
        assert!(chunks[0].contains("get_weather"));
        assert_eq!(state.tool_index, 1);
    }

    // go: internal/handlers/chat/commandcode_handler_test.go::TestProcessCommandcodeEvent_ToolInputDelta
    #[test]
    fn commandcode_tool_input_delta_emits_arguments() {
        let mut state = CommandcodeStreamState {
            tools: std::collections::HashMap::from([("call_123".to_owned(), 0)]),
            ..Default::default()
        };
        let chunks = commandcode_event(&json!({"type":"tool-input-delta","id":"call_123","delta":"{\"location\":\"Jakarta\"}"}), &mut state);
        assert_eq!(chunks.len(), 1);
        assert!(chunks[0].contains("Jakarta"));
    }

    // go: internal/handlers/chat/commandcode_handler_test.go::TestProcessCommandcodeEvent_ToolCall
    #[test]
    fn commandcode_tool_call_emits_name_and_arguments() {
        let mut state = CommandcodeStreamState::default();
        let chunks = commandcode_event(&json!({"type":"tool-call","toolCallId":"call_456","toolName":"search","input":{"query":"test"}}), &mut state);
        assert_eq!(chunks.len(), 1);
        assert!(chunks[0].contains("search"));
        assert!(chunks[0].contains("test"));
    }

    // go: internal/handlers/chat/commandcode_handler_test.go::TestProcessCommandcodeEvent_FinishStep
    #[test]
    fn commandcode_finish_step_records_reason_without_chunk() {
        let mut state = CommandcodeStreamState::default();
        let chunks = commandcode_event(&json!({"type":"finish-step","finishReason":"stop"}), &mut state);
        assert!(chunks.is_empty());
        assert_eq!(state.finish_reason.as_deref(), Some("stop"));
    }

    // go: internal/handlers/chat/commandcode_handler_test.go::TestProcessCommandcodeEvent_Finish
    #[test]
    fn commandcode_finish_emits_finish_reason_and_marks_finished() {
        let mut state = CommandcodeStreamState {
            id: "test-id".into(),
            model: "deepseek".into(),
            ..Default::default()
        };
        let chunks = commandcode_event(&json!({"type":"finish","finishReason":"stop"}), &mut state);
        assert_eq!(chunks.len(), 1);
        assert!(chunks[0].contains("\"finish_reason\":\"stop\""));
        assert!(state.finished);
    }

    // go: internal/handlers/chat/commandcode_handler_test.go::TestProcessCommandcodeEvent_Error
    #[test]
    fn commandcode_error_records_event_without_fake_content() {
        let mut state = CommandcodeStreamState::default();
        let event = json!({"type":"error","error":"rate limit exceeded"});
        let chunks = commandcode_event(&event, &mut state);
        assert!(chunks.is_empty());
        assert_eq!(state.error_event.as_ref(), Some(&event));
        assert!(state.finished);
    }

    // go: internal/handlers/chat/commandcode_handler_test.go::TestBuildCommandcodeBody_DefaultsMaxTokens,
    // with the default of Busbar 1 (`COMMAND_CODE_MAX_TOKENS`) in place of Go's 1024.
    #[test]
    fn command_code_gets_64000_tokens_or_the_models_own_limit() {
        for (model, limit) in [
            ("deepseek/deepseek-v4-flash", 64_000),
            ("zai-org/GLM-5", 64_000),
            ("claude-sonnet-5-6", 64_000),
            ("claude-opus-4-1", 32_000),
        ] {
            for (own, expected) in [(json!(null), limit), (json!(900), 900), (json!(100_000), 100_000)] {
                let body = commandcode_body(&json!({"messages":[],"max_tokens":own}), model, "session");
                assert_eq!(body["params"]["max_tokens"], expected, "{model} {own}");
            }
        }
    }

    // go: internal/handlers/chat/commandcode_handler_test.go::TestBuildCommandcodeChunk
    #[test]
    fn commandcode_chunk_carries_model_and_reason() {
        let state = CommandcodeStreamState {
            id: "test-id".into(),
            model: "deepseek-v4".into(),
            ..Default::default()
        };
        let chunk = build_commandcode_chunk(&state, json!({"content":"hi"}), Some("stop"));
        assert!(chunk.to_string().contains("deepseek-v4"));
        assert_eq!(chunk.pointer("/choices/0/finish_reason").and_then(Value::as_str), Some("stop"));
    }
}
