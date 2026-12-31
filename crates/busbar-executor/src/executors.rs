use std::{sync::Arc, time::Duration};

use async_stream::try_stream;
use bytes::Bytes;
use futures::StreamExt;
use busbar_core::{ClientFormat, Error, Result, sse::SseParser};
use busbar_providers::registry::{AuthScheme, ProviderFormat};
use busbar_translator::{
    StreamTranslator, claude, gemini, responses, shared::sanitize::own_schema_tools,
};
use serde_json::{Value, json};

use crate::pool::shared_http_pool;
use crate::{ByteStream, ExecBody, ExecMetrics, ExecRequest, ExecResponse, Executor};

const FIRST_EVENT_TIMEOUT: Duration = crate::stall::DEFAULT_FIRST_EVENT_TIMEOUT;
const GEMINI_FLASH_FIRST_EVENT_TIMEOUT: Duration = crate::stall::FLASH_FIRST_EVENT_TIMEOUT;
/// Go `PendingCompletionFlushTimeout`: how long a translated stream whose answer is closed waits
/// for the usage trailer its deferred terminal event needs, before emitting that event itself.
const PENDING_COMPLETION_FLUSH_TIMEOUT: Duration = Duration::from_secs(3);

#[cfg(test)]
thread_local! {
    /// Test-only shrunk watchdog window for the current test thread (Go tests assign `PendingCompletionFlushTimeout`).
    pub(crate) static PENDING_COMPLETION_FLUSH_OVERRIDE: std::cell::Cell<Option<Duration>> =
        const { std::cell::Cell::new(None) };
}

fn pending_completion_flush_timeout() -> Duration {
    #[cfg(test)]
    {
        if let Some(window) = PENDING_COMPLETION_FLUSH_OVERRIDE.with(std::cell::Cell::get) {
            return window;
        }
    }
    PENDING_COMPLETION_FLUSH_TIMEOUT
}

async fn send_request(request: reqwest::RequestBuilder) -> reqwest::Result<reqwest::Response> {
    let retry = request.try_clone();
    match request.send().await {
        Err(error) if crate::proxy::is_dead_keepalive_socket(&error, false) => {
            if let Some(retry) = retry {
                retry.send().await
            } else {
                Err(error)
            }
        }
        result => result,
    }
}

pub(crate) fn stream_recovery_enabled(database_value: bool, env_value: Option<&str>) -> bool {
    env_value.map_or(database_value, |value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

pub struct OpenAiExecutor;
fn upstream_url(req: &ExecRequest, mode: ExecutorMode) -> Result<String> {
    let url = req.upstream.url.clone();
    // Vertex builds its own project-scoped path and query (`?key=`); rewriting it would drop both.
    if req.provider == "vertex" {
        return Ok(url);
    }
    if mode != ExecutorMode::Gemini
        || !matches!(
            req.upstream.format,
            ProviderFormat::GeminiNative | ProviderFormat::GeminiCli
        )
    {
        return Ok(url);
    }
    let parsed = url::Url::parse(&url)
        .map_err(|error| Error::bad_request(format!("invalid Gemini upstream URL: {error}")))?;
    let (base_path, model) = if req.upstream.format == ProviderFormat::GeminiCli {
        (parsed.path().trim_end_matches('/').to_owned(), None)
    } else {
        let source_path = parsed.path();
        let root = if source_path.contains("/v1beta/") {
            source_path.split("/v1beta/").next().unwrap_or(source_path)
        } else if source_path.contains("/v1/") {
            source_path.split("/v1/").next().unwrap_or(source_path)
        } else {
            source_path.trim_end_matches('/')
        };
        (format!("{root}/v1beta"), Some(req.model.as_str()))
    };
    let action = if req.stream {
        "streamGenerateContent"
    } else {
        "generateContent"
    };
    let path = match model {
        Some(model) => format!(
            "{}/models/{}:{action}",
            base_path.trim_end_matches('/'),
            crate::model_path::model_url_segment(model)?
        ),
        None => format!("{}:{action}", base_path.trim_end_matches('/')),
    };
    let mut target = parsed;
    target.set_path(&path);
    if req.stream {
        target.set_query(Some("alt=sse"));
    }
    Ok(target.to_string())
}
pub struct ClaudeExecutor;
pub struct GeminiExecutor;
pub struct ResponsesExecutor;
pub struct Unported(pub String);

#[cfg(test)]
thread_local! {
    /// Counts `Unported` executors built on this thread, so a test can tell which provider ids
    /// `executor_for` still leaves without an executor.
    pub(crate) static UNPORTED_BUILT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Unported {
    pub fn new(provider: impl Into<String>) -> Self {
        #[cfg(test)]
        UNPORTED_BUILT.with(|built| built.set(built.get() + 1));
        Self(provider.into())
    }
}

#[async_trait::async_trait]
impl Executor for Unported {
    async fn execute(&self, _: ExecRequest) -> Result<ExecResponse> {
        Err(Error::Upstream {
            status: 501,
            body: format!("executor for provider '{}' is not ported", self.0),
        })
    }
}

#[async_trait::async_trait]
impl Executor for OpenAiExecutor {
    async fn execute(&self, req: ExecRequest) -> Result<ExecResponse> {
        execute(req, ExecutorMode::OpenAi).await
    }
}
#[async_trait::async_trait]
impl Executor for ClaudeExecutor {
    async fn execute(&self, req: ExecRequest) -> Result<ExecResponse> {
        execute(req, ExecutorMode::Claude).await
    }
}
#[async_trait::async_trait]
impl Executor for GeminiExecutor {
    async fn execute(&self, req: ExecRequest) -> Result<ExecResponse> {
        execute(req, ExecutorMode::Gemini).await
    }
}
#[async_trait::async_trait]
impl Executor for ResponsesExecutor {
    async fn execute(&self, req: ExecRequest) -> Result<ExecResponse> {
        execute(req, ExecutorMode::Responses).await
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExecutorMode {
    OpenAi,
    Claude,
    Gemini,
    Responses,
}

fn response_text(value: &Value) -> Option<String> {
    if let Some(text) = value.get("content").and_then(Value::as_str) {
        return Some(text.to_owned());
    }
    let choice = value.get("choices")?.as_array()?.first()?;
    let message = choice.get("message").or_else(|| choice.get("delta"))?;
    let content = message.get("content")?;
    if let Some(text) = content.as_str() {
        return Some(text.to_owned());
    }
    let parts = content.as_array()?;
    Some(
        parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect(),
    )
}
fn stall_timeout() -> Duration {
    crate::stall::resolve_stall_timeout()
}

pub(crate) fn provider_stall_timeout(req: &ExecRequest) -> Duration {
    let default = stall_timeout();
    if let Some(milliseconds) = req
        .conn_data
        .get("stallTimeoutMs")
        .and_then(Value::as_u64)
        .filter(|value| *value > 0)
    {
        return Duration::from_millis(milliseconds);
    }
    busbar_providers::registry::get(&req.provider)
        .map_or(default, |config| config.resolve_stall_timeout(default))
}

#[cfg(test)]
pub(crate) async fn execute_with_stall_timeout(
    req: ExecRequest,
    mode: ExecutorMode,
    idle_timeout: Duration,
) -> Result<ExecResponse> {
    execute_inner(req, mode, idle_timeout).await
}
async fn execute(req: ExecRequest, mode: ExecutorMode) -> Result<ExecResponse> {
    let timeout = provider_stall_timeout(&req);
    execute_inner(req, mode, timeout).await
}

/// Go `translateResponsesRequest`: a Responses body becomes a Chat one, and the freeform and
/// namespaced tools it declares are kept for the response replay.
pub(crate) fn responses_to_chat_body(body: &Value, client_tools: &mut responses::ClientTools) -> Result<Value> {
    let converted = responses::responses_to_chat_request(&serde_json::to_vec(body)?)?;
    *client_tools = responses::ClientTools {
        custom: converted.custom_tool_names,
        namespaced: converted.namespaced,
    };
    Ok(serde_json::from_slice(&converted.body)?)
}

/// Go `NewResponsesBridge`: the Chat-to-Responses stream, told how the client declared its tools.
fn responses_stream(model: &str, client_tools: &responses::ClientTools) -> responses::ResponsesTranslator {
    let mut stream = responses::ResponsesTranslator::new(model, true);
    stream.set_client_tools(client_tools);
    stream
}

/// Go `handleCodexStream` is the Responses-to-Chat handler of Codex and of the OpenCode lanes; Agentastic uses it too.
fn codex_stream_provider(provider: &str) -> bool {
    matches!(provider, "codex" | "agentastic" | "opencode" | "opencode-go" | "opencode-zen")
}

/// Google's OpenAI-compatible address documents efforts up to `high`. A higher one stays only for a
/// model that has it.
fn clamp_gemini_effort(body: &mut Value, provider: &str, model: &str) {
    if matches!(body.get("reasoning_effort").and_then(Value::as_str), Some("xhigh" | "max" | "ultra")) {
        let levels = busbar_providers::caps::get_thinking_levels(provider, model);
        body["reasoning_effort"] = json!(if levels.contains(&"xhigh") { "xhigh" } else { "high" });
    }
}

async fn execute_inner(
    mut req: ExecRequest,
    mode: ExecutorMode,
    idle_timeout: Duration,
) -> Result<ExecResponse> {
    let pool = shared_http_pool();
    let target_url = upstream_url(&req, mode)?;
    let is_gemini = mode == ExecutorMode::Gemini
        && matches!(
            req.upstream.format,
            ProviderFormat::GeminiNative | ProviderFormat::GeminiCli
        );
    let project_lane = if is_gemini {
        crate::gemini_lane::project_id(&req)
    } else {
        None
    };
    let allow_private = crate::ssrf::private_networking_allowed(&req.conn_data);
    // The relay is applied to the request each lane builds: a lane that picks its own path
    // (Gemini project lanes, retries) leaves through it with the URL it really chose.
    let client = pool
        .egress_client(req.proxy_url.as_deref(), "rustls", &target_url, &req.conn_data)
        .await?;
    let mut body = req.body.clone();
    if mode == ExecutorMode::OpenAi && req.provider == "nvidia" {
        crate::providers::nvidia::sanitize_body(&mut body);
    }
    let mut translator: Option<Box<dyn StreamTranslator>> = None;
    let mut client_tools = responses::ClientTools::default();
    match mode {
        ExecutorMode::Claude => {
            if req.client_format == ClientFormat::Responses {
                body = responses_to_chat_body(&body, &mut client_tools)?;
            }
            if req.client_format != ClientFormat::Claude {
                body =
                    serde_json::from_slice(&crate::claude_messages::ensure_claude_messages_for(
                        &serde_json::to_vec(&body)?,
                        &req.provider,
                        &req.model,
                    ))?;
            }
            // Go `SanitizeClaudeThinkingBody` runs on every Claude-bound body, not only converted ones:
            // a Claude client's own `display: "updates"` is a 400 at Anthropic.
            if let Some(object) = body.as_object_mut() {
                crate::claude_messages::sanitize_claude_thinking(object);
            }
            body = crate::claude_wire::normalize_messages(body, &req.model);
            if req.client_format != ClientFormat::Claude
                && req.upstream.format == ProviderFormat::Claude
                && let Ok(bytes) = serde_json::to_vec(&body)
            {
                let restored = busbar_translator::claude::thinking_store::global_store().restore_body(
                    &bytes,
                    &req.provider,
                    &req.model,
                    &req.connection_id,
                );
                if let Ok(restored) = serde_json::from_slice::<Value>(&restored) {
                    body = restored;
                }
            }
        }
        ExecutorMode::Responses => {
            if req.upstream.format != ProviderFormat::OpenAiResponses {
                return Err(Error::Upstream {
                    status: 501,
                    body: "ResponsesExecutor requires an OpenAI Responses upstream".into(),
                });
            }
            if req.client_format != ClientFormat::Responses {
                body = crate::client_wire::responses_body(&req)?;
                // The converter always asks for a stream, the reply below is read as the client asked.
                body["stream"] = json!(req.stream);
            }
        }
        ExecutorMode::Gemini => {
            if !matches!(
                req.upstream.format,
                ProviderFormat::GeminiNative
                    | ProviderFormat::GeminiCli
                    | ProviderFormat::GeminiOpenAi
            ) {
                return Err(Error::Upstream {
                    status: 501,
                    body: "GeminiExecutor requires a Gemini-compatible upstream".into(),
                });
            }
            if req.client_format == ClientFormat::Claude {
                body = claude::translate_claude_to_openai_request_for(
                    &body,
                    &req.provider,
                    &req.model,
                );
            }
            if req.client_format == ClientFormat::Responses {
                body = responses_to_chat_body(&body, &mut client_tools)?;
            }
            if req.upstream.format == ProviderFormat::GeminiOpenAi
                && req.client_format != ClientFormat::Chat
            {
                crate::filter_chat_body(&req.provider, &req.model, &mut body)?;
            }
            // Every conversion has run, so this covers all three clients.
            if req.upstream.format == ProviderFormat::GeminiOpenAi {
                clamp_gemini_effort(&mut body, &req.provider, &req.model);
            }
            // Go `fallback_forward.go`: Hydrogen's output floor on the OpenAI-compat wire, after
            // every conversion so a Messages client's body is floored too.
            if req.upstream.format == ProviderFormat::GeminiOpenAi
                && let Some(floored) = gemini::ensure_openai_hydrogen_output_floor(
                    &serde_json::to_vec(&body)?,
                )
            {
                body = serde_json::from_slice(&floored)?;
            }
            if req.upstream.format == ProviderFormat::GeminiOpenAi {
                crate::gemini_stores::GEMINI_STORES.restore_chat_signatures(&mut body, &req);
            }
            if project_lane.is_some() {
                // The envelope lane translates the OpenAI body itself.
            } else if matches!(
                req.upstream.format,
                ProviderFormat::GeminiNative | ProviderFormat::GeminiCli
            ) {
                let context = gemini::GeminiContext {
                    stores: &crate::gemini_stores::GEMINI_STORES,
                    caps: &gemini::ProviderCaps,
                    thinking: &gemini::ProviderThinkingPlanner,
                    session_id: &req.session_id,
                    api_key_id: &req.api_key_id,
                };
                body = gemini::translate_openai_to_gemini(&body, &context)?;
                if crate::gemini_lane::safety_requested(&req.conn_data) {
                    gemini::apply_safety_settings(&mut body);
                }
            } else if req.upstream.format != ProviderFormat::GeminiOpenAi {
                return Err(Error::Upstream {
                    status: 501,
                    body: "GeminiExecutor requires a Gemini-supported upstream format".into(),
                });
            }
        }
        ExecutorMode::OpenAi => {
            if req.client_format == ClientFormat::Responses
                && req.upstream.format != ProviderFormat::OpenAiResponses
            {
                body = responses_to_chat_body(&body, &mut client_tools)?;
            }
            // A body already in the Responses dialect (Agentastic's) is not a Messages body.
            if req.client_format == ClientFormat::Claude
                && !(req.upstream.format == ProviderFormat::OpenAiResponses
                    && body.get("input").is_some())
            {
                body = claude::translate_claude_to_openai_request_for(
                    &body,
                    &req.provider,
                    &req.model,
                );
            }
            if req.upstream.format == ProviderFormat::OpenAi && req.client_format != ClientFormat::Chat {
                // The chat layer did this on the client's own body; a converted one needs it again.
                if let Some(object) = body.as_object_mut() {
                    crate::transform_reasoning::inject_reasoning_content_into(object, &req.provider);
                }
                crate::filter_chat_body(&req.provider, &req.model, &mut body)?;
            }
            if req.upstream.format == ProviderFormat::Claude {
                body = claude::translate_openai_to_claude_request(&body);
            }
            if req.upstream.format == ProviderFormat::OpenAiResponses
                && req.client_format != ClientFormat::Responses
            {
                body = crate::chat_request_to_responses(&body);
                // The converter always asks for a stream, the reply below is read as the client asked.
                body["stream"] = json!(req.stream);
            }
            if req.client_format == ClientFormat::Claude
                && req.upstream.format != ProviderFormat::Claude
            {
                let stream = claude::OpenAiToClaudeStream::new()
                    .with_own_schema_tools(own_schema_tools(&req.body));
                let stream = if req.stream {
                    let prompt_estimate = serde_json::to_vec(&body)
                        .map_or(0, |body| body.len().div_ceil(4));
                    let pricing = busbar_translator::claude::PricingSeed::new(
                        &req.provider,
                        &req.model,
                        Arc::new(busbar_policy::pricing::WireCostEstimator),
                    );
                    stream
                        .with_prompt_estimate(prompt_estimate as u64)
                        .with_pricing(pricing)
                } else {
                    stream
                };
                translator = Some(Box::new(stream));
            }
            if req.client_format == ClientFormat::Responses
                && req.upstream.format != ProviderFormat::Claude
            {
                translator = Some(Box::new(responses_stream(&req.model, &client_tools)));
            }
        }
    }
    if mode != ExecutorMode::Gemini {
        crate::openai_normalize::drop_rejected_temperature(&req.model, &mut body);
    }
    // Go `forwardRequest`, on the translated Chat body: Nous's reasoning dialect, then the
    // attribution tags of an authenticated request to Nous's own chat-completions endpoint.
    if mode == ExecutorMode::OpenAi
        && req.upstream.format == ProviderFormat::OpenAi
        && matches!(req.provider.as_str(), "nous" | "ns")
    {
        busbar_providers::nous::apply_nous_thinking(&mut body, &req.provider, &req.model);
        if !req.credential.is_empty()
            && busbar_providers::nous::should_apply_nous_attribution(&target_url)
        {
            busbar_providers::nous::apply_nous_attribution(&mut body);
        }
    }
    // Go `ForwardOpenAI`: provider-scoped rewrites of the Chat body (openai, groq, volcengine-ark).
    if mode == ExecutorMode::OpenAi && req.upstream.format == ProviderFormat::OpenAi {
        if req.provider == "deepseek" {
            if let Some(object) = body.as_object_mut() {
                crate::transform_reasoning::inject_reasoning_content_into(object, "deepseek");
            }
            crate::providers::deepseek::normalize_thinking_tool_choice(&mut body);
        }
        if req.provider == "commandcode-goat" {
            crate::providers::commandcode::sanitize_goat_chat_body(&mut body);
        }
        crate::openai_normalize::apply_provider_rules(&req.provider, &mut body);
    }
    if matches!(req.provider.as_str(), "opencode" | "opencode-go") {
        let capabilities =
            busbar_providers::caps::get_capabilities_for_model(&req.provider, &req.model);
        crate::output_budget::clamp_output_budget(
            &mut body,
            capabilities.reasoning,
            capabilities.max_output,
        );
    }
    // Gemini's native API picks streaming by URL and rejects the field.
    if req.stream && !is_gemini {
        body["stream"] = json!(true);
        // Without it a chat stream reports no token counts, so usage and budgets would read zero.
        if mode == ExecutorMode::OpenAi
            && req.upstream.format == ProviderFormat::OpenAi
            && (req.provider == "openai" || req.provider.starts_with("openai-compatible-"))
        {
            crate::output_budget::include_stream_usage(&mut body);
        }
    }
    if mode == ExecutorMode::OpenAi
        && req.upstream.format == ProviderFormat::OpenAi
        && body.get("model").is_some()
        && body.get("messages").is_some()
    {
        body = crate::openai_response::normalize_chat_request(&body);
    }
    if (matches!(mode, ExecutorMode::OpenAi | ExecutorMode::Claude)
        || (mode == ExecutorMode::Gemini && req.upstream.format == ProviderFormat::GeminiOpenAi))
        && body.get("model").is_some()
        && body.get("messages").is_some()
    {
        body = crate::deterministic_body::canonical_chat_body(body);
    }
    if !body.is_object() {
        return Err(Error::bad_request(
            "executor request body must be a JSON object",
        ));
    }
    // The Claude subscription lane shapes and signs the body only now, after every conversion
    // above, so its `cch` covers the bytes that are sent.
    let mut claude_finish = crate::claude_wire::ClaudeFinish::default();
    if mode == ExecutorMode::Claude
        && req.upstream.format == ProviderFormat::Claude
        && let Some(finalizer) = crate::claude_wire::claude_finalizer()
    {
        claude_finish = finalizer(&mut body);
    }
    let mut lane_response = None;
    if let Some(project) = &project_lane {
        match crate::gemini_lane::run(&client, &req, project, &body).await? {
            crate::gemini_lane::Outcome::Failure(failure) => {
                return Ok(ExecResponse {
                    status: failure.status,
                    headers: failure.headers,
                    body: ExecBody::Buffered(failure.body),
                    metrics: Arc::new(ExecMetrics::default()),
                });
            }
            crate::gemini_lane::Outcome::Response(response, stream) => {
                req.stream = stream;
                lane_response = Some(response);
            }
        }
    }
    let mut request = client.post(&target_url).json(&body);
    if let Some(header) = &req.upstream.auth_header {
        let value = match req.upstream.auth_scheme {
            AuthScheme::Bearer => format!("Bearer {}", req.credential),
            AuthScheme::Raw => req.credential.clone(),
        };
        request = request.header(header, value);
    }
    if is_gemini
        && matches!(
            req.upstream.format,
            ProviderFormat::GeminiNative | ProviderFormat::GeminiCli
        )
    {
        if req.provider != "vertex" {
            request = request.header("user-agent", "antigravity/1.11.3");
        }
        if req.upstream.format == ProviderFormat::GeminiCli {
            request = request.header("x-goog-api-client", "gl-node/22.14.0");
        }
    }
    if req.stream {
        request = request.header("accept", "text/event-stream");
    }
    let mut request_headers = http::HeaderMap::new();
    for (name, value) in &req.upstream.headers {
        if name.eq_ignore_ascii_case("accept-encoding")
            && let Ok(value) = http::header::HeaderValue::from_str(value)
        {
            request_headers.insert(http::header::ACCEPT_ENCODING, value);
        }
    }
    let mut configured_headers = http::HeaderMap::new();
    for (name, value) in &req.upstream.headers {
        let name = http::header::HeaderName::from_bytes(name.as_bytes()).map_err(|error| {
            Error::bad_request(format!("invalid upstream header name: {error}"))
        })?;
        let value = http::header::HeaderValue::from_str(value).map_err(|error| {
            Error::bad_request(format!("invalid upstream header value: {error}"))
        })?;
        configured_headers.insert(name, value);
    }
    for (name, value) in &claude_finish.headers {
        if let (Ok(name), Ok(value)) = (
            http::header::HeaderName::from_bytes(name.as_bytes()),
            http::header::HeaderValue::from_str(value),
        ) {
            configured_headers.insert(name, value);
        }
    }
    // Match Node's undici fetch (user-agent "node"); an operator header always wins.
    if mode == ExecutorMode::OpenAi && !configured_headers.contains_key(http::header::USER_AGENT) {
        request = request.header(http::header::USER_AGENT, "node");
    }
    request = request.headers(configured_headers.clone());
    if req.stream && !configured_headers.contains_key(http::header::ACCEPT_ENCODING) {
        request = request.header(http::header::ACCEPT_ENCODING, "identity");
        request_headers.insert(
            http::header::ACCEPT_ENCODING,
            http::header::HeaderValue::from_static("identity"),
        );
    }
    let compress_request = mode == ExecutorMode::Claude
        && crate::gzip_request::eligible(
            &target_url,
            req.proxy_url.as_deref(),
            &request_headers,
            serde_json::to_vec(&body)?.len(),
        );
    if compress_request {
        let bytes = serde_json::to_vec(&body)?;
        let compressed = crate::gzip_request::compress(&bytes)
            .map_err(|error| Error::Transport(format!("gzip request encoding failed: {error}")))?;
        request = client
            .post(&target_url)
            .body(compressed)
            .header(http::header::CONTENT_TYPE, "application/json")
            .header(http::header::CONTENT_ENCODING, "gzip");
        if let Some(header) = &req.upstream.auth_header {
            let value = match req.upstream.auth_scheme {
                AuthScheme::Bearer => format!("Bearer {}", req.credential),
                AuthScheme::Raw => req.credential.clone(),
            };
            request = request.header(header, value);
        }
        if req.stream {
            request = request.header("accept", "text/event-stream");
        }
        request = request.headers(configured_headers.clone());
    }
    let reopen = (req.stream
        && stream_recovery_enabled(
            req.stream_recovery_enabled,
            std::env::var("STREAM_RECOVERY_ENABLED").ok().as_deref(),
        ))
    .then(|| request.try_clone())
    .flatten();
    // Go `executor/openai.go`: only the Chat passthrough lane extends a `length` stop.
    let extend = (req.stream
        && mode == ExecutorMode::OpenAi
        && req.upstream.format == ProviderFormat::OpenAi
        && req.client_format == ClientFormat::Chat
        && stream_recovery_enabled(
            req.stream_length_continuation_enabled,
            std::env::var("STREAM_LENGTH_CONTINUATION_ENABLED").ok().as_deref(),
        ))
    .then(|| request.try_clone())
    .flatten();
    let response = match lane_response {
        Some(response) => response,
        None => {
            let built = request.build().map_err(|error| {
                Error::bad_request(format!("invalid upstream request: {error}"))
            })?;
            let mut egress = crate::proxy::Egress::new(
                &pool,
                req.proxy_url.as_deref(),
                "rustls",
                client.dial_url(&target_url),
                allow_private,
            );
            egress.header_timeout = crate::pool::response_header_timeout_for(&req.provider);
            egress.do_request(built).await?
        }
    };
    respond(
        req,
        mode,
        response,
        idle_timeout,
        TailCtx {
            lane: project_lane.is_some(),
            is_gemini,
            reopen,
            extend,
            request_headers,
            configured_headers,
            compress_request,
            client,
            target_url,
            body,
            translator,
            client_tools,
            tool_names: claude_finish.tool_names,
        },
    )
    .await
}

/// Everything the response half needs from the request half; a prepared response has none of it.
pub(crate) struct TailCtx {
    lane: bool,
    is_gemini: bool,
    reopen: Option<reqwest::RequestBuilder>,
    /// The request that opened the stream, for the one bounded `length` continuation.
    extend: Option<reqwest::RequestBuilder>,
    request_headers: http::HeaderMap,
    configured_headers: http::HeaderMap,
    compress_request: bool,
    client: crate::relay::EgressClient,
    target_url: String,
    body: Value,
    translator: Option<Box<dyn StreamTranslator>>,
    /// The freeform tools a Responses client declared; their calls are replayed in the custom shape.
    client_tools: responses::ClientTools,
    /// The cloaked tool names of the Claude subscription lane, restored before the client reads.
    tool_names: Option<std::collections::HashMap<String, String>>,
}

/// A buffered upstream body. A failure page is read at most `UPSTREAM_ERR_LIMIT` bytes (Go
/// `io.LimitReader(resp.Body, constants.UpstreamErrLimit)`): an upstream that streams an endless
/// error must not grow the router's memory.
pub(crate) async fn read_response_body(response: reqwest::Response) -> Result<Bytes> {
    use futures::StreamExt as _;
    let transport = |error: reqwest::Error| Error::Transport(error.without_url().to_string());
    if response.status().is_success() {
        return response.bytes().await.map_err(transport);
    }
    let limit = busbar_policy::constants::UPSTREAM_ERR_LIMIT;
    let mut stream = response.bytes_stream();
    let mut body = Vec::new();
    while let Some(chunk) = stream.next().await {
        body.extend_from_slice(&chunk.map_err(transport)?);
        if body.len() >= limit {
            body.truncate(limit);
            break;
        }
    }
    Ok(Bytes::from(body))
}

/// Go `bufferedNonStreamBody`: an event stream forced onto a non-streaming request is read under
/// the stall watchdog, so an upstream that goes quiet mid-body fails over with a 502 (#2322)
/// instead of holding the client for good. A JSON body is one document and needs no watchdog.
async fn buffered_body(response: reqwest::Response, idle_timeout: Duration) -> Result<Bytes> {
    let event_stream = response
        .headers()
        .get(http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.trim_start().to_ascii_lowercase().starts_with("text/event-stream"));
    if !event_stream {
        return response.bytes().await.map_err(|e| Error::Transport(e.without_url().to_string()));
    }
    let mut upstream = Box::pin(response.bytes_stream());
    let mut body = Vec::new();
    loop {
        match crate::stall::next_chunk(&mut upstream, idle_timeout).await {
            Ok(Some(chunk)) => body.extend_from_slice(&chunk),
            Ok(None) => return Ok(Bytes::from(body)),
            Err(Error::Transport(cause)) if cause == "stream stall timeout" => {
                return Err(crate::providers::codex::stalled_while_buffering());
            }
            Err(error) => return Err(error),
        }
    }
}

/// Runs an already-sent upstream response through the shared translation tail. The OpenCode
/// lanes send their own requests (stealth headers, rotation, first-event gate) and hand the
/// settled response here.
pub(crate) async fn respond_prepared(
    req: ExecRequest,
    mode: ExecutorMode,
    response: reqwest::Response,
) -> Result<ExecResponse> {
    let client = shared_http_pool()
        .client(None, "rustls", "http://127.0.0.1/", true)
        .await?;
    let client = crate::relay::EgressClient::direct((*client).clone());
    let idle_timeout = provider_stall_timeout(&req);
    let mut client_tools = responses::ClientTools::default();
    if req.client_format == ClientFormat::Responses {
        // Only the names are wanted; a body the converter refuses declares none that could replay.
        let _ = responses_to_chat_body(&req.body, &mut client_tools);
    }
    respond(
        req,
        mode,
        response,
        idle_timeout,
        TailCtx {
            lane: false,
            is_gemini: false,
            reopen: None,
            extend: None,
            request_headers: http::HeaderMap::new(),
            configured_headers: http::HeaderMap::new(),
            compress_request: false,
            client,
            target_url: String::new(),
            body: Value::Null,
            translator: None,
            client_tools,
            tool_names: None,
        },
    )
    .await
}

async fn respond(
    req: ExecRequest,
    mode: ExecutorMode,
    response: reqwest::Response,
    idle_timeout: Duration,
    tail: TailCtx,
) -> Result<ExecResponse> {
    let TailCtx {
        lane: project_lane_present,
        is_gemini,
        reopen,
        extend,
        request_headers,
        configured_headers,
        compress_request,
        client,
        target_url,
        body,
        mut translator,
        client_tools,
        tool_names,
    } = tail;
    let status = response.status().as_u16();
    let mut headers = response.headers().clone();
    crate::header_quota_capture::capture_quota_headers(&req, &headers);
    let metrics = Arc::new(ExecMetrics::default());
    if !(200..300).contains(&status) {
        let bytes = read_response_body(response).await?;
        let mut retry_body = Bytes::from(serde_json::to_vec(&body)?);
        // Go `forwardRequest`: any provider on the Chat lane gets one replay with the forced pin
        // relaxed when its refusal names `tool_choice`.
        if mode == ExecutorMode::OpenAi
            && req.upstream.format == ProviderFormat::OpenAi
            && crate::providers::deepseek::downgrade_rejected_tool_choice(
                &mut retry_body,
                status,
                &bytes,
            )
        {
            let retry_value: Value = serde_json::from_slice(&retry_body)?;
            let mut retry = client.post(&target_url).json(&retry_value);
            if let Some(header) = &req.upstream.auth_header {
                let value = match req.upstream.auth_scheme {
                    AuthScheme::Bearer => format!("Bearer {}", req.credential),
                    AuthScheme::Raw => req.credential.clone(),
                };
                retry = retry.header(header, value);
            }
            if req.stream {
                retry = retry.header("accept", "text/event-stream");
            }
            retry = retry.headers(configured_headers.clone());
            let response = send_request(retry)
                .await
                .map_err(|error| Error::Transport(error.without_url().to_string()))?;
            let status = response.status().as_u16();
            let headers = response.headers().clone();
            let bytes = read_response_body(response).await?;
            return Ok(ExecResponse {
                status,
                headers,
                body: ExecBody::Buffered(bytes),
                metrics,
            });
        }
        if compress_request && crate::gzip_request::refusal(status, &headers, &bytes) {
            crate::gzip_request::latch(&target_url);
            let mut retry = client.post(&target_url).json(&body);
            if let Some(header) = &req.upstream.auth_header {
                let value = match req.upstream.auth_scheme {
                    AuthScheme::Bearer => format!("Bearer {}", req.credential),
                    AuthScheme::Raw => req.credential.clone(),
                };
                retry = retry.header(header, value);
            }
            if req.stream {
                retry = retry.header("accept", "text/event-stream");
            }
            retry = retry.headers(configured_headers.clone());
            let retry_response = send_request(retry)
                .await
                .map_err(|error| Error::Transport(error.without_url().to_string()))?;
            let retry_status = retry_response.status().as_u16();
            let retry_headers = retry_response.headers().clone();
            let retry_bytes = read_response_body(retry_response).await?;
            return Ok(ExecResponse {
                status: retry_status,
                headers: retry_headers,
                body: ExecBody::Buffered(retry_bytes),
                metrics,
            });
        }
        let bytes = crate::gzip::unwrap_identity_gzip(&request_headers, &mut headers, bytes);
        if mode == ExecutorMode::Claude
            && req.client_format != ClientFormat::Claude
            && status == 400
            && let Ok(error) = serde_json::from_slice::<Value>(&bytes)
            && let Some(message) = error.pointer("/error/message").and_then(Value::as_str)
            && let Some(recovered) = busbar_translator::claude::thinking_store::global_store()
                .thinking_recovery_body(message, &body)
        {
            let mut retry = client.post(&target_url).json(&recovered);
            if let Some(header) = &req.upstream.auth_header {
                let value = match req.upstream.auth_scheme {
                    AuthScheme::Bearer => format!("Bearer {}", req.credential),
                    AuthScheme::Raw => req.credential.clone(),
                };
                retry = retry.header(header, value);
            }
            retry = retry.headers(configured_headers.clone());
            let retry = send_request(retry)
                .await
                .map_err(|error| Error::Transport(error.without_url().to_string()))?;
            let retry_status = retry.status().as_u16();
            let retry_headers = retry.headers().clone();
            let retry_bytes = read_response_body(retry).await?;
            return Ok(ExecResponse {
                status: retry_status,
                headers: retry_headers,
                body: ExecBody::Buffered(retry_bytes),
                metrics,
            });
        }
        return Ok(ExecResponse {
            status,
            headers,
            body: ExecBody::Buffered(bytes),
            metrics,
        });
    }
    if !req.stream {
        let bytes = buffered_body(response, idle_timeout).await?;
        let bytes = crate::gzip::unwrap_identity_gzip(&request_headers, &mut headers, bytes);
        // Go `handleJSONResponse`: Cline answers `{"success":true,"data":{...}}`.
        let bytes = bytes.slice_ref(busbar_translator::shared::response_content::unwrap_cline_envelope(&bytes));
        // Go `jsonResponse`: an upstream that ignores `stream:false` answers with an event stream;
        // fold it into one completion, or fail over when it carries none.
        let bytes = if mode == ExecutorMode::OpenAi && crate::zero_content::looks_like_sse(&bytes) {
            match crate::forced_sse::sse_to_chat_json(&bytes) {
                Some(folded) => Bytes::from(serde_json::to_vec(&folded)?),
                None => {
                    return Err(Error::Upstream {
                        status: 502,
                        body: "upstream event stream carried no completion chunk".into(),
                    });
                }
            }
        } else if let Some(leading) =
            // Go `extractLeadingJSONObject` (#4733): `{...}data: [DONE]` on a non-streaming reply.
            busbar_translator::shared::response_content::extract_leading_json_object(&bytes)
        {
            bytes.slice_ref(leading)
        } else {
            bytes
        };
        // Go `jsonResponse`: a blank 200 is the 502-class failure the combo loop rotates on.
        if mode != ExecutorMode::Gemini
            && bytes.trim_ascii().is_empty()
            && let Some((status, body)) = crate::completion::empty_upstream_error(&bytes)
        {
            return Err(Error::Upstream { status, body });
        }
        // Go `handleGeminiNonStream` (the antigravity/gemini-cli lane): a body the Gemini decoder
        // rejects is written back raw under a 200, unlike the opencode-go lane's 502.
        if project_lane_present && serde_json::from_slice::<Value>(&bytes).is_err() {
            headers.insert(
                http::header::CONTENT_TYPE,
                http::HeaderValue::from_static("application/json"),
            );
            return Ok(ExecResponse {
                status,
                headers,
                body: ExecBody::Buffered(bytes),
                metrics,
            });
        }
        let mut value: Value = serde_json::from_slice(&bytes)
            .map_err(|e| {
            if mode == ExecutorMode::Gemini {
                // Go `geminiNonStream`: an unusable 200 body is the 502-class failure the combo loop rotates on.
                Error::Upstream {
                    status: 502,
                    body: format!("upstream returned an unusable Gemini body: {e}"),
                }
            } else {
                Error::Transport(format!("invalid upstream JSON: {e}"))
            }
        })?;
        if let Some(names) = &tool_names {
            crate::claude_decloak::decloak_claude_response_value(&mut value, names);
        }
        let value = if project_lane_present {
            busbar_translator::gemini::antigravity::unwrap_antigravity_response(&value)
        } else {
            value
        };
        let probe = crate::anti_flaky::zero_content_probe();
        if req.upstream.format == ProviderFormat::Claude {
            // Go `captureClaudeThinking`: remember issued signatures and replay blocks for non-Claude clients.
            if let Some(content) = value.get("content").and_then(Value::as_array) {
                let store = busbar_translator::claude::thinking_store::global_store();
                store.remember_signatures(content, &req.provider, &req.model);
                if req.client_format != ClientFormat::Claude {
                    store.store(content, &req.provider, &req.model, &req.connection_id);
                }
            }
        }
        if probe == Some(true) && crate::anti_flaky::is_flaky_response(&bytes) {
            return Err(Error::Upstream {
                status: 502,
                body: crate::anti_flaky::flaky_failure_body(
                    crate::anti_flaky::flaky_response_reason(&bytes),
                ),
            });
        }
        // The last combo member serves its flaky answer instead of failing it.
        let serve_flaky = probe == Some(false) && crate::anti_flaky::is_flaky_response(&bytes);
        if probe.is_none() && crate::anti_flaky::is_degenerate_response(&bytes) {
            return Err(Error::Upstream {
                status: 502,
                body: "upstream returned degenerate repeated content".into(),
            });
        }
        if let Some(text) = response_text(&value)
            && crate::error_banner::is_error_banner_text(&text)
        {
            return Err(Error::Upstream {
                status: 502,
                body: format!("upstream returned an error banner: {text}"),
            });
        }
        if !serve_flaky
            && !(mode == ExecutorMode::Gemini
                && matches!(
                    req.upstream.format,
                    ProviderFormat::GeminiNative | ProviderFormat::GeminiCli
                ))
            && let Some((status, message)) = crate::completion::empty_upstream_error(&bytes)
        {
            return Err(Error::Upstream {
                status,
                body: message,
            });
        }
        // Native Gemini becomes a Chat completion first, whatever the client speaks.
        let native_gemini = mode == ExecutorMode::Gemini
            && matches!(
                req.upstream.format,
                ProviderFormat::GeminiNative | ProviderFormat::GeminiCli
            );
        // Go `geminiNonStream`: a 200 carrying the provider's own error envelope is that failure,
        // not an empty completion.
        if native_gemini && let Some(error) = crate::sse_inband::inband_error_failure(&bytes) {
            return Err(error);
        }
        let (value, chat_bytes) = if native_gemini {
            let (chat, usage) = gemini::translate_gemini_response_to_openai(
                &value,
                &crate::gemini_stores::GEMINI_STORES,
            )
            .map_err(|error| Error::Upstream {
                status: 502,
                body: format!(
                    "upstream returned an unusable Gemini response with status 200: {error}"
                ),
            })?;
            metrics.set_usage(usage);
            let chat_bytes = Bytes::from(serde_json::to_vec(&chat)?);
            (chat, chat_bytes)
        } else {
            (value, bytes)
        };
        if req.upstream.format == ProviderFormat::GeminiOpenAi {
            crate::gemini_stores::GEMINI_STORES.remember_chat_signatures(&value, &req);
        }
        // Go checks the Chat-shaped completion, before it is converted for the client.
        if mode == ExecutorMode::Gemini
            && !value
                .get("choices")
                .and_then(Value::as_array)
                .is_some_and(|choices| !choices.is_empty())
        {
            return Err(Error::Upstream {
                status: 502,
                body: "upstream returned no Gemini completion".into(),
            });
        }
        // Usage is read from the upstream's own reply: a converted one has lost the cache counters.
        let upstream_usage = match req.upstream.format {
            ProviderFormat::Claude => value.get("usage").map(claude::parse_claude_usage),
            ProviderFormat::OpenAiResponses => None,
            _ => value.get("usage").map(claude::parse_openai_usage),
        };
        // Go `jsonResponse` leaves a Chat completion bound for a Chat client as the upstream sent
        // it: no key reordering, no number rewriting.
        let verbatim = tool_names.is_none()
            && !project_lane_present
            && !native_gemini
            && req.client_format == ClientFormat::Chat
            && !matches!(
                req.upstream.format,
                ProviderFormat::Claude | ProviderFormat::OpenAiResponses
            );
        let converted = match mode {
            _ if req.upstream.format == ProviderFormat::OpenAiResponses
                && req.client_format == ClientFormat::Responses =>
            {
                let mut value = value;
                crate::responses_bridge::strip_client_metadata(&mut value);
                value
            }
            _ if req.upstream.format == ProviderFormat::OpenAiResponses
                && req.client_format == ClientFormat::Chat =>
            {
                crate::openai_response::responses_to_chat(&value)
            }
            _ if req.upstream.format == ProviderFormat::Claude
                && req.client_format == ClientFormat::Claude =>
            {
                value
            }
            _ if req.upstream.format == ProviderFormat::Claude
                && req.client_format == ClientFormat::Responses =>
            {
                let chat = claude::translate_claude_response_to_openai(&value);
                serde_json::from_slice(&responses::chat_response_to_responses_for(
                    &serde_json::to_vec(&chat)?,
                    &client_tools,
                )?)?
            }
            _ if req.upstream.format == ProviderFormat::Claude => {
                claude::translate_claude_response_to_openai(&value)
            }
            _ if req.upstream.format == ProviderFormat::OpenAiResponses
                && req.client_format == ClientFormat::Claude =>
            {
                claude::translate_openai_response_to_claude_for(
                    &crate::openai_response::responses_to_chat(&value),
                    &own_schema_tools(&req.body),
                )
            }
            _ if req.client_format == ClientFormat::Claude => {
                claude::translate_openai_response_to_claude_for(&value, &own_schema_tools(&req.body))
            }
            _ if req.client_format == ClientFormat::Responses => {
                serde_json::from_slice(&responses::chat_response_to_responses_for(&chat_bytes, &client_tools)?)?
            }
            _ => value,
        };
        if let Some(usage) = upstream_usage {
            metrics.set_usage(usage);
        } else if let Some(usage) = converted.get("usage") {
            metrics.set_usage(claude::parse_openai_usage(usage));
        } else if let Some(usage) = busbar_translator::shared::response_usage::parse_ollama_usage(&chat_bytes) {
            // Ollama's native shape carries its counters at the top level.
            metrics.set_usage(usage);
        }
        headers.insert(
            http::header::CONTENT_TYPE,
            http::HeaderValue::from_static("application/json"),
        );
        return Ok(ExecResponse {
            status,
            headers,
            body: ExecBody::Buffered(if verbatim {
                chat_bytes
            } else {
                Bytes::from(serde_json::to_vec(&converted)?)
            }),
            metrics,
        });
    }
    let started = req.started;
    // An OpenAI-compatible upstream that ignores `stream: true` answers one JSON completion;
    // replay it as the minimal SSE a streaming client expects instead of failing the turn.
    let content_type = headers
        .get(http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    // Go `isOllamaNDJSONResponse`: Ollama's native stream is NDJSON, relayed as sent under its own
    // media type; the document check below would read it as one unparseable body.
    if matches!(req.provider.as_str(), "ollama" | "ollama-local")
        && content_type.contains("application/x-ndjson")
    {
        let raw: ByteStream = Box::pin(
            response
                .bytes_stream()
                .map(|chunk| chunk.map_err(|error| Error::Transport(error.without_url().to_string()))),
        );
        return Ok(ExecResponse {
            status,
            headers,
            body: ExecBody::Stream(raw),
            metrics,
        });
    }
    // Go `ForwardOpenAI`: a 200 that is not labelled an event stream is sniffed, not buffered whole.
    let json_completion = req.upstream.format == ProviderFormat::OpenAi
        && !is_gemini
        && !content_type.contains("text/event-stream");
    let mut upstream = if json_completion {
        let mut raw: crate::recovery::RecoveryStream = Box::pin(
            response
                .bytes_stream()
                .map(|chunk| chunk.map_err(|error| crate::recovery::read_error_text(&error))),
        );
        // Go `sniffStreamHead`: stop at the first complete field line so a live stream is not held.
        let mut head = Vec::new();
        while head.len() < 1024
            && !head
                .iter()
                .position(|byte| !matches!(byte, b'\n' | b'\r'))
                .is_some_and(|start| head[start..].contains(&b'\n'))
        {
            let next = crate::connect_budget::until_headers(
                FIRST_EVENT_TIMEOUT.min(idle_timeout),
                raw.next(),
            )
            .await
            .map_err(|_| Error::Transport("stream first event timeout".into()))?;
            match next {
                Some(Ok(chunk)) => head.extend_from_slice(&chunk),
                Some(Err(error)) => return Err(Error::Transport(error)),
                None => break,
            }
        }
        if crate::zero_content::looks_like_sse(&head) {
            // An event stream the provider mislabelled: the sniffed head goes back ahead of the
            // live remainder.
            let replay = futures::stream::once(async move { Ok::<Bytes, String>(Bytes::from(head)) });
            crate::recovery::recover_stream(replay.chain(raw), reopen)
        } else {
        while let Some(chunk) = raw.next().await {
            head.extend_from_slice(&chunk.map_err(Error::Transport)?);
        }
        let bytes = crate::gzip::unwrap_identity_gzip(&request_headers, &mut headers, Bytes::from(head));
        // An HTML page, a blank body or an error envelope behind a 200 is the 502 the combo loop
        // rotates on, not an empty completion.
        if let Some((status, message)) = crate::completion::empty_upstream_error(&bytes) {
            return Err(Error::Upstream { status, body: message });
        }
        let replay = match serde_json::from_slice::<Value>(&bytes) {
            Ok(completion)
                if completion.get("choices").is_some_and(Value::is_array)
                    && completion.pointer("/choices/0/message/tool_calls").is_none() =>
            {
                headers.insert(
                    http::header::CONTENT_TYPE,
                    http::HeaderValue::from_static("text/event-stream"),
                );
                headers.remove(http::header::CONTENT_LENGTH);
                Bytes::from(crate::providers::opencode_hosted_web::openai_json_to_sse(
                    &completion,
                ))
            }
            _ => bytes,
        };
        crate::recovery::recover_stream(
            futures::stream::once(async move { Ok::<Bytes, String>(replay) }),
            None,
        )
        }
    } else if crate::gzip::answers_gzip_despite_identity(&request_headers, &headers) {
        let upstream = response
            .bytes_stream()
            .map(|chunk| chunk.map_err(|error| crate::recovery::read_error_text(&error)));
        headers.remove(http::header::CONTENT_ENCODING);
        headers.remove(http::header::CONTENT_LENGTH);
        crate::recovery::recover_stream(
            Box::pin(crate::gzip::gunzip_stream(Box::pin(upstream))),
            reopen,
        )
    } else {
        let upstream = response
            .bytes_stream()
            .map(|chunk| chunk.map_err(|error| crate::recovery::read_error_text(&error)));
        crate::recovery::recover_stream(upstream, reopen)
    };
    if req.provider == "codex" && req.upstream.format == ProviderFormat::OpenAiResponses {
        upstream =
            crate::codex_bootstrap::peek_with_timeout(upstream, started, idle_timeout).await?;
    }
    let mut peeker = crate::stream_peeker::StreamContentPeeker::new();
    let mut peeked = Vec::new();
    loop {
        let peek_timeout = if peeked.is_empty() {
            FIRST_EVENT_TIMEOUT.min(idle_timeout)
        } else {
            idle_timeout
        };
        let next = crate::connect_budget::until_headers(peek_timeout, upstream.next())
            .await
            .map_err(|_| Error::Transport("stream first event timeout".into()))?
            .transpose()
            .map_err(|error| Error::Transport(error.to_string()))?;
        let Some(chunk) = next else {
            break;
        };
        let Some(committed) = peeker.push(chunk) else {
            continue;
        };
        // A chunk can carry an `event: error` label line ahead of its data line, or several frames.
        let inband = peeker
            .error_first()
            .then(|| committed.split(|byte| *byte == b'\n').find_map(|line| crate::sse_inband::detect_inband_error(line).map(|found| (found, line))))
            .flatten();
        if let Some(((status, message), line)) = inband
            && !(codex_stream_provider(&req.provider)
                && req.upstream.format == ProviderFormat::OpenAiResponses)
        {
            // Go `ErrStreamingPreOutputQuota`: a billing-quota frame before any output is the
            // account's fault, so the combo rotates instead of stopping on an in-band error.
            if let Some(code) = crate::sse_inband::inband_billing_quota_code(line) {
                return Err(crate::sse_copy::SseCopyError::PreOutputQuota { code, message }.into_error());
            }
            return Err(Error::Upstream {
                status,
                body: message,
            });
        }
        peeked.push(committed);
        break;
    }
    if peeked.is_empty() {
        match peeker.finish() {
            // A Codex Responses stream may legitimately end on a bare `[DONE]`; the nonstream
            // fold still rejects a body with no terminal event.
            Err("streaming upstream finished without content")
                if req.provider == "codex"
                    && req.upstream.format == ProviderFormat::OpenAiResponses =>
            {
                peeked.push(Bytes::from_static(b"data: [DONE]\n\n"));
            }
            // Go `handleStreamResponse`: a Responses client on the Chat bridge never reaches the
            // peek; the bridge closes the turn itself, so an empty stream is still served.
            Err("streaming upstream finished without content")
                if req.stream
                    && req.client_format == ClientFormat::Responses
                    && req.upstream.format == ProviderFormat::OpenAi =>
            {
                peeked.push(Bytes::from_static(b"data: [DONE]\n\n"));
            }
            Err(message) => return Err(Error::Transport(message.into())),
            Ok(Some(remaining)) => peeked.push(remaining),
            Ok(None) => {}
        }
    }
    if peeked.is_empty() {
        return Err(Error::Transport(
            "upstream event stream carried no completion chunk".into(),
        ));
    }
    let replay = futures::stream::iter(peeked.into_iter().map(Ok::<Bytes, String>));
    upstream = Box::pin(replay.chain(upstream));
    if let Some(extend) = extend
        && let Some(eligible) = crate::length_continuation::eligible(&body)
    {
        upstream = crate::length_continuation::extend_stream(
            upstream,
            extend,
            body.clone(),
            eligible.client_limit,
        );
    }
    let is_claude = req.upstream.format == ProviderFormat::Claude;
    let mut parser = SseParser::new();
    let mut convert = if req.client_format == ClientFormat::Responses
        && req.upstream.format == ProviderFormat::OpenAiResponses
    {
        None
    } else if req.client_format == ClientFormat::Chat
        && req.upstream.format == ProviderFormat::OpenAiResponses
    {
        Some(
            Box::new(crate::providers::codex_stream::CodexStream::default())
                as Box<dyn StreamTranslator>,
        )
    } else if is_gemini {
        // Native Gemini frames become Chat chunks first; a Messages or Responses client then
        // reads them through its own translator.
        let chat = Box::new(gemini::GeminiStreamTranslator::new(
            gemini::GeminiStreamState {
                model: req.model.clone(),
                session_id: if project_lane_present {
                    crate::gemini_lane::lane_session(&req).to_owned()
                } else {
                    req.session_id.clone()
                },
                api_key_id: req.api_key_id.clone(),
                ..Default::default()
            },
            &crate::gemini_stores::GEMINI_STORES,
        )) as Box<dyn StreamTranslator>;
        Some(match req.client_format {
            ClientFormat::Claude => Box::new(crate::claude_wire::Chain(vec![
                chat,
                Box::new(
                    claude::OpenAiToClaudeStream::new()
                        .with_own_schema_tools(own_schema_tools(&req.body)),
                ),
            ])) as Box<dyn StreamTranslator>,
            ClientFormat::Responses => Box::new(crate::claude_wire::Chain(vec![
                chat,
                Box::new(responses_stream(&req.model, &client_tools)),
            ])),
            _ => chat,
        })
    } else if req.client_format == ClientFormat::Claude
        && req.upstream.format == ProviderFormat::OpenAiResponses
    {
        // Responses events become Chat chunks, which the Messages writer then reads.
        translator.take().map(|messages| {
            Box::new(crate::claude_wire::Chain(vec![
                Box::new(crate::providers::codex_stream::CodexStream::default()),
                messages,
            ])) as Box<dyn StreamTranslator>
        })
    } else if req.client_format == ClientFormat::Claude && !is_claude {
        translator.take()
    } else if req.client_format == ClientFormat::Responses && !is_claude {
        Some(Box::new(responses_stream(&req.model, &client_tools)) as Box<dyn StreamTranslator>)
    } else if req.client_format == ClientFormat::Responses && is_claude {
        Some(Box::new(crate::claude_wire::Chain(vec![
            Box::new(claude::ClaudeToOpenAiStream::new()),
            Box::new(responses_stream(&req.model, &client_tools)),
        ])) as Box<dyn StreamTranslator>)
    } else if req.client_format == ClientFormat::Chat && is_claude {
        Some(Box::new(claude::ClaudeToOpenAiStream::new()) as Box<dyn StreamTranslator>)
    } else {
        translator.take()
    };
    // Go `SSECopy`: a Chat client on an OpenAI-shaped upstream gets the raw relay that keeps the
    // stream compliant (terminal frame before `[DONE]`, error frame on a dead stream, in-band
    // provider errors swallowed and failed). Metrics still read the parsed events below.
    let mut copier = (convert.is_none() && req.client_format == ClientFormat::Chat).then(|| {
        crate::sse_copy::SseCopier::new(
            crate::sse_error::StreamErrorFormat::OpenAi,
            vec![Box::new(|payload: &[u8]| {
                std::str::from_utf8(payload)
                    .ok()
                    .and_then(crate::cache_hit_aliases::normalize_flat_cache_hit_payload)
                    .map_or_else(|| payload.to_vec(), String::into_bytes)
            })],
        )
    });
    let metrics_out = metrics.clone();
    let first_timeout =
        if req.provider == "antigravity" && req.model.to_ascii_lowercase().contains("flash") {
            GEMINI_FLASH_FIRST_EVENT_TIMEOUT
        } else {
            FIRST_EVENT_TIMEOUT
        };
    let mut decloaker = tool_names
        .filter(|_| is_claude)
        .map(crate::ClaudeStreamDecloaker::new);
    let claude_client = req.client_format == ClientFormat::Claude;
    let capture_claude_thinking = is_claude && req.upstream.format == ProviderFormat::Claude;
    let claude_capture_store = busbar_translator::claude::thinking_store::global_store();
    let mut streamed_thinking = Vec::new();
    let claude_passthrough = claude_client && is_claude;
    let codex_client =
        codex_stream_provider(&req.provider) && req.upstream.format == ProviderFormat::OpenAiResponses;
    let stream: ByteStream = Box::pin(try_stream! {
        let mut saw_frame = false;
        let mut saw_done = false;
        // A Claude client is owed `message_stop`; once it was delivered the answer stands even if the
        // upstream dies afterwards (Go handleClaudeMessagesStream sawTerminal).
        let mut saw_terminal = false;
        // Go `handleClaudeMessagesStream`, translation branch: a provider error event on a Claude
        // upstream is held, not relayed; only a stream that never reached its terminal frame fails.
        let mut deferred_inband: Option<(u16, String)> = None;
        let mut saw_claude_terminal = false;
        let mut codex_has_content = false;
        let mut claude_usage: Option<busbar_core::Usage> = None;
        loop {
            let timeout = if saw_frame { idle_timeout } else { first_timeout.min(idle_timeout) };
            // Go `ScanStreamWithDeadline`: once the translator owes the client its terminal event,
            // an upstream that goes quiet (no usage trailer, connection held open) is released.
            let completion_owed = convert.as_ref().is_some_and(|translator| translator.completion_pending());
            let timeout = if completion_owed { timeout.min(pending_completion_flush_timeout()) } else { timeout };
            let chunk = match crate::stall::next_chunk(&mut upstream, timeout).await {
                Ok(Some(chunk)) => chunk,
                Ok(None) => break,
                Err(Error::Transport(message)) if completion_owed && message == "stream stall timeout" => break,
                Err(_) if claude_client && saw_terminal => break,
                Err(error) => {
                    if let Some(copier) = copier.as_mut() {
                        copier.abort(&error.to_string());
                        let out = copier.take_output();
                        if !out.is_empty() { yield Bytes::from(out); }
                    }
                    Err(error)?
                }
            };
            for event in crate::claude_wire::decloak_frames(&mut decloaker, parser.push(&chunk)) {
                let event = if project_lane_present { crate::gemini_lane::unwrap_event(event) } else { event };
                if capture_claude_thinking
                    && let Ok(value) = serde_json::from_str::<Value>(&event.data)
                    && let Some(block) = value.get("content_block")
                    && matches!(block.get("type").and_then(Value::as_str), Some("thinking" | "redacted_thinking" | "tool_use"))
                {
                    let index = value.get("index").and_then(Value::as_u64).unwrap_or_default() as usize;
                    if streamed_thinking.len() <= index {
                        streamed_thinking.resize_with(index + 1, || Value::Null);
                    }
                    streamed_thinking[index] = block.clone();
                } else if capture_claude_thinking
                    && let Ok(value) = serde_json::from_str::<Value>(&event.data)
                    && value.get("type").and_then(Value::as_str) == Some("content_block_delta")
                    && let Some(delta) = value.get("delta")
                {
                    let index = value.get("index").and_then(Value::as_u64).unwrap_or_default() as usize;
                    // A text block has no slot here; its delta still goes on to the client.
                    if let Some(block) = streamed_thinking.get_mut(index) {
                        match delta.get("type").and_then(Value::as_str) {
                            Some("thinking_delta") => {
                                let current = block.get("thinking").and_then(Value::as_str).unwrap_or_default();
                                let next = format!("{current}{}", delta.get("thinking").and_then(Value::as_str).unwrap_or_default());
                                block["thinking"] = Value::String(next);
                            }
                            Some("signature_delta") => {
                                block["signature"] = delta.get("signature").cloned().unwrap_or(Value::Null);
                            }
                            Some("redacted_thinking_delta") => {
                                block["data"] = delta.get("data").cloned().unwrap_or(Value::Null);
                            }
                            _ => {}
                        }
                    }
                }
                saw_frame = true;
                saw_done |= event.is_done();
                // [DONE] is an OpenAI sentinel some Messages-compatible upstreams append; a strict
                // Claude client cannot parse it.
                if claude_passthrough && event.is_done() { continue; }
                metrics_out.mark_ttft(started);
                if is_claude {
                    claude_usage = claude::accumulate_claude_stream_usage(claude_usage.take(), event.data.as_bytes());
                    if let Some(usage) = claude_usage { metrics_out.set_usage(usage); }
                }
                if let Ok(value) = serde_json::from_str::<Value>(&event.data) {
                    if req.upstream.format == ProviderFormat::GeminiOpenAi {
                        crate::gemini_stores::GEMINI_STORES.remember_chat_signatures(&value, &req);
                    }
                    // A Responses upstream ends on its terminal event, never on `[DONE]`.
                    if req.upstream.format == ProviderFormat::OpenAiResponses
                        && matches!(value.get("type").and_then(Value::as_str), Some("response.completed" | "response.incomplete" | "response.failed" | "response.done"))
                    {
                        saw_done = true;
                    }
                    if req.upstream.format == ProviderFormat::OpenAiResponses && let Some(usage) = busbar_translator::responses::parse_responses_usage(event.data.as_bytes()) {
                        metrics_out.set_usage(usage);
                    }
                    if !is_claude && let Some(usage) = value.get("usage").filter(|usage| !usage.is_null()) { metrics_out.set_usage(claude::parse_openai_usage(usage)); }
                    let defers_inband = is_claude && !claude_client;
                    if defers_inband && (event.data.contains("\"message_delta\"") || event.data.contains("\"message_stop\"")) {
                        saw_claude_terminal = true;
                    }
                    if defers_inband && !saw_claude_terminal && let Some(found) = crate::sse_inband::detect_inband_error(event.data.as_bytes()) {
                        deferred_inband.get_or_insert(found);
                        continue;
                    }
                    if !defers_inband && copier.is_none() && let Some((status, message)) = crate::sse_inband::detect_inband_error(event.data.as_bytes()) {
                        if codex_client && codex_has_content {
                            continue;
                        }
                        let error_format = match req.client_format {
                            ClientFormat::Claude => crate::sse_error::StreamErrorFormat::Claude,
                            _ if is_gemini => crate::sse_error::StreamErrorFormat::Gemini,
                            _ => crate::sse_error::StreamErrorFormat::OpenAi,
                        };
                        yield crate::sse_error::build_stream_error(status, &message, error_format);
                        if codex_client && !codex_has_content {
                            Err(crate::providers::codex::event_failure(
                                &serde_json::from_str::<Value>(&event.data).unwrap_or(Value::Null),
                            ))?;
                        }
                        return;
                    }
                }
                let codex_failed_after_content = codex_client
                    && codex_has_content
                    && serde_json::from_str::<Value>(&event.data).ok().is_some_and(|value| {
                        matches!(value.get("type").and_then(Value::as_str), Some("error" | "response.failed"))
                    });
                if let Some(translator) = convert.as_mut() {
                    let out = if codex_failed_after_content {
                        Vec::new()
                    } else {
                        translator.feed(event)
                    };
                    if codex_client {
                        codex_has_content |= out.iter().any(|event| {
                            serde_json::from_str::<Value>(&event.data).ok()
                                .and_then(|value| value.pointer("/choices/0/delta").cloned())
                                .is_some_and(|delta| delta.as_object().is_some_and(|delta| !delta.is_empty()))
                        });
                    }
                    if let Some(usage) = translator.usage() { metrics_out.set_usage(usage); }
                    for event in out {
                        let encoded = event.encode();
                        saw_terminal |= claude_client && encoded.windows(14).any(|window| window == b"\"message_stop\"");
                        yield encoded;
                    }
                } else if copier.is_some() {
                    // The copier relays the raw bytes after this event loop.
                } else if codex_failed_after_content {
                    continue;
                } else if req.client_format == ClientFormat::Chat {
                    let data = crate::cache_hit_aliases::normalize_flat_cache_hit_payload(&event.data);
                    if let Some(data) = data {
                        yield busbar_core::sse::SseEvent { data, ..event }.encode();
                    } else { yield event.encode(); }
                } else {
                    let encoded = event.encode();
                    saw_terminal |= claude_client && encoded.windows(14).any(|window| window == b"\"message_stop\"");
                    yield encoded;
                }
            }
            if let Some(copier) = copier.as_mut() {
                let fed = copier.feed(&chunk);
                let out = copier.take_output();
                if !out.is_empty() { yield Bytes::from(out); }
                fed.map_err(crate::sse_copy::SseCopyError::into_error)?;
                if copier.is_done() { break; }
            }
        }
        if let Some(copier) = copier.as_mut() {
            if !saw_frame { Err(Error::Transport("empty successful upstream stream".into()))?; }
            let finished = if copier.is_done() { copier.inband_failure() } else { copier.finish() };
            let out = copier.take_output();
            if !out.is_empty() { yield Bytes::from(out); }
            finished.map_err(crate::sse_copy::SseCopyError::into_error)?;
            return;
        }
        for event in crate::claude_wire::decloak_frames(&mut decloaker, parser.finish()) {
            saw_done |= event.is_done();
            let out = if let Some(translator) = convert.as_mut() { translator.feed(event) } else { vec![event] };
            for event in out { yield event.encode(); }
        }
        if let Some((status, message)) = deferred_inband.take().filter(|_| !saw_claude_terminal) {
            // HTTP 200 is out: the turn's real reason goes in-band, and the failure is returned
            // so the fallback layer does not count a served turn.
            if req.client_format == ClientFormat::Responses {
                if let Some(translator) = convert.as_mut() {
                    for event in translator.finish() { yield event.encode(); }
                }
            } else {
                yield crate::sse_error::build_stream_error(status, &message, crate::sse_error::StreamErrorFormat::OpenAi);
            }
            Err(crate::sse_inband::upstream_failure(status, &message))?;
        }
        if capture_claude_thinking
            && streamed_thinking.iter().any(|block| !block.is_null())
        {
            streamed_thinking.retain(|block| !block.is_null());
            let model = req.model.as_str();
            claude_capture_store.remember_signatures(&streamed_thinking, &req.provider, model);
            if !claude_client {
                claude_capture_store.store(
                    &streamed_thinking,
                    &req.provider,
                    model,
                    &req.connection_id,
                );
            }
        }
        if let Some(translator) = convert.as_mut() {
            for event in translator.finish() { yield event.encode(); }
            if let Some(usage) = translator.usage() { metrics_out.set_usage(usage); }
        } else if !saw_frame { Err(Error::Transport("empty successful upstream stream".into()))?; }
        else if claude_passthrough { if !saw_terminal { yield crate::sse_terminal::abort_frame("", crate::sse_error::StreamErrorFormat::Claude); } }
        else if !saw_done && req.client_format == ClientFormat::Claude { for event in claude::OpenAiToClaudeStream::new().finish() { yield event.encode(); } }
        else if !saw_done && req.client_format == ClientFormat::Responses { for event in responses::ResponsesTranslator::default().finish() { yield event.encode(); } }
        else if !saw_done { yield Bytes::from_static(b"data: [DONE]\n\n"); }
    });
    Ok(ExecResponse {
        status,
        headers,
        body: ExecBody::Stream(stream),
        metrics,
    })
}

#[cfg(test)]
mod url_tests {
    use super::*;

    #[test]
    fn native_gemini_url_keeps_model_in_one_segment() {
        let req = ExecRequest {
            stream_recovery_enabled: false,
            stream_length_continuation_enabled: false,
            provider: "gemini".into(),
            model: "model/../../etc".into(),
            upstream: crate::Upstream {
                url: "https://generativelanguage.googleapis.com/v1beta/models/x:generateContent"
                    .into(),
                format: ProviderFormat::GeminiNative,
                auth_header: None,
                auth_scheme: AuthScheme::Raw,
                headers: Vec::new(),
            },
            credential: String::new(),
            body: json!({}),
            stream: false,
            client_format: ClientFormat::Chat,
            connection_id: String::new(),
            auth_type: String::new(),
            api_key_id: String::new(),
            session_id: String::new(),
            conn_data: Default::default(),
            proxy_url: None,
            started: std::time::Instant::now(),
        };
        assert_eq!(
            upstream_url(&req, ExecutorMode::Gemini).unwrap(),
            "https://generativelanguage.googleapis.com/v1beta/models/model%2F..%2F..%2Fetc:generateContent"
        );
    }
}
