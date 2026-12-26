//! Hosted web tools on the keyless OpenCode lanes (Go `opencode_hosted_web.go`).
//!
//! A client that declares a server-side tool (`{"type":"web_search"}` is the common one) cannot
//! have it forwarded: the provider runs the search itself and its Chat adapter then fails the
//! turn mid-stream. The declaration is replaced by a function of the same purpose; when the
//! model calls it the gateway executes the call through its own search/fetch lane and feeds the
//! result back. The turn is buffered until the model either answers or calls the tool, because a
//! tool call cannot be retracted once its preamble has been streamed.

use std::{
    collections::HashSet,
    sync::{Arc, LazyLock, RwLock},
};

use async_trait::async_trait;
use bytes::Bytes;
use serde_json::{Value, json};

use super::{
    codebuddy::sse_to_openai_json,
    opencode_lane::{
        LaneCtx, LaneError, LaneResponse, UPSTREAM_ERR_LIMIT, UpstreamError, await_first_event,
        read_capped,
    },
};

pub(crate) const SEARCH_NAME: &str = "web_search";
pub(crate) const FETCH_NAME: &str = "web_fetch";
/// How many tool executions one turn may run: a second round lets the model search, then fetch
/// a promising result; a third only replays a loop the caller never asked to pay for.
pub(crate) const MAX_ROUNDS: usize = 2;
/// Closes the results message. The lane's chat adapter drops the body of a tool message, so the
/// results travel as ordinary user text and the model has to be told they are data.
pub(crate) const RESULTS_INSTRUCTION: &str =
    "Answer the user's request using the results above, citing source URLs. Do not call any tool.";
const SEARCH_RESULT_LIMIT: usize = 8000;
const FETCH_RESULT_LIMIT: usize = 12000;
const MAX_ROUND_BODY: usize = 10 * 1024 * 1024;

/// The gateway's own search and fetch lanes (Go `Request.WebSearch` / `WebFetch`).
#[async_trait]
pub trait WebTools: Send + Sync {
    async fn search(&self, query: &str) -> Result<String, String>;
    async fn fetch(&self, url: &str) -> Result<String, String>;
    /// `/v1/search` or `/v1/web/fetch` with the caller's own payload and model.
    async fn call(&self, _endpoint: &'static str, _payload: Value) -> Result<String, String> {
        Err("web tools are not configured on this gateway".into())
    }
}

static WEB_TOOLS: LazyLock<RwLock<Option<Arc<dyn WebTools>>>> = LazyLock::new(|| RwLock::new(None));

/// Installs the gateway's web lanes for the hosted-web loop. Without them a hosted web call is
/// answered to the model as a tool failure ("web search is not configured on this gateway").
pub fn set_web_tools(tools: Option<Arc<dyn WebTools>>) {
    *WEB_TOOLS.write().expect("web tools lock poisoned") = tools;
}

/// The installed lanes, for the chat layer's own interception.
pub fn web_tools() -> Option<Arc<dyn WebTools>> {
    WEB_TOOLS.read().expect("web tools lock poisoned").clone()
}

/// Which hosted tools the client asked for, so the synthesized functions and their executions
/// stay scoped to that request.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct HostedWebPlan {
    pub search: bool,
    pub fetch: bool,
    /// This request's own v2 shaping injected the genuine websearch/webfetch declarations the
    /// caller never declared. A builtin the caller declared itself is never intercepted.
    pub builtin_search: bool,
    pub builtin_fetch: bool,
}

const SEARCH_TYPES: [&str; 4] = [
    "web_search",
    "web_search_preview",
    "web_search_2025_08_26",
    "web_search_preview_2025_03_11",
];
const FETCH_TYPES: [&str; 2] = ["web_fetch", "web_fetch_preview"];

fn hosted_web_function(name: &str, description: &str, arg: &str, arg_description: &str) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": name,
            "description": description,
            "parameters": {
                "type": "object",
                "properties": {arg: {"type": "string", "description": arg_description}},
                "required": [arg],
                "additionalProperties": false,
            },
        },
    })
}

/// Go `prepareHostedWebTools`: rewrites the client's hosted web declarations into
/// gateway-executed functions. A body with none is returned untouched.
pub(crate) fn prepare_hosted_web_tools(body: &[u8]) -> (Vec<u8>, Option<HostedWebPlan>) {
    let Ok(mut request) = serde_json::from_slice::<Value>(body) else {
        return (body.to_vec(), None);
    };
    let Some(tools) = request
        .get("tools")
        .and_then(Value::as_array)
        .filter(|tools| !tools.is_empty())
    else {
        return (body.to_vec(), None);
    };
    let mut plan = HostedWebPlan::default();
    let mut kept = Vec::with_capacity(tools.len() + 2);
    for tool in tools {
        match tool.get("type").and_then(Value::as_str).map(str::trim) {
            Some(kind) if SEARCH_TYPES.contains(&kind) => plan.search = true,
            Some(kind) if FETCH_TYPES.contains(&kind) => plan.fetch = true,
            _ => kept.push(tool.clone()),
        }
    }
    if !plan.search && !plan.fetch {
        return (body.to_vec(), None);
    }
    if plan.search {
        kept.push(hosted_web_function(
            SEARCH_NAME,
            "Search the web. Call this with a short query whenever the answer needs current or external facts; it returns ranked results with titles, URLs and snippets.",
            "query",
            "Search query",
        ));
    }
    if plan.fetch {
        kept.push(hosted_web_function(
            FETCH_NAME,
            "Fetch a web page and return its readable text. Use it on a URL from a search result when the snippet is not enough.",
            "url",
            "HTTP or HTTPS URL to fetch",
        ));
    }
    request["tools"] = Value::Array(kept);
    match serde_json::to_vec(&request) {
        Ok(rewritten) => (rewritten, Some(plan)),
        Err(_) => (body.to_vec(), None),
    }
}

/// One function call the model made against the synthesized tools.
#[derive(Clone, Debug)]
pub(crate) struct HostedWebCall {
    #[allow(dead_code)]
    pub id: String,
    pub name: String,
    pub arg: String,
}

/// Go `hostedWebKind`: the lane a call name needs. The lane's own shaping also advertises a
/// builtin `websearch`; a call to it means the same work, so both spellings run here.
pub(crate) fn hosted_web_kind(name: &str) -> &'static str {
    match name {
        SEARCH_NAME | "websearch" => "search",
        FETCH_NAME | "webfetch" => "fetch",
        _ => "",
    }
}

/// Go `(*hostedWebPlan).allows`: whether a call name is executed by this gateway turn rather
/// than left for the client.
pub(crate) fn allows(plan: Option<&HostedWebPlan>, name: &str) -> bool {
    let Some(plan) = plan else { return false };
    match hosted_web_kind(name) {
        "search" => plan.search || plan.builtin_search,
        "fetch" => plan.fetch || plan.builtin_fetch,
        _ => false,
    }
}

/// Go `injectedWebPlan`: folds the names this request's shaping itself injected into a hosted
/// plan. With neither hosted declarations nor injected builtins the turn stays single-shot.
pub(crate) fn injected_web_plan(
    hosted: Option<HostedWebPlan>,
    injected: &HashSet<String>,
) -> Option<HostedWebPlan> {
    if hosted.is_none() && injected.is_empty() {
        return None;
    }
    let hosted = hosted.unwrap_or_default();
    Some(HostedWebPlan {
        builtin_search: injected.contains("websearch"),
        builtin_fetch: injected.contains("webfetch"),
        ..hosted
    })
}

pub(crate) fn hosted_web_argument(arguments: &str, name: &str) -> String {
    let key = if hosted_web_kind(name) == "fetch" {
        "url"
    } else {
        "query"
    };
    serde_json::from_str::<Value>(arguments)
        .ok()
        .and_then(|args| {
            args.get(key)
                .and_then(Value::as_str)
                .map(|value| value.trim().to_owned())
        })
        .unwrap_or_default()
}

/// Go `hostedWebCallsFromMessage`: the assistant message's gateway-executed web calls. A name
/// the caller declared is never intercepted.
pub(crate) fn hosted_web_calls_from_message(
    message: &Value,
    plan: Option<&HostedWebPlan>,
) -> Vec<HostedWebCall> {
    let Some(raw_calls) = message.get("tool_calls").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut calls = Vec::with_capacity(raw_calls.len());
    for raw in raw_calls {
        let name = raw
            .pointer("/function/name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !allows(plan, name) {
            continue;
        }
        let id = match raw
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        {
            Some(id) => id.to_owned(),
            None => format!("call_web_{}", calls.len() + 1),
        };
        let arguments = raw
            .pointer("/function/arguments")
            .and_then(Value::as_str)
            .unwrap_or_default();
        calls.push(HostedWebCall {
            id,
            name: name.to_owned(),
            arg: hosted_web_argument(arguments, name),
        });
    }
    calls
}

fn truncate_result(text: String, limit: usize) -> String {
    if text.len() <= limit {
        return text;
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n… (truncated)", &text[..end])
}

/// Go `executeHostedWebCalls`: a failure is returned to the model as text, not as a dead turn.
pub(crate) async fn execute_hosted_web_calls(
    web: Option<&dyn WebTools>,
    calls: &[HostedWebCall],
) -> Vec<String> {
    let mut results = Vec::with_capacity(calls.len());
    for call in calls {
        let outcome = match hosted_web_kind(&call.name) {
            "search" => match web {
                None => Err("web search is not configured on this gateway".to_owned()),
                Some(_) if call.arg.is_empty() => Err("the search query was empty".to_owned()),
                Some(web) => web
                    .search(&call.arg)
                    .await
                    .map(|out| truncate_result(out, SEARCH_RESULT_LIMIT)),
            },
            "fetch" => match web {
                None => Err("web fetch is not configured on this gateway".to_owned()),
                Some(_) if call.arg.is_empty() => Err("the URL was empty".to_owned()),
                Some(web) => web
                    .fetch(&call.arg)
                    .await
                    .map(|out| truncate_result(out, FETCH_RESULT_LIMIT)),
            },
            _ => Ok(String::new()),
        };
        results.push(outcome.unwrap_or_else(|error| format!("Tool failed: {error}")));
    }
    results
}

/// The text of the results turn: the lane's adapter discards the body of a `tool` message, so
/// results travel as an ordinary user turn.
pub(crate) fn results_text(calls: &[HostedWebCall], results: &[String]) -> String {
    let mut out = String::from("Web results gathered for the user's request:");
    for (call, result) in calls.iter().zip(results) {
        let label = if hosted_web_kind(&call.name) == "fetch" {
            "Page"
        } else {
            "Search"
        };
        out.push_str(&format!("\n\n{label} {:?}:\n{result}", call.arg));
    }
    out.push_str("\n\n");
    out.push_str(RESULTS_INSTRUCTION);
    out
}

/// Go `appendHostedWebResults`.
pub(crate) fn append_hosted_web_results(
    body: &[u8],
    calls: &[HostedWebCall],
    results: &[String],
) -> Result<Vec<u8>, serde_json::Error> {
    let mut request: Value = serde_json::from_slice(body)?;
    let mut messages = request
        .get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    messages.push(json!({"role": "user", "content": results_text(calls, results)}));
    request["messages"] = Value::Array(messages);
    serde_json::to_vec(&request)
}

/// What the lane's ordinary tail serves: the streamed bytes or the aggregated JSON.
#[derive(Debug)]
pub(crate) enum Served {
    Sse(Vec<u8>),
    Json(Vec<u8>),
}

/// The request facts the loop reads (Go `*Request`: `IsStream`, `WebSearch`, `WebFetch`).
pub(crate) struct HostedReq<'a> {
    pub stream: bool,
    pub web: Option<&'a dyn WebTools>,
}

pub(crate) fn first_chat_message(body: &Value) -> Value {
    body.pointer("/choices/0/message")
        .cloned()
        .unwrap_or_else(|| json!({}))
}

/// Go `stripHostedWebCalls`: removes the gateway-executed tool calls from a final answer the
/// loop will not execute, keeping the text the model wrote and any call the caller owns.
pub(crate) fn strip_hosted_web_calls(body: &Value, plan: Option<&HostedWebPlan>) -> Value {
    let mut envelope = body.clone();
    for choice in envelope
        .get_mut("choices")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        let Some(calls) = choice
            .pointer("/message/tool_calls")
            .and_then(Value::as_array)
            .filter(|calls| !calls.is_empty())
        else {
            continue;
        };
        let kept = calls
            .iter()
            .filter(|call| {
                !allows(
                    plan,
                    call.pointer("/function/name")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                )
            })
            .cloned()
            .collect::<Vec<_>>();
        if kept.is_empty() {
            if let Some(message) = choice.get_mut("message").and_then(Value::as_object_mut) {
                message.remove("tool_calls");
            }
            if choice["finish_reason"] == "tool_calls" {
                choice["finish_reason"] = json!("stop");
            }
        } else {
            choice["message"]["tool_calls"] = Value::Array(kept);
        }
    }
    envelope
}

/// Go `openAIJSONToSSE`: the minimum SSE a client expects, used only when the loop had to
/// replace a final answer.
pub(crate) fn openai_json_to_sse(completion: &Value) -> Vec<u8> {
    let content = first_chat_message(completion)["content"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let chunk = |delta: Value, finish: Value| {
        let envelope = json!({
            "id": completion["id"], "object": "chat.completion.chunk", "created": completion["created"],
            "model": completion["model"],
            "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
        });
        format!("data: {envelope}\n\n")
    };
    let mut out = chunk(json!({"role": "assistant"}), Value::Null);
    if !content.is_empty() {
        out.push_str(&chunk(json!({"content": content}), Value::Null));
    }
    out.push_str(&chunk(json!({}), json!("stop")));
    out.push_str("data: [DONE]\n\n");
    out.into_bytes()
}

/// Go `serveHostedWeb`.
pub(crate) fn serve_hosted_web(
    req: &HostedReq<'_>,
    raw: Option<Vec<u8>>,
    aggregated: Option<Value>,
) -> Served {
    if req.stream {
        let bytes = match (raw, &aggregated) {
            (Some(raw), _) => raw,
            (None, Some(aggregated)) => openai_json_to_sse(aggregated),
            (None, None) => Vec::new(),
        };
        return Served::Sse(bytes);
    }
    let value = match (aggregated, &raw) {
        (Some(aggregated), _) => serde_json::to_vec(&aggregated).unwrap_or_default(),
        (None, Some(raw)) => match sse_to_openai_json(raw) {
            Some(folded) => serde_json::to_vec(&folded).unwrap_or_default(),
            None => raw.clone(),
        },
        (None, None) => Vec::new(),
    };
    Served::Json(value)
}

/// Go `forwardHostedWebTurn`: runs the buffered first round and, when the model asked for web
/// data, one or two executed rounds before the final answer is served. `send` is the lane's own
/// transport (rotation, relay, retry), so every round is as resilient as an ordinary request.
pub(crate) async fn forward_hosted_web_turn<S, SF>(
    ctx: &LaneCtx,
    req: &HostedReq<'_>,
    send: &S,
    body: &[u8],
    plan: &HostedWebPlan,
) -> Result<Served, LaneError>
where
    S: Fn(Vec<u8>) -> SF,
    SF: Future<Output = Result<LaneResponse, LaneError>>,
{
    let mut current = body.to_vec();
    for round in 0.. {
        let mut response = send(current.clone()).await?;
        if response.status != 200 {
            let error = read_capped(&mut response.body, UPSTREAM_ERR_LIMIT).await;
            return Err(LaneError::Upstream(UpstreamError {
                status: response.status,
                body: Bytes::from(error),
                headers: response.headers,
                local: false,
            }));
        }
        // The free gate can refuse inside a 200 frame; the buffered loop surfaces that refusal
        // with its real status instead of serving the error frame as a successful answer.
        let mut gated = await_first_event(
            ctx,
            &response.headers,
            response.body,
            std::time::Duration::ZERO,
        )
        .await?;
        let raw = read_capped(&mut gated, MAX_ROUND_BODY).await;
        let Some(aggregated) = sse_to_openai_json(&raw) else {
            return Ok(serve_hosted_web(req, Some(raw), None));
        };
        let message = first_chat_message(&aggregated);
        let calls = hosted_web_calls_from_message(&message, Some(plan));
        let all_calls = message
            .get("tool_calls")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        // A mixed answer (web call plus a call the client owns) is passed through whole:
        // executing only the web half would leave a tool_call no tool message answers.
        if all_calls != calls.len() || calls.is_empty() {
            return Ok(serve_hosted_web(req, Some(raw), Some(aggregated)));
        }
        if round >= MAX_ROUNDS {
            // The closing round asked for another tool after the nudge; its call cannot be shown
            // to the client, so strip it rather than end the turn with an empty answer.
            return Ok(serve_hosted_web(
                req,
                None,
                Some(strip_hosted_web_calls(&aggregated, Some(plan))),
            ));
        }
        let results = execute_hosted_web_calls(req.web, &calls).await;
        match append_hosted_web_results(&current, &calls, &results) {
            Ok(next) => current = next,
            // The exchange cannot be continued; the model's own answer is still the best response.
            Err(_) => return Ok(serve_hosted_web(req, Some(raw), Some(aggregated))),
        }
    }
    unreachable!("the round loop only exits by return")
}
