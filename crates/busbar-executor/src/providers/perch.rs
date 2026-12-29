//! Perch (`open-sse/executors/perch.js`): a plan-based coding-agent proxy. A call needs a turn
//! ticket (40 calls each), its body is a `model-call` wrapper, and its stream is Perch's own
//! `data: {type: ...}` events, re-emitted here as Chat chunks for the shared translation tail.

use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use chrono::Utc;
use futures::StreamExt;
use busbar_core::{ClientFormat, Error, Result};
use parking_lot::Mutex;
use serde_json::{Map, Value, json};

use crate::{
    ExecRequest, ExecResponse, Executor,
    executors::{ExecutorMode, respond_prepared, responses_to_chat_body},
};

const CALL_PATH: &str = "/api/perch-terminal/model-call";
const TICKET_PATH: &str = "/api/perch-terminal/turn-ticket";
/// `oauth.cliVersion` of Busbar's registry row; Perch reads it as the CLI it is talking to.
const CLI_VERSION: &str = "2.4.147";
const TICKET_CALLS: u32 = 40; // "standard" profile budget per ticket
const TICKET_TIMEOUT: Duration = Duration::from_secs(8);
const PROMO_SPENT: &str = "Perch free promo limit reached; continuing would bill your paid Perch plan. Pick another model.";

#[derive(Clone)]
struct Ticket {
    token: String,
    ticket_id: String,
    run_id: String,
    expires_at_ms: i64,
    calls: u32,
}

/// Per access token; in memory only, a restart just mints a new ticket.
static TICKETS: LazyLock<Mutex<HashMap<String, Ticket>>> = LazyLock::new(Mutex::default);

pub struct PerchExecutor;

fn failure(status: u16, message: &str, code: &str) -> Error {
    Error::Upstream {
        status,
        body: json!({"error": {"message": message, "type": code, "code": code}}).to_string(),
    }
}

fn to_ticket(reply: &Value) -> Option<Ticket> {
    let text = |key: &str| reply.get(key).and_then(Value::as_str).filter(|value| !value.is_empty());
    if reply.get("ok").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let expires_at_ms = text("expiresAt")
        .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
        .map_or_else(|| Utc::now().timestamp_millis() + 300_000, |at| at.timestamp_millis());
    Some(Ticket {
        token: text("ticket")?.to_owned(),
        ticket_id: text("ticketId")?.to_owned(),
        run_id: text("runId")?.to_owned(),
        expires_at_ms,
        calls: 0,
    })
}

async fn post_ticket(client: &crate::relay::EgressClient, app: &str, token: &str, body: Value) -> Result<(u16, Value)> {
    let mut body = body;
    body["ticketClient"] = json!(2);
    let response = client
        .post(format!("{app}{TICKET_PATH}"))
        .headers(base_headers(token))
        .timeout(TICKET_TIMEOUT)
        .json(&body)
        .send()
        .await
        .map_err(|error| Error::Transport(format!("perch ticket: {error}")))?;
    let status = response.status().as_u16();
    Ok((status, response.json().await.unwrap_or(Value::Null)))
}

fn base_headers(token: &str) -> http::HeaderMap {
    let mut headers = http::HeaderMap::new();
    let mut put = |name: &'static str, value: String| {
        if let Ok(value) = http::HeaderValue::from_str(&value) {
            headers.insert(name, value);
        }
    };
    put("content-type", "application/json".into());
    put("authorization", format!("Bearer {token}"));
    put("user-agent", format!("perchai-cli/{CLI_VERSION}"));
    put("x-perch-locale", "en".into());
    headers
}

/// Reuses a live ticket, renews an exhausted or expiring one, else mints a fresh one. `None`
/// means the server does not enforce tickets.
async fn ensure_ticket(client: &crate::relay::EgressClient, app: &str, token: &str) -> Result<Option<Ticket>> {
    let current = TICKETS.lock().get(token).cloned();
    if let Some(current) = &current {
        if current.expires_at_ms - Utc::now().timestamp_millis() > 15_000 && current.calls < TICKET_CALLS {
            return Ok(Some(current.clone()));
        }
        let renewed = post_ticket(client, app, token, json!({"renew": true, "ticketId": current.ticket_id}))
            .await
            .ok()
            .filter(|(status, _)| (200..300).contains(status))
            .and_then(|(_, reply)| to_ticket(&reply));
        if let Some(renewed) = renewed {
            TICKETS.lock().insert(token.to_owned(), renewed.clone());
            return Ok(Some(renewed));
        }
        TICKETS.lock().remove(token);
    }
    let (status, reply) = post_ticket(client, app, token, json!({"surface": "cli", "profile": "standard"})).await?;
    let text = |key: &str, fallback: &str| reply.get(key).and_then(Value::as_str).filter(|value| !value.is_empty()).unwrap_or(fallback).to_owned();
    match status {
        429 => return Err(failure(429, &text("error", "Perch turn rate limit reached"), &text("errorCode", "turn_rate_limited"))),
        401 => return Err(failure(401, "Perch session expired. Sign in again.", "unauthorized")),
        _ => {}
    }
    let Some(ticket) = to_ticket(&reply) else {
        // The server may run with tickets not enforced: proceed ticketless.
        if (200..300).contains(&status) && reply.get("enforced").and_then(Value::as_bool) != Some(true) {
            return Ok(None);
        }
        let status = if (200..300).contains(&status) { 403 } else { status };
        return Err(failure(status, &text("error", "Perch turn ticket refused"), &text("errorCode", "ticket_refused")));
    };
    TICKETS.lock().insert(token.to_owned(), ticket.clone());
    Ok(Some(ticket))
}

/// OpenAI chat body -> Perch `model-call` wrapper.
fn build_body(body: &Value, option_id: Option<&str>, run_id: &str) -> Value {
    let mut request = Map::new();
    request.insert("messages".into(), body.get("messages").filter(|messages| !messages.is_null()).cloned().unwrap_or_else(|| json!([])));
    if let Some(tools) = body.get("tools").filter(|tools| tools.as_array().is_some_and(|tools| !tools.is_empty())) {
        request.insert("tools".into(), tools.clone());
    }
    let budget = ["max_completion_tokens", "max_tokens"].iter().filter_map(|key| body.get(key)).find(|value| value.as_f64().is_some_and(|number| number != 0.0));
    if let Some(budget) = budget {
        request.insert("maxOutputTokens".into(), budget.clone());
    }
    if let Some(temperature) = body.get("temperature").filter(|value| value.is_number()) {
        request.insert("temperature".into(), temperature.clone());
    }
    for (from, to) in [("tool_choice", "toolChoice"), ("response_format", "responseFormat")] {
        if let Some(value) = body.get(from).filter(|value| !value.is_null() && **value != json!("")) {
            request.insert(to.into(), value.clone());
        }
    }
    let mut wrapper = json!({
        "request": request,
        "runId": run_id,
        "lane": "chat",
        "strictManual": option_id.is_some(),
        "preferredModelId": null,
        "avoidModelIds": [],
        "attribution": null,
        "clientSurface": "cli",
    });
    if let Some(option) = option_id {
        wrapper["manualModelOptionId"] = json!(option);
    }
    wrapper
}

fn chunk(id: &str, model: &str, delta: Value, finish: Option<&str>, usage: Option<Value>) -> Bytes {
    let mut value = json!({
        "id": id,
        "object": "chat.completion.chunk",
        "created": Utc::now().timestamp(),
        "model": model,
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
    });
    if let Some(usage) = usage {
        value["usage"] = usage;
    }
    Bytes::from(format!("data: {value}\n\n"))
}

fn map_usage(usage: &Value) -> Option<Value> {
    if !usage.is_object() {
        return None;
    }
    let number = |keys: &[&str]| keys.iter().find_map(|key| usage.get(key).and_then(Value::as_i64));
    let prompt = number(&["inputTokens", "promptTokens", "prompt_tokens"]).unwrap_or(0);
    let completion = number(&["outputTokens", "completionTokens", "completion_tokens"]).unwrap_or(0);
    let total = number(&["totalTokens", "total_tokens"]).unwrap_or_else(|| number(&["inputTokens"]).unwrap_or(0) + number(&["outputTokens"]).unwrap_or(0));
    Some(json!({"prompt_tokens": prompt, "completion_tokens": completion, "total_tokens": total}))
}

/// Perch's events as Chat chunks. Tool calls arrive as cumulative snapshots (`{id, name,
/// arguments}`), so only the new argument bytes are emitted.
struct Converter {
    id: String,
    model: String,
    /// Tool id -> argument bytes already emitted; the position is the call's index.
    sent: Vec<(String, usize)>,
    started: bool,
    finished: bool,
}

impl Converter {
    fn new(model: String) -> Self {
        Self { id: format!("chatcmpl-{}", uuid::Uuid::new_v4()), model, sent: Vec::new(), started: false, finished: false }
    }

    fn delta(&self, delta: Value) -> Bytes {
        chunk(&self.id, &self.model, delta, None, None)
    }

    fn role(&mut self, out: &mut Vec<Bytes>) {
        if !self.started {
            self.started = true;
            out.push(self.delta(json!({"role": "assistant", "content": ""})));
        }
    }

    fn tools(&mut self, calls: Option<&Value>, out: &mut Vec<Bytes>) {
        for call in calls.and_then(Value::as_array).into_iter().flatten() {
            let (Some(call_id), Some(name)) = (
                call.get("id").and_then(Value::as_str).filter(|value| !value.is_empty()),
                call.get("name").and_then(Value::as_str).filter(|value| !value.is_empty()),
            ) else {
                continue;
            };
            let arguments = match call.get("arguments") {
                Some(Value::String(text)) => text.clone(),
                other => other.cloned().unwrap_or_else(|| json!({})).to_string(),
            };
            let index = if let Some(index) = self.sent.iter().position(|(seen, _)| seen == call_id) {
                index
            } else {
                self.sent.push((call_id.to_owned(), 0));
                let index = self.sent.len() - 1;
                out.push(self.delta(json!({"tool_calls": [{"index": index, "id": call_id, "type": "function", "function": {"name": name, "arguments": ""}}]})));
                index
            };
            if arguments.len() > self.sent[index].1
                && let Some(fresh) = arguments.get(self.sent[index].1..)
            {
                out.push(self.delta(json!({"tool_calls": [{"index": index, "function": {"arguments": fresh}}]})));
                self.sent[index].1 = arguments.len();
            }
        }
    }

    fn fail(&mut self, message: &str, out: &mut Vec<Bytes>) {
        if !self.finished {
            self.finished = true;
            out.push(Bytes::from(format!("data: {}\n\n", json!({"error": {"message": message, "type": "perch_error"}}))));
            out.push(Bytes::from_static(b"data: [DONE]\n\n"));
        }
    }

    fn finish(&mut self, usage: Option<Value>, out: &mut Vec<Bytes>) {
        if !self.finished {
            self.role(out);
            self.finished = true;
            let reason = if self.sent.is_empty() { "stop" } else { "tool_calls" };
            out.push(chunk(&self.id, &self.model, json!({}), Some(reason), usage));
            out.push(Bytes::from_static(b"data: [DONE]\n\n"));
        }
    }

    fn event(&mut self, event: &Value, out: &mut Vec<Bytes>) {
        let text = event.get("text").and_then(Value::as_str);
        match event.get("type").and_then(Value::as_str) {
            Some("answer_delta") if text.is_some() => {
                self.role(out);
                out.push(self.delta(json!({"content": text})));
            }
            Some("reasoning_delta") if text.is_some() => {
                self.role(out);
                out.push(self.delta(json!({"reasoning_content": text})));
            }
            Some("tool_call_delta" | "tool_use_end") => {
                self.role(out);
                self.tools(event.get("toolCalls"), out);
            }
            Some("done") if event.get("ok").and_then(Value::as_bool) == Some(false) => {
                // The server wants consent to bill the paid card; consent is never sent.
                if event.get("errorCode").and_then(Value::as_str) == Some("promo_overflow_decision") {
                    self.fail(PROMO_SPENT, out);
                } else {
                    let reason = match event.get("error") {
                        Some(Value::String(text)) if !text.is_empty() => text.clone(),
                        Some(other) if !other.is_null() && *other != json!(false) => other.to_string(),
                        _ => "Perch model call failed".to_owned(),
                    };
                    self.fail(&reason, out);
                }
            }
            Some("done") => {
                self.role(out);
                self.tools(event.get("toolCalls"), out);
                let usage = event.get("usage").and_then(map_usage);
                self.finish(usage, out);
            }
            Some("error") => {
                let message = event.get("message").and_then(Value::as_str).filter(|text| !text.is_empty()).unwrap_or("Perch stream error");
                self.fail(message, out);
            }
            // stream_restart / retrying / model_call_failed: server-side failover, nothing to forward.
            _ => {}
        }
    }
}

fn to_chat_stream(upstream: crate::ByteStream, model: String) -> crate::ByteStream {
    Box::pin(async_stream::stream! {
        let mut converter = Converter::new(model);
        let mut upstream = upstream;
        let mut buffer = String::new();
        while let Some(part) = upstream.next().await {
            let mut out = Vec::new();
            match part {
                Ok(part) => {
                    buffer.push_str(&String::from_utf8_lossy(&part));
                    while let Some(end) = buffer.find('\n') {
                        let line: String = buffer.drain(..=end).collect();
                        if let Some(payload) = line.strip_prefix("data:")
                            && let Ok(event) = serde_json::from_str::<Value>(payload.trim())
                        {
                            converter.event(&event, &mut out);
                        }
                    }
                }
                Err(error) => converter.fail(&error.to_string(), &mut out),
            }
            for item in out {
                yield Ok(item);
            }
        }
        let mut out = Vec::new();
        converter.finish(None, &mut out);
        for item in out {
            yield Ok(item);
        }
    })
}

#[async_trait]
impl Executor for PerchExecutor {
    async fn execute(&self, mut req: ExecRequest) -> Result<ExecResponse> {
        let token = req.credential.clone();
        if token.is_empty() {
            return Err(failure(401, "Perch session missing. Sign in again.", "unauthorized"));
        }
        let call_url = req.upstream.url.clone();
        let app = call_url.strip_suffix(CALL_PATH).unwrap_or(&call_url).trim_end_matches('/').to_owned();
        let pool = crate::pool::shared_http_pool();
        let client = pool.egress_client(req.proxy_url.as_deref(), "rustls", &call_url, &req.conn_data).await?;

        let mut ticket = ensure_ticket(&client, &app, &token).await?;
        let option = (req.model != "auto").then(|| busbar_providers::models::provider_model_upstream_id("perch", &req.model));
        let chat = match req.client_format {
            ClientFormat::Claude => busbar_translator::claude::translate_claude_to_openai_request_for(&req.body, &req.provider, &req.model),
            ClientFormat::Responses => responses_to_chat_body(&req.body, &mut Default::default())?,
            _ => req.body.clone(),
        };
        let mut wrapper = build_body(&chat, option.as_deref(), ticket.as_ref().map_or("", |ticket| ticket.run_id.as_str()));
        if ticket.is_none() {
            wrapper["runId"] = json!(uuid::Uuid::new_v4().to_string());
        }
        let send = |ticket: Option<&Ticket>, wrapper: &Value| {
            let mut headers = base_headers(&token);
            headers.insert("accept", http::HeaderValue::from_static("text/event-stream"));
            if let Some(Ok(value)) = ticket.map(|ticket| http::HeaderValue::from_str(&ticket.token)) {
                headers.insert("x-perch-turn-ticket", value);
            }
            client.post(&call_url).headers(headers).json(wrapper).send()
        };
        let count = |ticket: &Option<Ticket>| {
            if let Some(ticket) = ticket
                && let Some(stored) = TICKETS.lock().get_mut(&token)
                && stored.ticket_id == ticket.ticket_id
            {
                stored.calls += 1;
            }
        };
        count(&ticket);
        let transport = |error: reqwest::Error| Error::Transport(format!("perch: {error}"));
        let mut response = send(ticket.as_ref(), &wrapper).await.map_err(transport)?;
        // The ticket was rejected (expired or revoked server-side): mint a fresh one once.
        if matches!(response.status().as_u16(), 403 | 409) && ticket.is_some() {
            TICKETS.lock().remove(&token);
            ticket = ensure_ticket(&client, &app, &token).await?;
            if let Some(ticket) = &ticket {
                wrapper["runId"] = json!(ticket.run_id);
            }
            count(&ticket);
            response = send(ticket.as_ref(), &wrapper).await.map_err(transport)?;
        }
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            let text = response.text().await.unwrap_or_default();
            let mut message = if text.is_empty() { format!("HTTP {status}") } else { text.chars().take(300).collect() };
            if let Ok(reply) = serde_json::from_str::<Value>(&text) {
                if reply.get("errorCode").and_then(Value::as_str) == Some("promo_overflow_decision") {
                    message = PROMO_SPENT.into();
                } else if let Some(error) = reply.get("error").and_then(Value::as_str).filter(|error| !error.is_empty()) {
                    message = error.to_owned();
                }
            }
            return Err(failure(status, &format!("[perch] {message}"), "perch_error"));
        }

        let model = req.model.clone();
        let upstream: crate::ByteStream = Box::pin(response.bytes_stream().map(|part| part.map_err(|error| Error::Transport(error.to_string()))));
        let mut served = http::Response::new(reqwest::Body::wrap_stream(to_chat_stream(upstream, model)));
        served.headers_mut().insert("content-type", http::HeaderValue::from_static("text/event-stream"));
        // Perch always streams; a client that did not ask for a stream gets the folded document.
        let fold_for = (!req.stream).then_some(req.client_format);
        let own_tools = busbar_translator::shared::sanitize::own_schema_tools(&req.body);
        if fold_for.is_some() {
            req.stream = true;
            req.client_format = ClientFormat::Chat;
        }
        let answer = respond_prepared(req, ExecutorMode::OpenAi, reqwest::Response::from(served)).await?;
        match fold_for {
            Some(client_format) => {
                crate::providers::github::fold_chat_stream(answer, client_format, &own_tools).await
            }
            None => Ok(answer),
        }
    }
}
