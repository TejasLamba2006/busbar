use super::{
    agent,
    composer_thinking::{self, ComposerThinkingDecoder},
    protobuf, session,
};
use crate::{ExecBody, ExecMetrics, ExecRequest, ExecResponse, shared_http_pool};
use bytes::Bytes;
use futures::StreamExt;
use http::{HeaderMap, HeaderValue};
use busbar_core::{Error, Result, Usage};
use serde_json::{Value, json};
use std::{
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const CHAT_PATH: &str = "aiserver.v1.ChatService/StreamUnifiedChatWithTools";
const AGENT_PATH: &str = "agent.v1.AgentService/Run";
/// Cursor serves Connect over HTTP/2 only. TLS targets negotiate it through ALPN and the request
/// is pinned to it; a cleartext target (an operator-supplied loopback or mock `baseUrl`) has no
/// ALPN, so the default negotiation applies instead of failing every request.
fn request_version(target: &str) -> http::Version {
    if target.starts_with("https://") {
        http::Version::HTTP_2
    } else {
        http::Version::HTTP_11
    }
}

const MODELS_URL: &str = "https://agent.api5.cursor.sh/agent.v1.AgentService/GetUsableModels";

#[derive(Debug, Clone)]
struct ModelEntry {
    id: String,
    default_on: bool,
    chat_only: bool,
    supports_agent: bool,
    hidden: bool,
    name: String,
}

type CachedModels = Vec<ModelEntry>;
type ModelCache = Mutex<std::collections::HashMap<String, (Instant, CachedModels)>>;
static MODELS_CACHE: LazyLock<ModelCache> =
    LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));

fn parse_models(data: &[u8]) -> Vec<ModelEntry> {
    let fields = protobuf::pb_decode(data);
    let mut picker = std::collections::HashMap::new();
    for field in fields.iter().filter(|field| field.number == 2) {
        let row = protobuf::pb_decode(field.value);
        let id = protobuf::pb_first_str(&row, 1).trim().to_owned();
        if !id.is_empty() {
            picker.insert(
                id,
                ModelEntry {
                    id: String::new(),
                    default_on: protobuf::pb_first_varint(&row, 2) != 0,
                    chat_only: protobuf::pb_first_varint(&row, 4) != 0,
                    supports_agent: protobuf::pb_first_varint(&row, 5) != 0,
                    hidden: protobuf::pb_first_varint(&row, 35) != 0,
                    name: String::new(),
                },
            );
        }
    }
    let mut output = Vec::new();
    for field in fields.iter().filter(|field| field.number == 1) {
        let model = protobuf::pb_decode(field.value);
        let id = protobuf::pb_first_str(&model, 1).trim().to_owned();
        if id.is_empty() || output.iter().any(|entry: &ModelEntry| entry.id == id) {
            continue;
        }
        let mut entry = picker.remove(&id).unwrap_or(ModelEntry {
            id: id.clone(),
            default_on: false,
            chat_only: false,
            supports_agent: true,
            hidden: false,
            name: String::new(),
        });
        entry.id = id;
        entry.name = [4, 5, 3]
            .into_iter()
            .map(|field| protobuf::pb_first_str(&model, field))
            .find(|name| !name.trim().is_empty())
            .unwrap_or_else(|| entry.id.clone());
        output.push(entry);
    }
    output
}

async fn resolve_auto_model(
    client: &impl crate::relay::Dial,
    headers: &HeaderMap,
    session_id: &str,
    target: &str,
) -> Option<String> {
    if let Ok(cache) = MODELS_CACHE.lock()
        && let Some((_, models)) = cache
            .get(session_id)
            .filter(|(expires, _)| *expires > Instant::now())
    {
        return pick_auto_model(models);
    }
    let url = target
        .strip_suffix(AGENT_PATH)
        .map(|base| format!("{base}agent.v1.AgentService/GetUsableModels"))
        .unwrap_or_else(|| MODELS_URL.to_owned());
    let response = client
        .post(&url)
        .version(request_version(&url))
        .headers(headers.clone())
        .header("accept", "application/proto")
        .header("content-type", "application/proto")
        .timeout(Duration::from_secs(10))
        .body(Vec::new())
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let models = parse_models(&response.bytes().await.ok()?);
    let models = models
        .into_iter()
        .filter(|model| model.supports_agent && !model.chat_only && !model.hidden)
        .collect::<Vec<_>>();
    if !models.is_empty() {
        if let Ok(mut cache) = MODELS_CACHE.lock() {
            cache.insert(
                session_id.to_owned(),
                (Instant::now() + Duration::from_secs(300), models.clone()),
            );
        } else {
            return None;
        }
    }
    pick_auto_model(&models)
}

fn pick_auto_model(models: &[ModelEntry]) -> Option<String> {
    models
        .iter()
        .find(|model| model.default_on)
        .or_else(|| models.first())
        .map(|model| model.id.clone())
}

pub(super) async fn execute_lane(
    req: &ExecRequest,
    token: &str,
    chat_target: &str,
    metrics: Arc<ExecMetrics>,
) -> Result<Option<ExecResponse>> {
    let machine = req
        .conn_data
        .get("machineId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if token.is_empty() || machine.is_empty() {
        return Ok(None);
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .min(i64::MAX as u64) as i64;
    if let Some(refresh) = req.conn_data.get("refreshToken").and_then(Value::as_str) {
        let valid_jwk = req
            .conn_data
            .get("dpopJwk")
            .and_then(session::dpop_jwk_from_material)
            .is_some();
        if session::needs_refresh(token, refresh, valid_jwk, now) {
            return Err(Error::Unauthorized("Cursor session expired".into()));
        }
    }
    let messages = request_messages(&req.body);
    let tools = request_tools(&req.body);
    let is_agent = agent_capable(&messages);
    let mut target = if is_agent {
        "https://agent.api5.cursor.sh/agent.v1.AgentService/Run".to_owned()
    } else {
        chat_target.to_owned()
    };
    if let Some(base) = req
        .conn_data
        .get("baseUrl")
        .or_else(|| req.conn_data.get("base_url"))
        .and_then(Value::as_str)
        .filter(|base| !base.trim().is_empty())
    {
        target = format!(
            "{}/{}",
            base.trim_end_matches('/'),
            if is_agent { AGENT_PATH } else { CHAT_PATH }
        );
    }
    let client = shared_http_pool()
        .egress_client(req.proxy_url.as_deref(), "rustls", &target, &req.conn_data)
        .await?;
    let mut headers = super::cursor_headers(req, token)?;
    headers.insert(
        "x-cursor-checksum",
        HeaderValue::from_str(&super::checksum(machine, super::now_ms()))
            .map_err(|e| Error::bad_request(e.to_string()))?,
    );
    let mut model = req
        .body
        .get("model")
        .and_then(Value::as_str)
        .filter(|model| !model.is_empty())
        .unwrap_or(&req.model)
        .to_owned();
    if is_agent
        && (model == "default" || model == "auto")
        && let Some(resolved) = resolve_auto_model(
            &client,
            &headers,
            headers
                .get("x-session-id")
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default(),
            &target,
        )
        .await
    {
        model = resolved;
    }
    let opener = is_agent.then(|| {
        Arc::new(AgentOpener {
            client: client.clone(),
            target: target.clone(),
            headers: headers.clone(),
            model: model.clone(),
            tools,
            reasoning_effort: req
                .body
                .get("reasoning_effort")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        })
    });
    let (response, agent_writes) = match &opener {
        Some(opener) => {
            let (response, writes) = opener.open(&messages).await?;
            (response, Some(writes))
        }
        None => {
            let frame = protobuf::encode_chat_body(&req.body, &mut super::uuid, super::now_ms());
            let response = client
                .post(&target)
                .version(request_version(&target))
                .headers(headers)
                .body(frame)
                .send()
                .await
                .map_err(|e| Error::Transport(e.to_string()))?;
            (response, None)
        }
    };
    let status = response.status().as_u16();
    let response_headers = response.headers().clone();
    if !(200..300).contains(&status) {
        let body = response
            .bytes()
            .await
            .map_err(|e| Error::Transport(e.to_string()))?;
        return Ok(Some(ExecResponse {
            status,
            headers: response_headers,
            body: ExecBody::Buffered(body),
            metrics,
        }));
    }
    let started = Instant::now();
    let input_len = req.body.to_string().len();
    if req.stream {
        let stream: crate::ByteStream = match (opener, agent_writes) {
            (Some(opener), Some(writes)) => Box::pin(stream_agent(
                (opener, writes),
                response,
                messages,
                input_len,
                model,
                started,
                metrics.clone(),
            )),
            _ => Box::pin(stream_chat(
                response.bytes_stream(),
                input_len,
                model,
                started,
                metrics.clone(),
            )),
        };
        return Ok(Some(ExecResponse {
            status,
            headers: response_headers,
            body: ExecBody::Stream(stream),
            metrics,
        }));
    }
    let (content, thinking, calls) = match (opener, agent_writes) {
        (Some(opener), Some(writes)) => collect_agent(&opener, response, writes, &messages).await?,
        _ => collect(response.bytes_stream(), false, None).await?,
    };
    let response = completion(&model, &content, &thinking, calls, input_len);
    Ok(Some(ExecResponse {
        status,
        headers: response_headers,
        body: ExecBody::Buffered(Bytes::from(serde_json::to_vec(&response)?)),
        metrics,
    }))
}

/// Opens AgentService turns for one request; a retry reopens with a different message list.
struct AgentOpener {
    client: crate::relay::EgressClient,
    target: String,
    headers: HeaderMap,
    model: String,
    tools: Vec<protobuf::Tool>,
    reasoning_effort: String,
}

impl AgentOpener {
    /// Posts the run frame and keeps the request body open for the mid-stream acknowledgements.
    async fn open(
        &self,
        messages: &[protobuf::ChatMessage],
    ) -> Result<(reqwest::Response, tokio::sync::mpsc::UnboundedSender<Bytes>)> {
        let frame = agent::build_run_frame(
            messages,
            &self.model,
            &self.tools,
            &self.reasoning_effort,
            &mut super::uuid,
        );
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel::<Bytes>();
        sender
            .send(Bytes::from(frame))
            .map_err(|_| Error::Transport("Cursor AgentService request closed".into()))?;
        let stream = futures::stream::unfold(receiver, |mut receiver| async move {
            receiver
                .recv()
                .await
                .map(|bytes| (Ok::<_, std::io::Error>(bytes), receiver))
        });
        let response = self
            .client
            .post(&self.target)
            .version(request_version(&self.target))
            .headers(self.headers.clone())
            .body(reqwest::Body::wrap_stream(stream))
            .send()
            .await
            .map_err(|e| Error::Transport(e.to_string()))?;
        Ok((response, sender))
    }

    /// A retry turn: a non-200 answer surfaces as the upstream error.
    async fn reopen(
        &self,
        messages: &[protobuf::ChatMessage],
    ) -> Result<(reqwest::Response, tokio::sync::mpsc::UnboundedSender<Bytes>)> {
        let (response, sender) = self.open(messages).await?;
        let status = response.status();
        if status != http::StatusCode::OK {
            let body = response
                .text()
                .await
                .map_err(|e| Error::Transport(e.to_string()))?;
            return Err(Error::Upstream {
                status: status.as_u16(),
                body,
            });
        }
        Ok((response, sender))
    }
}

/// Non-stream AgentService turn with the long-session empty-turn retry (Go `runNonStream`).
async fn collect_agent(
    opener: &AgentOpener,
    mut response: reqwest::Response,
    mut writes: tokio::sync::mpsc::UnboundedSender<Bytes>,
    messages: &[protobuf::ChatMessage],
) -> Result<(String, String, Vec<Value>)> {
    let mut attempt = 0;
    loop {
        let (content, thinking, calls) = collect(response.bytes_stream(), true, Some(writes)).await?;
        if content.is_empty() && thinking.is_empty() && calls.is_empty() {
            if attempt < agent::EMPTY_TURN_MAX_RETRIES && messages.len() >= agent::TAIL_ONLY_THRESHOLD {
                attempt += 1;
                (response, writes) = opener.reopen(&agent::tail_only_messages(messages)).await?;
                continue;
            }
            return Err(Error::Upstream {
                status: 400,
                body: "Cursor AgentService returned an empty turn".into(),
            });
        }
        return Ok((content, thinking, calls));
    }
}

fn request_messages(body: &Value) -> Vec<protobuf::ChatMessage> {
    body.get("messages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|message| protobuf::ChatMessage {
            role: message
                .get("role")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            content: message.get("content").cloned().unwrap_or(Value::Null),
            tool_calls: message
                .get("tool_calls")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|call| protobuf::AgentToolCall {
                    id: call
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    name: call
                        .pointer("/function/name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    arguments: call
                        .pointer("/function/arguments")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                })
                .collect(),
            tool_call_id: message
                .get("tool_call_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        })
        .collect()
}

fn request_tools(body: &Value) -> Vec<protobuf::Tool> {
    body.get("tools")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|tool| protobuf::Tool {
            name: tool
                .pointer("/function/name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            description: tool
                .pointer("/function/description")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            parameters: tool
                .pointer("/function/parameters")
                .cloned()
                .unwrap_or(Value::Null),
        })
        .collect()
}

fn agent_capable(messages: &[protobuf::ChatMessage]) -> bool {
    !messages.is_empty()
        && messages.iter().all(|message| match &message.content {
            Value::Array(parts) => parts.iter().all(|part| {
                part.get("type")
                    .and_then(Value::as_str)
                    .is_none_or(|kind| kind == "text")
            }),
            _ => true,
        })
}

pub(super) fn completion(model: &str, text: &str, thinking: &str, tools: Vec<Value>, input: usize) -> Value {
    // Go `writeCompletion`: a Composer turn answers after the closing think tag inside its thinking.
    let visible = if text.is_empty() && composer_thinking::is_composer_model(model) {
        composer_thinking::visible_from_thinking(thinking)
    } else {
        text
    };
    let mut message =
        json!({"role":"assistant","content":if visible.is_empty(){Value::Null}else{json!(visible)}});
    if !thinking.is_empty() {
        message["reasoning_content"] = json!(thinking);
    }
    if !tools.is_empty() {
        message["tool_calls"] = json!(tools);
    }
    json!({"id":format!("chatcmpl-cursor-{}",super::uuid()),"object":"chat.completion","created":super::now_ms()/1000,"model":model,"choices":[{"index":0,"message":message,"finish_reason":if tools.is_empty(){"stop"}else{"tool_calls"}}],"usage":protobuf::cursor_estimate_usage(input,text.len())})
}

async fn collect<S>(
    mut stream: S,
    is_agent: bool,
    agent_writes: Option<tokio::sync::mpsc::UnboundedSender<Bytes>>,
) -> Result<(String, String, Vec<Value>)>
where
    S: futures::Stream<Item = std::result::Result<Bytes, reqwest::Error>> + Unpin,
{
    let mut pending = Vec::new();
    let mut text = String::new();
    let mut thinking = String::new();
    let mut tools = Vec::new();
    while let Some(chunk) = stream.next().await {
        pending.extend_from_slice(&chunk.map_err(|e| Error::Transport(e.to_string()))?);
        let (frames, rest) = protobuf::decode_frames(&pending);
        pending = rest.to_vec();
        for frame in frames {
            if is_agent {
                if frame.flags & 2 != 0
                    && let Some((message, auth)) = session::trailer_error(&frame.payload)
                {
                    return Err(Error::Upstream {
                        status: if auth { 401 } else { 400 },
                        body: message,
                    });
                }
                if let Some((message, limited)) = protobuf::is_error(&frame.payload) {
                    return Err(Error::Upstream {
                        status: if limited { 429 } else { 400 },
                        body: message,
                    });
                }
                let decoded = agent::decode_frame(&frame.payload);
                if let Some(sender) = &agent_writes {
                    for ack in decoded.acknowledgements {
                        sender.send(Bytes::from(ack)).map_err(|_| {
                            Error::Transport("Cursor AgentService request closed".into())
                        })?;
                    }
                }
                text.push_str(&decoded.event.text);
                thinking.push_str(&decoded.event.thinking);
                if let Some(tool) = decoded.event.tool {
                    tools.push(json!({"id":tool.id,"type":"function","function":{"name":tool.name,"arguments":tool.arguments}}));
                }
                if decoded.event.finished {
                    return Ok((text, thinking, tools));
                }
            } else {
                if let Some((message, limited)) = protobuf::is_error(&frame.payload) {
                    return Err(Error::Upstream {
                        status: if limited { 429 } else { 400 },
                        body: message,
                    });
                }
                let event = protobuf::extract(&frame.payload);
                text.push_str(&event.text);
                thinking.push_str(&event.thinking);
                if let Some(tool) = event.tool {
                    tools.push(json!({"id":tool.id,"type":"function","function":{"name":tool.name,"arguments":tool.arguments}}));
                }
            }
        }
    }
    Ok((text, thinking, tools))
}

fn stream_chat<S>(
    mut stream: S,
    input: usize,
    model: String,
    started: Instant,
    metrics: Arc<ExecMetrics>,
) -> impl futures::Stream<Item = Result<Bytes>> + Send + 'static
where
    S: futures::Stream<Item = std::result::Result<Bytes, reqwest::Error>> + Unpin + Send + 'static,
{
    async_stream::try_stream! {
        let mut pending = Vec::new(); let mut role = false; let mut count = 0usize; let mut decoder = ComposerThinkingDecoder::default();
        let mut tool_indexes: Vec<String> = Vec::new(); let mut finish_reason = "stop";
        let id = format!("chatcmpl-cursor-{}", super::uuid()); let created = super::now_ms() / 1000;
        while let Some(chunk) = stream.next().await {
            pending.extend_from_slice(&chunk.map_err(|e| Error::Transport(e.to_string()))?);
            let (frames, rest) = protobuf::decode_frames(&pending); pending = rest.to_vec();
            for frame in frames {
                if let Some((message, limited)) = protobuf::is_error(&frame.payload) { Err(Error::Upstream { status: if limited { 429 } else { 400 }, body: message })?; }
                let event = protobuf::extract(&frame.payload);
                if let Some(tool) = event.tool {
                    // Tool-call frames stream as OpenAI tool_calls deltas; the turn closes as tool_calls.
                    if !role {
                        role = true;
                        let raw = serde_json::to_vec(&json!({"id":id,"object":"chat.completion.chunk","created":created,"model":model,"choices":[{"index":0,"delta":{"role":"assistant","content":""},"finish_reason":Value::Null}]}))?;
                        yield Bytes::from([b"data: ".as_slice(), &raw, b"\n\n"].concat());
                    }
                    let index = tool_indexes.iter().position(|known| *known == tool.id).unwrap_or_else(|| { tool_indexes.push(tool.id.clone()); tool_indexes.len() - 1 });
                    let raw = serde_json::to_vec(&json!({"id":id,"object":"chat.completion.chunk","created":created,"model":model,"choices":[{"index":0,"delta":{"tool_calls":[{"index":index,"id":tool.id,"type":"function","function":{"name":tool.name,"arguments":tool.arguments}}]},"finish_reason":Value::Null}]}))?;
                    metrics.mark_ttft(started);
                    yield Bytes::from([b"data: ".as_slice(), &raw, b"\n\n"].concat());
                    if tool.last { finish_reason = "tool_calls"; }
                    continue;
                }
                let mut delta = serde_json::Map::new();
                if !role { delta.insert("role".into(), json!("assistant")); role = true; }
                if !event.text.is_empty() { count += event.text.len(); delta.insert("content".into(), json!(event.text)); }
                if !event.thinking.is_empty() { delta.insert("thinking".into(), json!(event.thinking)); }
                if delta.contains_key("content") || delta.contains_key("thinking") {
                    metrics.mark_ttft(started);
                    let raw = serde_json::to_vec(&json!({"id":id,"object":"chat.completion.chunk","created":created,"model":model,"choices":[{"index":0,"delta":delta,"finish_reason":Value::Null}]}))?;
                    yield Bytes::from([b"data: ".as_slice(), &decoder.process(&raw), b"\n\n"].concat());
                }
            }
        }
        if !role {
            let raw = serde_json::to_vec(&json!({"id":id,"object":"chat.completion.chunk","created":created,"model":model,"choices":[{"index":0,"delta":{"role":"assistant","content":""},"finish_reason":Value::Null}]}))?;
            yield Bytes::from([b"data: ".as_slice(), &raw, b"\n\n"].concat());
        }
        let usage = protobuf::cursor_estimate_usage(input, count); metrics.set_usage(Usage { prompt_tokens: usage["prompt_tokens"].as_u64().unwrap_or_default(), completion_tokens: usage["completion_tokens"].as_u64().unwrap_or_default(), ..Usage::default() });
        yield Bytes::from([b"data: ".as_slice(), &serde_json::to_vec(&json!({"id":id,"object":"chat.completion.chunk","created":created,"model":model,"choices":[{"index":0,"delta":{},"finish_reason":finish_reason}],"usage":usage}))?, b"\n\n"].concat());
        yield Bytes::from_static(b"data: [DONE]\n\n");
    }
}

fn stream_agent(
    (opener, writes): (Arc<AgentOpener>, tokio::sync::mpsc::UnboundedSender<Bytes>),
    response: reqwest::Response,
    messages: Vec<protobuf::ChatMessage>,
    input: usize,
    model: String,
    started: Instant,
    metrics: Arc<ExecMetrics>,
) -> impl futures::Stream<Item = Result<Bytes>> + Send + 'static {
    async_stream::try_stream! {
        let mut stream = response.bytes_stream();
        let mut agent_writes = Some(writes);
        let mut attempt = 0usize;
        let mut pending = Vec::new();
        let mut role = false;
        let mut count = 0usize;
        let id = format!("chatcmpl-cursor-{}", super::uuid());
        let created = super::now_ms() / 1000;
        let mut finished = false;
        let mut tool_called = false;
        let composer = composer_thinking::is_composer_model(&model);
        let mut decoder = ComposerThinkingDecoder::default();
        let (mut thinking_all, mut answered) = (String::new(), false);
        loop {
        while !finished {
            let Some(chunk) = stream.next().await else { break; };
            pending.extend_from_slice(&chunk.map_err(|e| Error::Transport(e.to_string()))?);
            let (frames, rest) = protobuf::decode_frames(&pending);
            pending = rest.to_vec();
            for frame in frames {
                if frame.flags & 2 != 0
                    && let Some((message, auth)) = session::trailer_error(&frame.payload) {
                        Err(Error::Upstream { status: if auth { 401 } else { 400 }, body: message })?;
                    }
                if let Some((message, limited)) = protobuf::is_error(&frame.payload) {
                    Err(Error::Upstream { status: if limited { 429 } else { 400 }, body: message })?;
                }
                let decoded = agent::decode_frame(&frame.payload);
                if let Some(sender) = &agent_writes {
                    for ack in decoded.acknowledgements {
                        sender.send(Bytes::from(ack)).map_err(|_| Error::Transport("Cursor AgentService request closed".into()))?;
                    }
                }
                let event = decoded.event;
                finished |= event.finished;
                let mut delta = serde_json::Map::new();
                if !role && (!event.text.is_empty() || !event.thinking.is_empty() || event.tool.is_some()) {
                    delta.insert("role".into(), json!("assistant"));
                    role = true;
                }
                if !event.text.is_empty() {
                    count += event.text.len();
                    answered = true;
                    delta.insert("content".into(), json!(event.text));
                }
                if !event.thinking.is_empty() {
                    thinking_all.push_str(&event.thinking);
                    // Go: a Composer turn streams its visible answer out of the thinking deltas.
                    if composer && event.text.is_empty() {
                        let visible = decoder.extract_visible(&event.thinking);
                        if !visible.is_empty() {
                            count += visible.len();
                            answered = true;
                            delta.insert("content".into(), json!(visible));
                        }
                    }
                    delta.insert("reasoning_content".into(), json!(event.thinking));
                }
                if event.tool.is_some() { answered = true; tool_called = true; }
                if let Some(tool) = event.tool {
                    delta.insert("tool_calls".into(), json!([{"index":0,"id":tool.id,"type":"function","function":{"name":tool.name,"arguments":tool.arguments}}]));
                }
                if !delta.is_empty() {
                    metrics.mark_ttft(started);
                    yield Bytes::from([b"data: ".as_slice(), &serde_json::to_vec(&json!({"id":id,"object":"chat.completion.chunk","created":created,"model":model,"choices":[{"index":0,"delta":delta,"finish_reason":Value::Null}]}))?, b"\n\n"].concat());
                }
                if finished { break; }
            }
        }
        drop(agent_writes.take());
        // Go: a long session that streamed nothing retries once with a tail-only frame.
        if !answered && attempt < agent::EMPTY_TURN_MAX_RETRIES && messages.len() >= agent::TAIL_ONLY_THRESHOLD {
            attempt += 1;
            let (next, next_writes) = opener.reopen(&agent::tail_only_messages(&messages)).await?;
            stream = next.bytes_stream();
            agent_writes = Some(next_writes);
            pending.clear();
            finished = false;
            thinking_all.clear();
            decoder = ComposerThinkingDecoder::default();
            continue;
        }
        break;
        }
        // Go: a thinking-only turn flushes its thinking as the answer (Composer: the part after the
        // closing tag) instead of ending empty.
        if !answered {
            let fallback = if composer {
                composer_thinking::visible_from_thinking(&thinking_all).to_owned()
            } else {
                thinking_all.trim().to_owned()
            };
            if fallback.is_empty() {
                Err(Error::Upstream { status: 400, body: "Cursor AgentService returned an empty turn".into() })?;
            }
            count += fallback.len();
            let mut delta = json!({"content": fallback});
            if !role { delta["role"] = json!("assistant"); }
            yield Bytes::from([b"data: ".as_slice(), &serde_json::to_vec(&json!({"id":id,"object":"chat.completion.chunk","created":created,"model":model,"choices":[{"index":0,"delta":delta,"finish_reason":Value::Null}]}))?, b"\n\n"].concat());
        }
        let usage = protobuf::cursor_estimate_usage(input, count);
        metrics.set_usage(Usage { prompt_tokens: usage["prompt_tokens"].as_u64().unwrap_or_default(), completion_tokens: usage["completion_tokens"].as_u64().unwrap_or_default(), ..Usage::default() });
        yield Bytes::from([b"data: ".as_slice(), &serde_json::to_vec(&json!({"id":id,"object":"chat.completion.chunk","created":created,"model":model,"choices":[{"index":0,"delta":{},"finish_reason":if tool_called { "tool_calls" } else { "stop" }}],"usage":usage}))?, b"\n\n"].concat());
        yield Bytes::from_static(b"data: [DONE]\n\n");
    }
}

#[cfg(test)]
mod tests {
    // go: internal/proxy/executor/cursor_protobuf_test.go::TestCursorIsAgentCapable
    #[test]
    fn agent_service_requires_nonempty_text_only_messages() {
        assert!(agent_capable(&[protobuf::ChatMessage { role: "user".into(), content: json!("hi"), ..Default::default() }]));
        assert!(!agent_capable(&[]));
        for content in [
            json!([{"type":"image_url","image_url":{"url":"http://x"}}]),
            json!([{"type":"text","text":"hi"},{"type":"image_url","image_url":{"url":"http://x"}}]),
        ] {
            assert!(!agent_capable(&[protobuf::ChatMessage { role: "user".into(), content, ..Default::default() }]));
        }
    }

    // go: internal/proxy/executor/cursor_protobuf_test.go::TestCursorNormalizeToolMessages
    #[test]
    fn tool_history_normalizes_into_assistant_results() {
        let messages = vec![
            json!({"role":"user","content":"q"}),
            json!({"role":"assistant","tool_calls":[{"id":"call_1","type":"function","function":{"name":"Read","arguments":"{}"}}]}),
            json!({"role":"tool","tool_call_id":"call_1","name":"Read","content":"file body"}),
            json!({"role":"user","content":"next"}),
        ];
        let normalized = protobuf::normalize_messages(&messages);
        assert!(normalized.iter().all(|message| message["role"] != "tool"));
        assert_eq!(normalized.iter().map(|message| message["tool_results"].as_array().map_or(0, Vec::len)).sum::<usize>(), 1);
        let result = normalized.iter().find(|message| message.get("tool_results").is_some()).unwrap();
        assert_eq!(result["tool_results"][0]["tool_call_id"], "call_1");
        assert_eq!(result["tool_results"][0]["result_content"], "file body");
    }
    use super::*;

    #[test]
    fn cursor_model_catalog_picks_default_agent_model_and_falls_back() {
        let models = vec![
            ModelEntry {
                id: "chat-only".into(),
                default_on: true,
                chat_only: true,
                supports_agent: true,
                hidden: false,
                name: "chat-only".into(),
            },
            ModelEntry {
                id: "agent".into(),
                default_on: true,
                chat_only: false,
                supports_agent: true,
                hidden: false,
                name: "Agent".into(),
            },
            ModelEntry {
                id: "other".into(),
                default_on: false,
                chat_only: false,
                supports_agent: true,
                hidden: false,
                name: "Other".into(),
            },
        ];
        let usable = models
            .into_iter()
            .filter(|model| model.supports_agent && !model.chat_only && !model.hidden)
            .collect::<Vec<_>>();
        assert_eq!(pick_auto_model(&usable).as_deref(), Some("agent"));
        assert_eq!(pick_auto_model(&[]), None);
    }

    #[test]
    fn cursor_model_catalog_parser_merges_flags_and_falls_back_without_picker() {
        let mut details = protobuf::pb_str_field(1, "model-agent");
        details.extend(protobuf::pb_str_field(4, "Agent Name"));
        let mut flags = protobuf::pb_str_field(1, "model-agent");
        flags.extend(protobuf::pb_varint_field(2, 1));
        flags.extend(protobuf::pb_varint_field(5, 1));
        let mut response = protobuf::pb_len_field(1, &details);
        response.extend(protobuf::pb_len_field(2, &flags));
        let models = parse_models(&response);
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "model-agent");
        assert_eq!(models[0].name, "Agent Name");
        assert!(models[0].supports_agent && models[0].default_on);

        let mut details = protobuf::pb_str_field(1, "model-without-picker");
        details.extend(protobuf::pb_str_field(5, "Fallback name"));
        let models = parse_models(&protobuf::pb_len_field(1, &details));
        assert_eq!(models[0].name, "Fallback name");
        assert!(models[0].supports_agent);
    }
}
