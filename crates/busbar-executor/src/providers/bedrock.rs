//! Amazon Bedrock runtime executor. Port of `internal/proxy/bedrock.go` and
//! `internal/proxy/executor/bedrock.go`.
//!
//! One executor serves both registry entries: `bedrock` speaks the Anthropic Messages wire
//! and `bedrock-xai` speaks OpenAI Chat Completions; the entry's format decides which.
//! Auth is SigV4 signed per request from credentials resolved by [`crate::aws`].

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_stream::try_stream;
use async_trait::async_trait;
use base64::Engine as _;
use bytes::Bytes;
use futures::StreamExt;
use busbar_core::{ClientFormat, Error, Result, sse::SseEvent};
use busbar_providers::{
    errors::{EventStreamError, EventStreamFrame, EventStreamReader},
    registry::ProviderFormat,
};
use busbar_translator::{StreamTranslator, claude, responses, shared::sanitize::own_schema_tools};
use serde_json::{Map, Value, json};

use crate::aws::{Credentials, ProfileInput, Resolver, SignOptions, sign_query_request};
use crate::{
    ByteStream, ExecBody, ExecMetrics, ExecRequest, ExecResponse, Executor,
    executors::{ExecutorMode, respond_prepared},
    shared_http_pool,
};

const SERVICE: &str = "bedrock";
const ANTHROPIC_VERSION: &str = "bedrock-2023-05-31";
const STREAM_PATH: &str = "invoke-with-response-stream";
const INVOKE_PATH: &str = "invoke";
const CHUNK_EVENT: &str = "chunk";
const TERMINAL_EVENT: &str = "message_stop";

pub struct BedrockExecutor;

/// Registry entry a request is routed to: the xAI entry declares no Claude format.
pub(crate) fn provider_id(format: ProviderFormat) -> &'static str {
    if format == ProviderFormat::Claude {
        "bedrock"
    } else {
        "bedrock-xai"
    }
}

/// Whether a model id belongs to the family the entry serves, plus a hint for the refusal.
/// Inference-profile ids look like `us.anthropic.claude-…`; the vendor follows the region
/// prefix, or opens the id when bare (Busbar `modelFamilyPatterns`).
fn model_family(provider: &str, model: &str) -> std::result::Result<(), &'static str> {
    let has = |vendors: &[&str]| {
        model.match_indices('.').any(|(dot, _)| {
            let segment = model[..dot].rsplit(['.', '/']).next().unwrap_or_default();
            vendors.contains(&segment)
        })
    };
    match provider {
        "bedrock" if !has(&["anthropic"]) => {
            Err(r#"an Anthropic model, e.g. "us.anthropic.claude-sonnet-5""#)
        }
        "bedrock-xai" if !has(&["xai", "moonshotai", "openai", "zai"]) => {
            Err(r#"an OpenAI-compatible Bedrock model, e.g. "global.xai.grok-4.6""#)
        }
        _ => Ok(()),
    }
}

/// Maps a connection onto the resolver's input shape. The secret access key travels as
/// the connection's API key; key id, session token and profile are provider data.
fn credential_input(api_key: &str, data: &Map<String, Value>) -> ProfileInput {
    let text = |key: &str| {
        data.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_owned()
    };
    ProfileInput {
        access_key_id: text("accessKeyId"),
        secret_access_key: api_key.to_owned(),
        session_token: text("sessionToken"),
        profile: text("profile"),
        region: text("region"),
    }
}

/// How one connection authenticates to AWS, and the region it calls.
pub struct BedrockAccess {
    pub region: String,
    auth: Auth,
}

enum Auth {
    Bearer(String),
    SigV4(Credentials),
}

/// A Bedrock API key is sent as a bearer token instead of signing (Busbar
/// `detectCredentialMode`); a named profile wins over it.
fn bearer_token(api_key: &str, data: &Map<String, Value>) -> Option<String> {
    let text = |key: &str| {
        data.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
    };
    if !text("profile").is_empty() {
        return None;
    }
    let api_key = api_key.trim();
    let explicit = text("bearerToken");
    if !explicit.is_empty() {
        Some(explicit.to_owned())
    } else if api_key.starts_with("ABSK") {
        Some(api_key.to_owned())
    } else if api_key.is_empty() && text("accessKeyId").is_empty() {
        std::env::var("AWS_BEARER_TOKEN_BEDROCK")
            .ok()
            .map(|token| token.trim().to_owned())
            .filter(|token| !token.is_empty())
    } else {
        None
    }
}

/// Resolves a connection's AWS access from its API key and provider data.
pub async fn bedrock_access(api_key: &str, data: &Map<String, Value>) -> Result<BedrockAccess> {
    let input = credential_input(api_key, data);
    let resolver = Resolver::new();
    if let Some(token) = bearer_token(api_key, data) {
        return Ok(BedrockAccess {
            region: resolver.resolve_region(&input)?,
            auth: Auth::Bearer(token),
        });
    }
    let resolved = resolver.resolve(&input).await?;
    Ok(BedrockAccess {
        region: resolved.region,
        auth: Auth::SigV4(resolved.credentials),
    })
}

impl BedrockAccess {
    /// The headers to send for one call, `headers` included.
    pub fn headers(
        &self,
        method: &str,
        url: &str,
        mut headers: BTreeMap<String, String>,
        body: &[u8],
    ) -> Result<BTreeMap<String, String>> {
        let credentials = match &self.auth {
            Auth::Bearer(token) => {
                headers.insert("Authorization".into(), format!("Bearer {token}"));
                return Ok(headers);
            }
            Auth::SigV4(credentials) => credentials.clone(),
        };
        sign_query_request(&SignOptions {
            method: method.into(),
            url: url.into(),
            headers,
            body: body.to_vec(),
            region: self.region.clone(),
            service: SERVICE.into(),
            credentials,
            single_encode_path: false,
        })
        .map_err(|error| Error::bad_request(format!("sign bedrock request: {error}")))
    }
}

const MAX_PROFILE_PAGES: usize = 10;

/// The account's active inference profiles of the entry's model family, as `(id, name)`
/// (Busbar `listBedrockInferenceProfiles`). `endpoint` replaces the regional control-plane host
/// when not empty. The error is the status and message to answer with.
pub async fn list_inference_profiles(
    provider: &str,
    api_key: &str,
    data: &Map<String, Value>,
    endpoint: &str,
) -> std::result::Result<Vec<(String, String)>, (u16, String)> {
    let access = bedrock_access(api_key, data)
        .await
        .map_err(|error| (400, error.to_string()))?;
    let base = match endpoint {
        "" => format!("https://bedrock.{}.amazonaws.com", access.region),
        endpoint => endpoint.trim_end_matches('/').to_owned(),
    };
    let failed = |error: &dyn std::fmt::Display| {
        (502, format!("Failed to fetch Bedrock inference profiles: {error}"))
    };
    let mut models: Vec<(String, String)> = Vec::new();
    let mut next = String::new();
    for _ in 0..MAX_PROFILE_PAGES {
        let mut url = format!("{base}/inference-profiles?maxResults=100");
        if !next.is_empty() {
            url.push_str("&nextToken=");
            url.push_str(&urlencoding::encode(&next));
        }
        let headers = access
            .headers(
                "GET",
                &url,
                BTreeMap::from([("Accept".to_owned(), "application/json".to_owned())]),
                &[],
            )
            .map_err(|error| (400, error.to_string()))?;
        let client = shared_http_pool()
            .egress_client(None, "rustls", &url, data)
            .await
            .map_err(|error| failed(&error))?;
        let mut request = client.get(&url).timeout(Duration::from_secs(30));
        for (name, value) in headers {
            if !name.eq_ignore_ascii_case("host") {
                request = request.header(name, value);
            }
        }
        let response = request.send().await.map_err(|error| failed(&error))?;
        let status = response.status();
        if !status.is_success() {
            return Err((
                status.as_u16(),
                format!("Failed to fetch Bedrock inference profiles: {}", status.as_u16()),
            ));
        }
        let page: Value = serde_json::from_slice(&response.bytes().await.map_err(|e| failed(&e))?)
            .map_err(|error| failed(&error))?;
        for item in page["inferenceProfileSummaries"].as_array().into_iter().flatten() {
            let id = item["inferenceProfileId"].as_str().unwrap_or_default().trim();
            if id.is_empty()
                || !item["status"]
                    .as_str()
                    .unwrap_or("ACTIVE")
                    .eq_ignore_ascii_case("ACTIVE")
                || model_family(provider, id).is_err()
                || models.iter().any(|(seen, _)| seen == id)
            {
                continue;
            }
            let name = item["inferenceProfileName"]
                .as_str()
                .filter(|name| !name.is_empty())
                .unwrap_or(id);
            models.push((id.to_owned(), name.to_owned()));
        }
        next = page["nextToken"].as_str().unwrap_or_default().to_owned();
        if next.is_empty() {
            break;
        }
    }
    Ok(models)
}

/// The host is regionalised from the validated region unless the connection or a custom
/// node names its own base URL (a VPC endpoint or a local fake). The model id is escaped
/// once here; the signer escapes it again for the canonical request.
fn runtime_url(base_override: &str, region: &str, model: &str, stream: bool) -> String {
    let action = if stream { STREAM_PATH } else { INVOKE_PATH };
    format!("{}/model/{}/{action}", runtime_base(base_override, region), urlencoding::encode(model))
}

fn runtime_base(base_override: &str, region: &str) -> String {
    let base_override = base_override.trim();
    if base_override.is_empty() || base_override.contains("{region}") {
        format!("https://bedrock-runtime.{region}.amazonaws.com")
    } else {
        base_override.trim_end_matches('/').to_owned()
    }
}

/// GPT models refuse tools on the invoke address: "To use function tools, use /v1/responses".
fn needs_responses(model: &str, body: &Value) -> bool {
    crate::openai_normalize::uses_max_completion_tokens(model)
        && body["tools"].as_array().is_some_and(|tools| !tools.is_empty())
}

/// The tool types Bedrock's Responses address takes; any other one fails the whole request.
const RESPONSES_TOOLS: [&str; 7] =
    ["function", "mcp", "custom", "apply_patch", "namespace", "tool_search", "computer"];

fn responses_request(req: &ExecRequest, model: &str) -> Result<Vec<u8>> {
    let mut body = if req.client_format == ClientFormat::Responses {
        req.body.clone()
    } else {
        client_body(req, false)?
    };
    // Without the region prefix, so that the bridge knows which efforts the model takes.
    body["model"] = json!(model.rsplit("openai.").next());
    let mut body = crate::chat_request_to_responses(&body);
    if let Some(tools) = body.get_mut("tools").and_then(Value::as_array_mut) {
        tools.retain(|tool| tool["type"].as_str().is_some_and(|kind| RESPONSES_TOOLS.contains(&kind)));
    }
    body["model"] = json!(model);
    body["stream"] = json!(req.stream);
    crate::openai_normalize::drop_rejected_temperature(model, &mut body);
    Ok(serde_json::to_vec(&body)?)
}

/// Bedrock rejects `model` (it lives in the URL) and `stream` (the endpoint chooses
/// streaming) and wants `anthropic_version` instead. The pin goes last: a Claude client
/// may carry its own version and letting that win earns a ValidationException.
fn request_body(mut body: Value, claude_wire: bool) -> Result<Vec<u8>> {
    let Some(object) = body.as_object_mut() else {
        return Err(Error::bad_request(
            "bedrock: request body must be a JSON object",
        ));
    };
    object.remove("model");
    object.remove("stream");
    if claude_wire {
        object.insert("anthropic_version".into(), json!(ANTHROPIC_VERSION));
    }
    Ok(serde_json::to_vec(&body)?)
}

fn upstream_error(status: u16, kind: &str, message: &str) -> Error {
    let body = json!({"error": {"message": message, "type": kind, "code": "bedrock_error"}});
    Error::Upstream {
        status,
        body: body.to_string(),
    }
}

/// Incremental AWS EventStream frame decoder over a chunked byte stream.
#[derive(Default)]
struct FrameDecoder {
    buf: Vec<u8>,
}

impl FrameDecoder {
    fn push(
        &mut self,
        chunk: &[u8],
    ) -> std::result::Result<Vec<EventStreamFrame>, EventStreamError> {
        self.buf.extend_from_slice(chunk);
        let mut frames = Vec::new();
        let mut consumed = 0;
        while self.buf.len() - consumed >= 12 {
            let rest = &self.buf[consumed..];
            let total = u32::from_be_bytes([rest[0], rest[1], rest[2], rest[3]]) as usize;
            // The reader validates the prelude bounds and CRCs; a bogus length that
            // passes here simply waits for more bytes until the reader rejects it.
            if total > rest.len() && total <= busbar_providers::errors::MAX_EVENTSTREAM_MESSAGE_BYTES {
                break;
            }
            let end = total.min(rest.len());
            match EventStreamReader::new(std::io::Cursor::new(&rest[..end])).read_frame()? {
                Some(frame) => frames.push(frame),
                None => break,
            }
            consumed += end;
        }
        self.buf.drain(..consumed);
        Ok(frames)
    }

    /// Trailing bytes that never formed a frame mean the answer is incomplete.
    fn is_clean(&self) -> bool {
        self.buf.is_empty()
    }
}

fn exception_message(frame: &EventStreamFrame, message_type: &str) -> String {
    if let Some(message) = frame
        .headers
        .get(":error-message")
        .filter(|m| !m.is_empty())
    {
        return message.clone();
    }
    if let Ok(payload) = serde_json::from_slice::<Value>(&frame.payload) {
        for key in ["message", "Message"] {
            if let Some(message) = payload
                .get(key)
                .and_then(Value::as_str)
                .filter(|m| !m.is_empty())
            {
                return message.to_owned();
            }
        }
    }
    format!("bedrock returned an EventStream {message_type}")
}

/// Each `chunk` frame carries `{"bytes": "<base64>"}` holding one Anthropic (or Chat
/// Completions) event.
fn decode_chunk(payload: &[u8]) -> std::result::Result<String, String> {
    let wrapper: Value = serde_json::from_slice(payload).unwrap_or(Value::Null);
    let Some(encoded) = wrapper
        .get("bytes")
        .and_then(Value::as_str)
        .filter(|b| !b.is_empty())
    else {
        // A CRC-valid chunk with no payload means the protocol changed under us; dropping
        // it would silently lose content.
        return Err("bedrock chunk frame carried no payload bytes".into());
    };
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|error| format!("bedrock chunk was not valid base64: {error}"))?;
    String::from_utf8(decoded)
        .map_err(|error| format!("bedrock chunk was not valid UTF-8: {error}"))
}

/// A non-null finish_reason on any choice ends an OpenAI-wire stream.
fn chunk_finished(chunk: &Value) -> bool {
    chunk["choices"].as_array().is_some_and(|choices| {
        choices
            .iter()
            .any(|c| c.get("finish_reason").is_some_and(|f| !f.is_null()))
    })
}

/// Unwraps EventStream frames into the upstream SSE events and runs the downstream
/// translator chain.
struct BedrockStream {
    decoder: FrameDecoder,
    chain: Vec<Box<dyn StreamTranslator>>,
    named_events: bool,
    client_chat_openai_wire: bool,
    saw_terminal: bool,
    metrics: Arc<ExecMetrics>,
}

impl BedrockStream {
    fn run_chain(&mut self, event: SseEvent) -> Vec<SseEvent> {
        let mut events = vec![event];
        for translator in &mut self.chain {
            events = events
                .into_iter()
                .flat_map(|event| translator.feed(event))
                .collect();
        }
        events
    }

    fn encode(&mut self, events: Vec<SseEvent>) -> Vec<Bytes> {
        for translator in &self.chain {
            if let Some(usage) = translator.usage() {
                self.metrics.set_usage(usage);
            }
        }
        events.iter().map(SseEvent::encode).collect()
    }

    fn feed(&mut self, chunk: &[u8]) -> Result<Vec<Bytes>> {
        let frames = self
            .decoder
            .push(chunk)
            .map_err(|error| upstream_error(502, "api_error", &format!("api_error: {error}")))?;
        let mut out = Vec::new();
        for frame in frames {
            let message_type = frame
                .headers
                .get(":message-type")
                .map_or("", String::as_str);
            if message_type == "exception" || message_type == "error" {
                // In-band failures arrive after HTTP 200 and must not look like a clean end.
                let kind = frame
                    .headers
                    .get(":exception-type")
                    .or_else(|| frame.headers.get(":error-code"))
                    .filter(|kind| !kind.is_empty())
                    .map_or("api_error", String::as_str);
                let message = exception_message(&frame, message_type);
                return Err(upstream_error(502, kind, &format!("{kind}: {message}")));
            }
            if frame.headers.get(":event-type").map(String::as_str) != Some(CHUNK_EVENT) {
                tracing::warn!(event_type = ?frame.headers.get(":event-type"), "bedrock skipped unrecognised EventStream event type");
                continue;
            }
            let inner = decode_chunk(&frame.payload).map_err(|message| {
                upstream_error(502, "api_error", &format!("api_error: {message}"))
            })?;
            let mut event = SseEvent::data(inner.clone());
            if self.named_events {
                // Anthropic's SSE names the event after the payload's own type.
                let parsed: Value = serde_json::from_str(&inner).map_err(|_| {
                    upstream_error(
                        502,
                        "api_error",
                        "api_error: bedrock chunk decoded to a value that is not a JSON object",
                    )
                })?;
                let kind = parsed
                    .get("type")
                    .and_then(Value::as_str)
                    .filter(|t| !t.is_empty())
                    .ok_or_else(|| {
                        upstream_error(
                            502,
                            "api_error",
                            "api_error: bedrock chunk decoded to an event with no type",
                        )
                    })?;
                event.event = Some(kind.to_owned());
                self.saw_terminal |= kind == TERMINAL_EVENT;
                if let Some(usage) = parsed
                    .get("usage")
                    .or_else(|| parsed.pointer("/message/usage"))
                {
                    self.metrics.set_usage(claude::parse_claude_usage(usage));
                }
            } else {
                // The token counts can follow the finish reason in a chunk of their own.
                let chunk: Value = serde_json::from_str(&inner).unwrap_or_default();
                self.saw_terminal |= chunk_finished(&chunk);
                if let Some(usage) = chunk.get("usage").filter(|usage| !usage.is_null()) {
                    self.metrics.set_usage(claude::parse_openai_usage(usage));
                }
            }
            let events = self.run_chain(event);
            out.extend(self.encode(events));
        }
        Ok(out)
    }

    fn finish(&mut self) -> Result<Vec<Bytes>> {
        if !self.decoder.is_clean() {
            return Err(upstream_error(
                502,
                "api_error",
                "api_error: bedrock stream ended mid-frame",
            ));
        }
        if !self.saw_terminal {
            // A clean hang-up mid-answer looks complete unless the terminal marker is tracked.
            let reason = if self.named_events {
                format!("bedrock stream ended before {TERMINAL_EVENT}")
            } else {
                "bedrock stream ended before any choice reported a finish_reason".to_owned()
            };
            return Err(upstream_error(
                502,
                "api_error",
                &format!("api_error: {reason}"),
            ));
        }
        let mut out = Vec::new();
        for index in 0..self.chain.len() {
            let mut events = self.chain[index].finish();
            for translator in &mut self.chain[index + 1..] {
                events = events
                    .into_iter()
                    .flat_map(|event| translator.feed(event))
                    .collect();
            }
            out.extend(self.encode(events));
        }
        if self.client_chat_openai_wire {
            out.push(Bytes::from_static(b"data: [DONE]\n\n"));
        }
        Ok(out)
    }
}

fn translator_chain(upstream_claude: bool, req: &ExecRequest) -> Vec<Box<dyn StreamTranslator>> {
    match (upstream_claude, req.client_format) {
        (true, ClientFormat::Claude) | (false, ClientFormat::Chat) => vec![],
        (true, ClientFormat::Responses) => vec![
            Box::new(claude::ClaudeToOpenAiStream::new()),
            Box::new(responses::ResponsesTranslator::default()),
        ],
        (true, _) => vec![Box::new(claude::ClaudeToOpenAiStream::new())],
        (false, ClientFormat::Claude) => vec![Box::new(
            claude::OpenAiToClaudeStream::new().with_own_schema_tools(own_schema_tools(&req.body)),
        )],
        (false, _) => vec![Box::new(responses::ResponsesTranslator::default())],
    }
}

fn client_body(req: &ExecRequest, upstream_claude: bool) -> Result<Value> {
    let mut body = req.body.clone();
    if req.client_format == ClientFormat::Responses {
        body = serde_json::from_slice(
            &responses::responses_to_chat_request(&serde_json::to_vec(&body)?)?.body,
        )?;
    }
    if upstream_claude {
        if req.client_format != ClientFormat::Claude {
            body = claude::translate_openai_to_claude_request(&body);
            // Required on Bedrock.
            if body.get("max_tokens").is_none() {
                body["max_tokens"] = json!(busbar_providers::caps::default_claude_max_tokens(&req.provider, &req.model));
            }
        }
    } else if req.client_format == ClientFormat::Claude {
        body = claude::translate_claude_to_openai_request_for(&body, &req.provider, &req.model);
    }
    if upstream_claude && req.client_format == ClientFormat::Claude {
        body = normalize_claude_client_body(body, &req.model);
    }
    if req.stream && !upstream_claude {
        crate::output_budget::include_stream_usage(&mut body);
    }
    if !upstream_claude && let Some(object) = body.as_object_mut() {
        object.insert("model".into(), json!(req.model));
        crate::openai_normalize::drop_rejected_temperature(&req.model, &mut body);
        crate::openai_normalize::apply_provider_rules(&req.provider, &mut body);
    }
    Ok(body)
}

/// Busbar `normalizeClaudePassthrough`: a Claude client's own body still has to be one Anthropic
/// accepts. A thinking block with no text is a 400 ("each thinking block must contain
/// non-whitespace thinking") even when signed, and it rides along in replayed history.
fn normalize_claude_client_body(mut body: Value, model: &str) -> Value {
    if let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) {
        for message in messages {
            if let Some(blocks) = message.get_mut("content").and_then(Value::as_array_mut) {
                blocks.retain(|block| {
                    block["type"] != "thinking"
                        || !block["thinking"].as_str().unwrap_or_default().trim().is_empty()
                });
            }
        }
    }
    if let Some(object) = body.as_object_mut() {
        crate::claude_messages::sanitize_claude_thinking(object);
    }
    // Drops the messages the strip left empty, along with what else the API rejects.
    crate::claude_wire::normalize_messages(body, model)
}

fn nonstream_body(
    req: &ExecRequest,
    upstream_claude: bool,
    raw: &[u8],
    metrics: &ExecMetrics,
) -> Result<Bytes> {
    let value: Value = serde_json::from_slice(raw)
        .map_err(|error| Error::Transport(format!("invalid Bedrock JSON: {error}")))?;
    if let Some(usage) = value.get("usage") {
        metrics.set_usage(if upstream_claude {
            claude::parse_claude_usage(usage)
        } else {
            claude::parse_openai_usage(usage)
        });
    }
    let converted = match (upstream_claude, req.client_format) {
        (true, ClientFormat::Claude) | (false, ClientFormat::Chat) => {
            return Ok(Bytes::copy_from_slice(raw));
        }
        (true, client) => {
            let chat = claude::translate_claude_response_to_openai(&value);
            if client == ClientFormat::Responses {
                let bytes = responses::chat_response_to_responses(&serde_json::to_vec(&chat)?)?;
                serde_json::from_slice(&bytes)?
            } else {
                chat
            }
        }
        (false, ClientFormat::Claude) => {
            claude::translate_openai_response_to_claude_for(&value, &own_schema_tools(&req.body))
        }
        (false, _) => serde_json::from_slice(&responses::chat_response_to_responses(raw)?)?,
    };
    Ok(Bytes::from(serde_json::to_vec(&converted)?))
}

#[async_trait]
impl Executor for BedrockExecutor {
    async fn execute(&self, req: ExecRequest) -> Result<ExecResponse> {
        let claude_wire = req.upstream.format == ProviderFormat::Claude;
        let provider = provider_id(req.upstream.format);
        let data = &req.conn_data;
        let base_override = data
            .get("baseUrl")
            .and_then(Value::as_str)
            .unwrap_or(&req.upstream.url);

        let access = bedrock_access(&req.credential, data).await?;

        let model = req
            .model
            .split_once('/')
            .map_or(req.model.as_str(), |(_, model)| model)
            .trim();
        if let Err(hint) = model_family(provider, model) {
            // Fail before the call is billed: another family returns chunks this executor
            // cannot read.
            return Err(Error::Upstream {
                status: 400,
                body: json!({"error": {
                    "message": format!(
                        "Bedrock model {model:?} is not supported by the {provider} provider, which expects {hint}. Model families on Bedrock use different request and response shapes, so each gets its own provider entry rather than failing mid-stream after the call is billed."
                    ),
                    "type": "invalid_request_error",
                    "code": "invalid_model",
                }})
                .to_string(),
            });
        }

        let responses_lane = !claude_wire && needs_responses(model, &req.body);
        let (endpoint, payload) = if responses_lane {
            let base = runtime_base(base_override, &access.region);
            (format!("{base}/openai/v1/responses"), responses_request(&req, model)?)
        } else {
            (
                runtime_url(base_override, &access.region, model, req.stream),
                request_body(client_body(&req, claude_wire)?, claude_wire)?,
            )
        };
        let accept = match (req.stream, responses_lane) {
            (true, true) => "text/event-stream",
            (true, false) => "application/vnd.amazon.eventstream",
            (false, _) => "application/json",
        };
        // Operator headers join the map before signing so SigV4 covers them; Bedrock
        // rejects a header it did not authenticate. Content-Length is left unsigned.
        let mut headers = BTreeMap::from([
            ("Content-Type".to_owned(), "application/json".to_owned()),
            ("Accept".to_owned(), accept.to_owned()),
        ]);
        for (name, value) in &req.upstream.headers {
            headers.insert(name.clone(), value.clone());
        }
        let signed = access.headers("POST", &endpoint, headers, &payload)?;

        let client = shared_http_pool()
            .egress_client(req.proxy_url.as_deref(), "rustls", &endpoint, &req.conn_data)
            .await?;
        let mut request = client.post(&endpoint).body(payload);
        for (name, value) in signed {
            // host is derived by the transport from the URL, which is what was signed.
            if !name.eq_ignore_ascii_case("host") {
                request = request.header(name, value);
            }
        }
        let response = tokio::time::timeout(Duration::from_secs(300), request.send())
            .await
            .map_err(|_| Error::Transport("bedrock response header timeout".into()))?
            .map_err(|error| Error::Transport(format!("forward to {endpoint}: {error}")))?;
        if responses_lane {
            let mut req = req;
            req.upstream.format = ProviderFormat::OpenAiResponses;
            return respond_prepared(req, ExecutorMode::Responses, response).await;
        }
        let status = response.status().as_u16();
        let mut headers = response.headers().clone();
        let metrics = Arc::new(ExecMetrics::default());
        if !(200..300).contains(&status) {
            let bytes = response
                .bytes()
                .await
                .map_err(|error| Error::Transport(error.to_string()))?;
            return Ok(ExecResponse {
                status,
                headers,
                body: ExecBody::Buffered(bytes),
                metrics,
            });
        }
        if !req.stream {
            let raw = response
                .bytes()
                .await
                .map_err(|error| Error::Transport(error.to_string()))?;
            let body = nonstream_body(&req, claude_wire, &raw, &metrics)?;
            headers.remove(http::header::CONTENT_LENGTH);
            return Ok(ExecResponse {
                status,
                headers,
                body: ExecBody::Buffered(body),
                metrics,
            });
        }

        let idle = crate::stall::resolve_stall_timeout();
        let first = crate::stall::DEFAULT_FIRST_EVENT_TIMEOUT.min(idle);
        let mut upstream = response
            .bytes_stream()
            .map(|chunk| chunk.map_err(|error| error.to_string()));
        let mut state = BedrockStream {
            decoder: FrameDecoder::default(),
            chain: translator_chain(claude_wire, &req),
            named_events: claude_wire,
            client_chat_openai_wire: !claude_wire && req.client_format == ClientFormat::Chat,
            saw_terminal: false,
            metrics: metrics.clone(),
        };
        // Read until the first output so a leading in-band exception fails the turn (and
        // the router can retry) instead of becoming an HTTP 200 with an error inside.
        let mut head = Vec::new();
        let mut ended = false;
        while head.is_empty() {
            let Some(chunk) = crate::stall::next_chunk(&mut upstream, first).await? else {
                ended = true;
                break;
            };
            head = state.feed(&chunk)?;
        }
        if ended {
            head = state.finish()?;
            if head.is_empty() {
                return Err(Error::Transport("empty successful upstream stream".into()));
            }
        }
        metrics.mark_ttft(req.started);
        // The client reads the decoded SSE, not Bedrock's binary EventStream.
        headers.remove(http::header::CONTENT_LENGTH);
        headers.insert(
            http::header::CONTENT_TYPE,
            http::HeaderValue::from_static("text/event-stream"),
        );
        let stream: ByteStream = Box::pin(try_stream! {
            for chunk in head { yield chunk; }
            if !ended {
                loop {
                    let Some(chunk) = crate::stall::next_chunk(&mut upstream, idle).await? else { break; };
                    for out in state.feed(&chunk)? { yield out; }
                }
                for out in state.finish()? { yield out; }
            }
        });
        Ok(ExecResponse {
            status,
            headers,
            body: ExecBody::Stream(stream),
            metrics,
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use axum::{Router, body::Bytes as AxumBytes, http::HeaderMap, routing::post};
    use futures::TryStreamExt;
    use parking_lot::Mutex;
    use tokio::{net::TcpListener, task::JoinHandle};

    #[derive(Default, Clone)]
    struct Wire {
        path: String,
        authz: String,
        amz_date: String,
        accept: String,
        token: String,
        trace: String,
        body: String,
    }

    type Reply = Arc<dyn Fn() -> (u16, &'static str, Vec<u8>) + Send + Sync>;

    async fn upstream(reply: Reply) -> (String, Arc<Mutex<Wire>>, JoinHandle<()>) {
        let wire = Arc::new(Mutex::new(Wire::default()));
        let seen = wire.clone();
        let app = Router::new().route(
            "/{*path}",
            post(
                move |uri: axum::http::Uri, headers: HeaderMap, body: AxumBytes| {
                    let (seen, reply) = (seen.clone(), reply.clone());
                    async move {
                        let header = |name: &str| {
                            headers
                                .get(name)
                                .and_then(|v| v.to_str().ok())
                                .unwrap_or_default()
                                .to_owned()
                        };
                        *seen.lock() = Wire {
                            path: uri.path().to_owned(),
                            authz: header("authorization"),
                            amz_date: header("x-amz-date"),
                            accept: header("accept"),
                            token: header("x-amz-security-token"),
                            trace: header("x-operator-trace"),
                            body: String::from_utf8_lossy(&body).into_owned(),
                        };
                        let (status, content_type, payload) = reply();
                        (
                            axum::http::StatusCode::from_u16(status).unwrap(),
                            [("content-type", content_type)],
                            payload,
                        )
                    }
                },
            ),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (base, wire, task)
    }

    fn encode_frame(headers: &[(&str, &str)], payload: &[u8]) -> Vec<u8> {
        let mut header_bytes = Vec::new();
        for (name, value) in headers {
            header_bytes.push(name.len() as u8);
            header_bytes.extend_from_slice(name.as_bytes());
            header_bytes.push(7);
            header_bytes.extend_from_slice(&(value.len() as u16).to_be_bytes());
            header_bytes.extend_from_slice(value.as_bytes());
        }
        let total = 16 + header_bytes.len() + payload.len();
        let mut frame = Vec::new();
        frame.extend_from_slice(&(total as u32).to_be_bytes());
        frame.extend_from_slice(&(header_bytes.len() as u32).to_be_bytes());
        let mut crc = flate2::Crc::new();
        crc.update(&frame);
        frame.extend_from_slice(&crc.sum().to_be_bytes());
        frame.extend_from_slice(&header_bytes);
        frame.extend_from_slice(payload);
        let mut crc = flate2::Crc::new();
        crc.update(&frame);
        frame.extend_from_slice(&crc.sum().to_be_bytes());
        frame
    }

    pub(crate) fn test_event_stream(events: &[&str]) -> Vec<u8> {
        chunks(events)
    }
    fn chunks(events: &[&str]) -> Vec<u8> {
        events
            .iter()
            .flat_map(|event| {
                let encoded = base64::engine::general_purpose::STANDARD.encode(event);
                encode_frame(
                    &[(":event-type", CHUNK_EVENT), (":message-type", "event")],
                    json!({"bytes": encoded}).to_string().as_bytes(),
                )
            })
            .collect()
    }

    struct RequestOptions<'a> {
        base: &'a str,
        format: ProviderFormat,
        model: &'a str,
        body: Value,
        stream: bool,
        client: ClientFormat,
        conn: Value,
        secret: &'a str,
    }

    fn request(options: RequestOptions<'_>) -> ExecRequest {
        let RequestOptions { base, format, model, body, stream, client, conn, secret } = options;
        let mut conn_data = Map::new();
        conn_data.insert("baseUrl".into(), json!(base));
        conn_data.insert("allowPrivateNetworking".into(), json!(true));
        conn_data.insert("accessKeyId".into(), json!("AKIAIOSFODNN7EXAMPLE"));
        conn_data.insert("region".into(), json!("us-east-1"));
        for (key, value) in conn.as_object().cloned().unwrap_or_default() {
            conn_data.insert(key, value);
        }
        ExecRequest {
            stream_recovery_enabled: false,
            stream_length_continuation_enabled: false,
            provider: provider_id(format).into(),
            model: model.into(),
            upstream: crate::Upstream {
                url: String::new(),
                format,
                auth_header: None,
                auth_scheme: busbar_providers::registry::AuthScheme::Bearer,
                headers: vec![],
            },
            credential: secret.into(),
            body,
            stream,
            client_format: client,
            connection_id: String::new(),
            auth_type: "apikey".into(),
            api_key_id: String::new(),
            session_id: String::new(),
            conn_data,
            proxy_url: None,
            started: std::time::Instant::now(),
        }
    }

    async fn collect(response: ExecResponse) -> (String, Option<Error>) {
        let ExecBody::Stream(mut stream) = response.body else {
            panic!("expected stream")
        };
        let mut out = String::new();
        loop {
            match stream.try_next().await {
                Ok(Some(chunk)) => out.push_str(&String::from_utf8_lossy(&chunk)),
                Ok(None) => return (out, None),
                Err(error) => return (out, Some(error)),
            }
        }
    }

    fn payloads(body: &str) -> Vec<String> {
        body.lines()
            .filter_map(|line| {
                line.trim()
                    .strip_prefix("data:")
                    .map(|rest| rest.trim().to_owned())
            })
            .collect()
    }

    fn stream_reply(body: Vec<u8>) -> Reply {
        Arc::new(move || (200, "application/vnd.amazon.eventstream", body.clone()))
    }

    // go: internal/proxy/executor/bedrock_test.go::TestForwardBedrock_ClaudeWireStream
    #[tokio::test]
    async fn claude_wire_stream_reaches_chat_client() {
        let body = chunks(&[
            r#"{"type":"message_start","message":{"id":"msg_1","model":"us.anthropic.claude-sonnet-5"}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hello"}}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"}}"#,
            r#"{"type":"message_stop"}"#,
        ]);
        let (base, wire, server) = upstream(stream_reply(body)).await;
        let req = request(RequestOptions {
            base: &base,
            format: ProviderFormat::Claude,
            model: "br/us.anthropic.claude-sonnet-5",
            body: json!({"model":"br/us.anthropic.claude-sonnet-5","messages":[{"role":"user","content":"hi"}],"stream":true}),
            stream: true,
            client: ClientFormat::Chat,
            conn: json!({}),
            secret: "wJalrXUtnFEMI-secret",
        });
        let response = BedrockExecutor.execute(req).await.unwrap();
        let (out, error) = collect(response).await;
        assert!(error.is_none(), "{error:?}");
        let frames = payloads(&out);
        let mut text = String::new();
        let mut saw_stop = false;
        for frame in frames.iter().filter(|frame| *frame != "[DONE]") {
            let chunk: Value = serde_json::from_str(frame).unwrap();
            for choice in chunk["choices"].as_array().into_iter().flatten() {
                text.push_str(choice["delta"]["content"].as_str().unwrap_or_default());
                saw_stop |= choice["finish_reason"].is_string();
            }
        }
        assert_eq!(text, "Hello");
        assert!(saw_stop, "{out}");
        assert_eq!(frames.last().map(String::as_str), Some("[DONE]"));
        assert!(!out.contains("api_error"), "{out}");
        let wire = wire.lock().clone();
        assert!(
            wire.path
                .contains("/model/us.anthropic.claude-sonnet-5/invoke-with-response-stream"),
            "{}",
            wire.path
        );
        assert_eq!(wire.accept, "application/vnd.amazon.eventstream");
        assert!(
            wire.authz
                .starts_with("AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/")
        );
        assert!(!wire.amz_date.is_empty());
        assert!(!wire.body.contains("\"model\""), "{}", wire.body);
        assert!(
            wire.body
                .contains(r#""anthropic_version":"bedrock-2023-05-31""#),
            "{}",
            wire.body
        );
        server.abort();
    }

    // go: internal/proxy/executor/bedrock_test.go::TestForwardBedrock_SignsAndSendsTheSessionToken
    #[tokio::test]
    async fn signs_and_sends_the_session_token() {
        let (base, wire, server) =
            upstream(stream_reply(chunks(&[r#"{"type":"message_stop"}"#]))).await;
        let req = request(RequestOptions {
            base: &base,
            format: ProviderFormat::Claude,
            model: "br/us.anthropic.claude-opus-5",
            body: json!({"model":"br/us.anthropic.claude-opus-5"}),
            stream: true,
            client: ClientFormat::Claude,
            conn: json!({"region":"eu-west-1","sessionToken":"FwoGZXIvYXdzEExample"}),
            secret: "secret",
        });
        let response = BedrockExecutor.execute(req).await.unwrap();
        let (_, error) = collect(response).await;
        assert!(error.is_none(), "{error:?}");
        let wire = wire.lock().clone();
        assert_eq!(wire.token, "FwoGZXIvYXdzEExample");
        assert!(
            wire.authz.contains("x-amz-security-token"),
            "{}",
            wire.authz
        );
        server.abort();
    }

    // go: internal/proxy/executor/bedrock_test.go::TestForwardBedrock_OpenAIWireStream
    #[tokio::test]
    async fn openai_wire_stream_has_no_event_names() {
        let body = chunks(&[
            r#"{"id":"chatcmpl-1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"content":"Hi"}}]}"#,
            r#"{"id":"chatcmpl-1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#,
        ]);
        let (base, _, server) = upstream(stream_reply(body)).await;
        let req = request(RequestOptions {
            base: &base,
            format: ProviderFormat::OpenAi,
            model: "brx/us.xai.grok-4.6",
            body: json!({"model":"brx/us.xai.grok-4.6","messages":[]}),
            stream: true,
            client: ClientFormat::Chat,
            conn: json!({"region":"us-west-2"}),
            secret: "secret",
        });
        let response = BedrockExecutor.execute(req).await.unwrap();
        let (out, error) = collect(response).await;
        assert!(error.is_none(), "{error:?}");
        assert!(out.contains(r#""content":"Hi""#), "{out}");
        assert!(!out.contains("event: "), "{out}");
        assert!(!out.contains("api_error"), "{out}");
        server.abort();
    }

    // Busbar asks for the token counts, and OpenAI's wire sends them after the finish reason, in
    // a chunk without choices.
    #[tokio::test]
    async fn an_openai_wire_stream_with_a_usage_chunk_last_ends_well_and_counts_its_tokens() {
        let body = chunks(&[
            r#"{"id":"chatcmpl-1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"content":"Hi"}}]}"#,
            r#"{"id":"chatcmpl-1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#,
            r#"{"id":"chatcmpl-1","object":"chat.completion.chunk","choices":[],"usage":{"prompt_tokens":9,"completion_tokens":5}}"#,
        ]);
        for client in [ClientFormat::Chat, ClientFormat::Claude, ClientFormat::Responses] {
            let (base, wire, server) = upstream(stream_reply(body.clone())).await;
            let req = request(RequestOptions {
                base: &base,
                format: ProviderFormat::OpenAi,
                model: "brx/global.xai.grok-4.6",
                body: json!({"messages":[{"role":"user","content":"hi"}],"input":"hi","max_tokens":9}),
                stream: true,
                client,
                conn: json!({}),
                secret: "secret",
            });
            let response = BedrockExecutor.execute(req).await.unwrap();
            let metrics = Arc::clone(&response.metrics);
            let (out, error) = collect(response).await;
            let sent: Value = serde_json::from_str(&wire.lock().body).unwrap();
            assert_eq!(sent["stream_options"]["include_usage"], true, "{client:?}: {sent}");
            assert!(error.is_none(), "{client:?}: {error:?}\n{out}");
            let usage = metrics.usage().unwrap_or_else(|| panic!("{client:?}: no usage"));
            assert_eq!((usage.prompt_tokens, usage.completion_tokens), (9, 5), "{client:?}");
            server.abort();
        }
    }

    // Bedrock requires `max_tokens` of Claude; a Messages client has to send it itself.
    #[tokio::test]
    async fn claude_gets_the_default_limit_when_the_client_sets_none() {
        let reply: Reply = Arc::new(|| (200, "application/json", br#"{"content":[]}"#.to_vec()));
        let (base, wire, server) = upstream(reply).await;
        for client in [ClientFormat::Chat, ClientFormat::Responses] {
            for (model, own, expected) in [
                ("global.anthropic.claude-opus-5-5", None, 64_000),
                ("us.anthropic.claude-opus-4-1-20250805-v1:0", None, 32_000),
                ("us.anthropic.claude-3-haiku-20240307-v1:0", None, 4_096),
                ("global.anthropic.claude-opus-5-5", Some(900), 900),
            ] {
                let mut body = json!({"messages":[{"role":"user","content":"hi"}],"input":"hi"});
                if let Some(own) = own {
                    body["max_tokens"] = json!(own);
                    body["max_output_tokens"] = json!(own);
                }
                let req = request(RequestOptions {
                    base: &base,
                    format: ProviderFormat::Claude,
                    model: &format!("br/{model}"),
                    body,
                    stream: false,
                    client,
                    conn: json!({}),
                    secret: "secret",
                });
                BedrockExecutor.execute(req).await.unwrap();
                let sent: Value = serde_json::from_str(&wire.lock().body).unwrap();
                assert_eq!(sent["max_tokens"], expected, "{client:?} {model}: {sent}");
            }
        }
        server.abort();
    }

    #[tokio::test]
    async fn openai_models_get_the_parameters_openai_takes_and_others_keep_theirs() {
        let reply: Reply = Arc::new(|| (200, "application/json", br#"{"id":"c","choices":[]}"#.to_vec()));
        let (base, wire, server) = upstream(reply).await;
        for (model, expected) in [
            ("brx/global.openai.gpt-6-luna", json!({"messages": [], "max_completion_tokens": 16})),
            ("brx/global.xai.grok-4.7", json!({"messages": [], "max_tokens": 1, "temperature": 0.5})),
        ] {
            let req = request(RequestOptions {
                base: &base,
                format: ProviderFormat::OpenAi,
                model,
                body: json!({"model": model, "messages": [], "max_tokens": 1, "temperature": 0.5}),
                stream: false,
                client: ClientFormat::Chat,
                conn: json!({}),
                secret: "secret",
            });
            BedrockExecutor.execute(req).await.unwrap();
            let sent: Value = serde_json::from_str(&wire.lock().body).unwrap();
            assert_eq!(sent, expected, "{model}");
        }
        server.abort();
    }

    #[tokio::test]
    async fn a_gpt_model_with_tools_is_asked_on_the_responses_address() {
        let answer = json!({"id":"resp_1","object":"response","status":"completed","output":[
            {"type":"function_call","call_id":"call_1","name":"get_weather","arguments":"{\"city\":\"Delhi\"}"}],
            "usage":{"input_tokens":9,"output_tokens":5}});
        let reply: Reply = Arc::new(move || (200, "application/json", answer.to_string().into_bytes()));
        let (base, wire, server) = upstream(reply).await;
        let schema = json!({"type":"object","properties":{"city":{"type":"string"}}});
        let chat = json!({"messages":[{"role":"user","content":"weather"}],"max_tokens":1,"temperature":0.5,"reasoning_effort":"max",
            "tools":[{"type":"function","function":{"name":"get_weather","parameters":schema}}]});
        let messages = json!({"messages":[{"role":"user","content":"weather"}],"max_tokens":400,
            "tools":[{"name":"get_weather","input_schema":schema}]});
        let responses = json!({"input":"weather","temperature":0.5,"tools":[{"type":"web_search"},{"type":"custom","name":"get_weather"}]});
        for (client, body, called) in [
            (ClientFormat::Chat, chat, "/choices/0/message/tool_calls/0/function/name"),
            (ClientFormat::Claude, messages, "/content/0/name"),
            (ClientFormat::Responses, responses, "/output/0/name"),
        ] {
            let req = request(RequestOptions {
                base: &base,
                format: ProviderFormat::OpenAi,
                model: "brx/global.openai.gpt-6-luna",
                body,
                stream: false,
                client,
                conn: json!({}),
                secret: "secret",
            });
            let response = BedrockExecutor.execute(req).await.unwrap();
            let seen = wire.lock().clone();
            assert_eq!(seen.path, "/openai/v1/responses", "{client:?}");
            assert!(seen.authz.starts_with("AWS4-HMAC-SHA256"), "{}", seen.authz);
            let sent: Value = serde_json::from_str(&seen.body).unwrap();
            assert_eq!(sent["model"], "global.openai.gpt-6-luna");
            assert_eq!(sent["stream"], false);
            assert_eq!(sent["tools"].as_array().unwrap().len(), 1, "{sent}");
            assert_eq!(sent["tools"][0]["name"], "get_weather");
            assert!(sent.get("temperature").is_none(), "{client:?}: {sent}");
            if client == ClientFormat::Chat {
                assert_eq!(sent["max_output_tokens"], 16);
                assert_eq!(sent["reasoning"]["effort"], "max");
            }
            let ExecBody::Buffered(body) = response.body else { panic!("expected buffered body") };
            let body: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body.pointer(called), Some(&json!("get_weather")), "{client:?}: {body}");
        }
        server.abort();
    }

    #[tokio::test]
    async fn a_streamed_gpt_tool_call_reaches_a_chat_client_as_chat_chunks() {
        let events = [
            json!({"type":"response.created","response":{"id":"resp_1","status":"in_progress"}}),
            json!({"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"get_weather","arguments":""}}),
            json!({"type":"response.function_call_arguments.delta","output_index":0,"item_id":"fc_1","delta":"{\"city\":\"Delhi\"}"}),
            json!({"type":"response.output_item.done","output_index":0,"item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"get_weather","arguments":"{\"city\":\"Delhi\"}"}}),
            json!({"type":"response.completed","response":{"id":"resp_1","status":"completed","output":[],"usage":{"input_tokens":9,"output_tokens":5}}}),
        ];
        let body: String =
            events.iter().map(|event| format!("event: {}\ndata: {event}\n\n", event["type"].as_str().unwrap())).collect();
        let (base, _, server) = upstream(Arc::new(move || (200, "text/event-stream", body.clone().into_bytes()))).await;
        let req = request(RequestOptions {
            base: &base,
            format: ProviderFormat::OpenAi,
            model: "brx/global.openai.gpt-6.3-astra",
            body: json!({"messages":[{"role":"user","content":"weather"}],"stream":true,
                "tools":[{"type":"function","function":{"name":"get_weather","parameters":{"type":"object"}}}]}),
            stream: true,
            client: ClientFormat::Chat,
            conn: json!({}),
            secret: "secret",
        });
        let (out, error) = collect(BedrockExecutor.execute(req).await.unwrap()).await;
        assert!(error.is_none(), "{error:?}");
        for want in ["chat.completion.chunk", "get_weather", "Delhi", "\"finish_reason\":\"tool_calls\""] {
            assert!(out.contains(want), "{want} missing: {out}");
        }
        server.abort();
    }

    // go: internal/proxy/executor/bedrock_test.go::TestForwardBedrock_NonStreamPassesThrough
    #[tokio::test]
    async fn non_stream_passes_through() {
        let reply: Reply = Arc::new(|| {
            (
                200,
                "application/json",
                br#"{"id":"msg_1","type":"message","content":[{"type":"text","text":"hi there"}]}"#
                    .to_vec(),
            )
        });
        let (base, wire, server) = upstream(reply).await;
        let req = request(RequestOptions {
            base: &base,
            format: ProviderFormat::Claude,
            model: "br/us.anthropic.claude-sonnet-5",
            body: json!({"model":"br/us.anthropic.claude-sonnet-5","messages":[]}),
            stream: false,
            client: ClientFormat::Claude,
            conn: json!({}),
            secret: "secret",
        });
        let response = BedrockExecutor.execute(req).await.unwrap();
        assert!(wire.lock().path.ends_with("/invoke"));
        let ExecBody::Buffered(body) = response.body else {
            panic!("expected buffered body")
        };
        assert!(String::from_utf8_lossy(&body).contains(r#""text":"hi there""#));
        server.abort();
    }

    // go: internal/proxy/executor/bedrock_test.go::TestForwardBedrock_RejectsTheWrongModelFamily
    #[tokio::test]
    async fn rejects_the_wrong_model_family_before_calling_upstream() {
        for (format, model) in [
            (ProviderFormat::Claude, "br/us.xai.grok-4.6"),
            (ProviderFormat::OpenAi, "brx/us.anthropic.claude-sonnet-5"),
        ] {
            let (base, wire, server) = upstream(Arc::new(|| (200, "text/plain", vec![]))).await;
            let req = request(RequestOptions {
                base: &base,
                format,
                model,
                body: json!({"model":model}),
                stream: true,
                client: ClientFormat::Chat,
                conn: json!({}),
                secret: "secret",
            });
            let error = BedrockExecutor.execute(req).await.err().expect("refusal");
            assert!(
                error.to_string().contains("is not supported by the"),
                "{error}"
            );
            assert!(wire.lock().path.is_empty(), "upstream was called");
            server.abort();
        }
    }

    #[tokio::test]
    async fn claude_client_history_loses_empty_thinking_blocks() {
        let body = chunks(&[r#"{"type":"message_stop"}"#]);
        let (base, wire, server) = upstream(stream_reply(body)).await;
        let req = request(RequestOptions {
            base: &base,
            format: ProviderFormat::Claude,
            model: "br/us.anthropic.claude-sonnet-5",
            body: json!({"model":"br/us.anthropic.claude-sonnet-5","messages":[
                {"role":"user","content":"hi"},
                {"role":"assistant","content":[
                    {"type":"thinking","thinking":"  ","signature":"EqQBCkYIBxgCKkBmockmockmockmockmockmockmockmockmock"},
                    {"type":"text","text":"hello"}]},
                {"role":"user","content":"again"}]}),
            stream: true,
            client: ClientFormat::Claude,
            conn: json!({}),
            secret: "secret",
        });
        let response = BedrockExecutor.execute(req).await.unwrap();
        collect(response).await;
        let sent: Value = serde_json::from_str(&wire.lock().body).unwrap();
        assert!(!sent.to_string().contains("thinking"), "{sent}");
        assert!(sent.to_string().contains("hello"), "{sent}");
        server.abort();
    }

    #[tokio::test]
    async fn inference_profiles_are_paged_filtered_and_authenticated() {
        let seen = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let record = seen.clone();
        let app = Router::new().route(
            "/inference-profiles",
            axum::routing::get(move |uri: axum::http::Uri, headers: HeaderMap| {
                let query = uri.query().unwrap_or_default().to_owned();
                let authz = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default()
                    .to_owned();
                record.lock().push((query.clone(), authz));
                async move {
                    let page = if query.contains("nextToken") {
                        json!({"inferenceProfileSummaries":[
                            {"inferenceProfileId":"eu.anthropic.claude-b"},
                            {"inferenceProfileId":"us.anthropic.claude-a"},
                            {"inferenceProfileId":"us.anthropic.claude-gone","status":"DELETED"}]})
                    } else {
                        json!({"nextToken":"p/2=","inferenceProfileSummaries":[
                            {"inferenceProfileId":"us.anthropic.claude-a","inferenceProfileName":"A","status":"ACTIVE"},
                            {"inferenceProfileId":"us.xai.grok-4.6"}]})
                    };
                    page.to_string()
                }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let data = |key: &str| {
            json!({"accessKeyId": key, "region": "us-east-1", "allowPrivateNetworking": true})
                .as_object()
                .cloned()
                .unwrap()
        };
        let models = list_inference_profiles("bedrock", "secret", &data("AKIAIOSFODNN7EXAMPLE"), &base)
            .await
            .unwrap();
        assert_eq!(
            models,
            [
                ("us.anthropic.claude-a".to_owned(), "A".to_owned()),
                ("eu.anthropic.claude-b".to_owned(), "eu.anthropic.claude-b".to_owned()),
            ]
        );
        assert!(seen.lock().iter().all(|(_, authz)| authz.starts_with("AWS4-HMAC-SHA256 ")));
        assert_eq!(seen.lock()[1].0, "maxResults=100&nextToken=p%2F2%3D");
        seen.lock().clear();
        let grok = list_inference_profiles("bedrock-xai", "ABSKkey", &data(""), &base)
            .await
            .unwrap();
        assert_eq!(grok, [("us.xai.grok-4.6".to_owned(), "us.xai.grok-4.6".to_owned())]);
        assert!(seen.lock().iter().all(|(_, authz)| authz == "Bearer ABSKkey"));
        server.abort();
    }

    // go: internal/proxy/executor/bedrock_test.go::TestForwardBedrock_InBandExceptionBecomesAStreamError
    #[tokio::test]
    async fn in_band_exception_becomes_a_retryable_502() {
        let frame = encode_frame(
            &[
                (":event-type", "exception"),
                (":message-type", "exception"),
                (":exception-type", "ThrottlingException"),
            ],
            json!({"message":"Too many requests"})
                .to_string()
                .as_bytes(),
        );
        let (base, _, server) = upstream(stream_reply(frame)).await;
        let req = request(RequestOptions {
            base: &base,
            format: ProviderFormat::Claude,
            model: "br/us.anthropic.claude-sonnet-5",
            body: json!({"model":"br/us.anthropic.claude-sonnet-5"}),
            stream: true,
            client: ClientFormat::Chat,
            conn: json!({}),
            secret: "secret",
        });
        let Err(Error::Upstream { status, body }) = BedrockExecutor.execute(req).await else {
            panic!("want an upstream error")
        };
        assert_eq!(status, 502);
        assert!(
            body.contains("ThrottlingException") && body.contains("Too many requests"),
            "{body}"
        );
        server.abort();
    }

    // go: internal/proxy/executor/bedrock_test.go::TestForwardBedrock_TruncatedStreamIsReported
    #[tokio::test]
    async fn truncated_stream_is_reported() {
        let body = chunks(&[
            r#"{"type":"content_block_delta","delta":{"type":"text_delta","text":"half"}}"#,
        ]);
        let (base, _, server) = upstream(stream_reply(body)).await;
        let req = request(RequestOptions {
            base: &base,
            format: ProviderFormat::Claude,
            model: "br/us.anthropic.claude-sonnet-5",
            body: json!({"model":"br/us.anthropic.claude-sonnet-5"}),
            stream: true,
            client: ClientFormat::Chat,
            conn: json!({}),
            secret: "secret",
        });
        let response = BedrockExecutor.execute(req).await.unwrap();
        let (out, error) = collect(response).await;
        let Some(Error::Upstream { status, body }) = error else {
            panic!("want a 502 instead of a finished stream: {out}")
        };
        assert_eq!(status, 502);
        assert!(body.contains("ended before"), "{body}");
        assert!(
            out.contains("half"),
            "dropped the chunk that did arrive: {out}"
        );
        server.abort();
    }

    // go: internal/proxy/executor/bedrock_test.go::TestForwardBedrock_RejectsAnUnvalidatedRegion
    #[tokio::test]
    async fn rejects_an_unvalidated_region() {
        let (base, wire, server) = upstream(Arc::new(|| (200, "text/plain", vec![]))).await;
        let req = request(RequestOptions {
            base: &base,
            format: ProviderFormat::Claude,
            model: "br/us.anthropic.claude-sonnet-5",
            body: json!({"model":"br/us.anthropic.claude-sonnet-5"}),
            stream: true,
            client: ClientFormat::Chat,
            conn: json!({"region":"evil.com/x"}),
            secret: "secret",
        });
        let error = BedrockExecutor
            .execute(req)
            .await
            .err()
            .expect("region rejection");
        assert!(error.to_string().contains("invalid region"), "{error}");
        assert!(wire.lock().path.is_empty());
        server.abort();
    }

    // go: internal/proxy/executor/bedrock_test.go::TestBedrockProviderID
    #[test]
    fn provider_id_follows_the_wire_format() {
        assert_eq!(provider_id(ProviderFormat::Claude), "bedrock");
        assert_eq!(provider_id(ProviderFormat::OpenAi), "bedrock-xai");
    }

    // go: internal/proxy/bedrock_test.go::TestBedrockOverrideIsSignedWithRequest
    #[tokio::test]
    async fn operator_header_override_is_signed_with_the_request() {
        let reply: Reply = Arc::new(|| (200, "application/json", br#"{"content":[]}"#.to_vec()));
        let (base, wire, server) = upstream(reply).await;
        let mut req = request(RequestOptions {
            base: &base,
            format: ProviderFormat::Claude,
            model: "us.anthropic.claude-sonnet-5",
            body: json!({"model":"us.anthropic.claude-sonnet-5","messages":[{"role":"user","content":"hi"}]}),
            stream: false,
            client: ClientFormat::Claude,
            conn: json!({}),
            secret: "secret-key-for-test",
        });
        req.upstream
            .headers
            .push(("X-Operator-Trace".into(), "abc123".into()));
        BedrockExecutor.execute(req).await.unwrap();
        let wire = wire.lock().clone();
        assert_eq!(wire.trace, "abc123");
        assert!(
            wire.authz.to_lowercase().contains("x-operator-trace"),
            "{}",
            wire.authz
        );
        server.abort();
    }
}
