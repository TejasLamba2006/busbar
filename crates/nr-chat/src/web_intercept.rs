//! Busbar's native web search and web fetch redirect (`webSearchFallback.js`,
//! `webSearchIntercept.js`, `webFetchIntercept.js`, `webSearchRouting.js`): for an upstream that
//! cannot run the client's server tool, it is offered as a plain function, the gateway runs the
//! call on its own `/v1/search` and `/v1/web/fetch`, and the reply carries the results.
//!
//! A tool is converted only while its fallback provider is set, so the default stays untouched.

use std::collections::HashSet;
use std::sync::LazyLock;

use nr_core::ClientFormat;
use nr_db::settings::SettingsData;
use nr_executor::{ExecBody, ExecResponse};
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::ChatState;

const SEARCH_TOOL: &str = "9router_web_search";
const FETCH_TOOL: &str = "9router_web_fetch";
const MAX_URL_LENGTH: usize = 250;
const CHARS_PER_TOKEN: u64 = 4;
const DEFAULT_MAX_CHARACTERS: u64 = 100_000;
const HARD_MAX_CHARACTERS: u64 = 400_000;

static URL_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)https?://[^\s<>"'`)\]}]+"#).expect("url regex"));

/// What one request had converted, and the rules its fetch calls must obey.
pub(crate) struct Plan {
    search: bool,
    fetch: Option<FetchPolicy>,
    search_provider: String,
    fetch_provider: String,
}

struct FetchPolicy {
    max_uses: Option<u64>,
    allowed: Vec<String>,
    blocked: Vec<String>,
    max_characters: u64,
    citations: bool,
    /// URLs the conversation already held: the only ones the model may fetch.
    prior: HashSet<String>,
}

fn is_server_tool(tool: &Value, kind: &str) -> bool {
    tool.get("function").is_none()
        && tool
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|name| name.starts_with(kind))
}

fn tool_name(tool: &Value) -> &str {
    tool.pointer("/function/name")
        .or_else(|| tool.get("name"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
}

/// `webSearchRouteModel`: the model a request carrying a native web search tool is sent to.
pub(crate) fn route_model<'a>(configured: &'a str, current: &str, body: &Value) -> Option<&'a str> {
    let configured = configured.trim();
    if configured.is_empty() || configured == current {
        return None;
    }
    body.get("tools")?
        .as_array()?
        .iter()
        .any(|tool| is_server_tool(tool, "web_search"))
        .then_some(configured)
}

/// Rewrites the native web tools of `body` into functions the gateway runs itself; `None` when
/// the upstream runs them (or nothing applies).
pub(crate) fn prepare(
    body: &mut Value,
    format: ClientFormat,
    provider: &str,
    settings: &SettingsData,
) -> Option<Plan> {
    let search_provider = settings.web_search_fallback_provider.trim();
    let fetch_provider = settings.web_fetch_fallback_provider.trim();
    if search_provider.is_empty() && fetch_provider.is_empty() {
        return None;
    }
    let claude = format == ClientFormat::Claude;
    if !claude && format != ClientFormat::Chat {
        return None;
    }
    // Anthropic runs its own server tools.
    if claude
        && (matches!(provider, "claude" | "anthropic")
            || provider.starts_with("anthropic-compatible-"))
    {
        return None;
    }
    let tools = body.get("tools")?.as_array()?;
    let reserved = |name: &str| tools.iter().any(|tool| tool_name(tool) == name);
    let search_tool = tools.iter().find(|tool| is_server_tool(tool, "web_search"));
    let search = !search_provider.is_empty()
        // DeepSeek's Claude endpoint runs the search itself.
        && !(claude && provider == "deepseek")
        && search_tool.is_some()
        && !tools.iter().any(|tool| {
            is_server_tool(tool, "web_search")
                && tool.get("external_web_access") == Some(&Value::Bool(false))
        })
        && !reserved(SEARCH_TOOL);
    let fetch_tool = tools.iter().find(|tool| is_server_tool(tool, "web_fetch"));
    let fetch = (claude && !fetch_provider.is_empty() && !reserved(FETCH_TOOL))
        .then_some(fetch_tool)
        .flatten()
        .map(|tool| fetch_policy(tool, body.get("messages")));
    if !search && fetch.is_none() {
        return None;
    }
    let mut injected = Vec::new();
    if fetch.is_some() {
        injected.push(json!({
            "name": FETCH_TOOL,
            "description": "Fetch the full content of a web page or PDF at a URL. Only URLs the user provided, or that appeared in earlier tool or search results, can be fetched.",
            "input_schema": {"type":"object","additionalProperties":false,
                "properties":{"url":{"type":"string","description":"The exact URL to fetch (http or https)."}},
                "required":["url"]},
        }));
    }
    if search {
        injected.push(search_function(search_tool.unwrap_or(&Value::Null), claude));
    }
    let object = body.as_object_mut()?;
    let choice = object.get("tool_choice");
    let chosen = choice
        .and_then(|choice| choice.get("type"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let forced = if search && chosen.starts_with("web_search") {
        Some(SEARCH_TOOL)
    } else if fetch.is_some()
        && (chosen.starts_with("web_fetch")
            || (chosen == "tool"
                && choice.and_then(|c| c.get("name")).and_then(Value::as_str) == Some("web_fetch")))
    {
        Some(FETCH_TOOL)
    } else {
        None
    };
    if let Some(name) = forced {
        let replacement = if claude {
            json!({"type":"tool","name":name})
        } else {
            json!({"type":"function","function":{"name":name}})
        };
        object.insert("tool_choice".into(), replacement);
    }
    if let Some(Value::Array(tools)) = object.get_mut("tools") {
        tools.retain(|tool| {
            !(search && is_server_tool(tool, "web_search")
                || fetch.is_some() && is_server_tool(tool, "web_fetch"))
        });
        tools.splice(0..0, injected);
    }
    // The reply is rewritten as a whole; a streaming client gets it re-framed afterwards.
    object.insert("stream".into(), Value::Bool(false));
    object.remove("stream_options");
    Some(Plan {
        search,
        fetch,
        search_provider: search_provider.to_owned(),
        fetch_provider: fetch_provider.to_owned(),
    })
}

fn search_function(tool: &Value, claude: bool) -> Value {
    let results = match tool
        .get("search_context_size")
        .and_then(Value::as_str)
        .map(|size| size.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("low") => 5,
        Some("high") => 10,
        _ => 8,
    };
    let description = format!(
        "Search the public web for recent, factual information and return cited results. Use this when the answer depends on current events, external documents, or fresh facts. If max_results is omitted, prefer about {results} results."
    );
    let parameters = json!({
        "type":"object","additionalProperties":false,
        "properties":{
            "query":{"type":"string","description":"The web search query to execute."},
            "search_type":{"type":"string","enum":["web","news"],"description":"Use 'news' for recent headlines or reporting; otherwise use 'web'."},
            "max_results":{"type":"integer","minimum":1,"maximum":20,"default":results,"description":"Maximum number of results to retrieve."},
            "country":{"type":"string","description":"Optional 2-letter country code for localization, e.g. US or BR."},
            "language":{"type":"string","description":"Optional language code such as en or pt-BR."},
            "time_range":{"type":"string","enum":["any","day","week","month","year"],"description":"Optional recency filter."},
            "filters":{"type":"object","additionalProperties":false,"properties":{
                "include_domains":{"type":"array","items":{"type":"string"},"description":"Optional list of domains to include."},
                "exclude_domains":{"type":"array","items":{"type":"string"},"description":"Optional list of domains to exclude."}}}
        },
        "required":["query"]
    });
    if claude {
        json!({"name":SEARCH_TOOL,"description":description,"input_schema":parameters})
    } else {
        json!({"type":"function","function":{"name":SEARCH_TOOL,"description":description,"parameters":parameters}})
    }
}

fn fetch_policy(tool: &Value, messages: Option<&Value>) -> FetchPolicy {
    let domains = |key: &str| -> Vec<String> {
        tool.get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|domain| domain.trim().to_ascii_lowercase())
            .filter(|domain| !domain.is_empty())
            .collect()
    };
    let positive = |key: &str| tool.get(key).and_then(Value::as_u64).filter(|n| *n > 0);
    let mut prior = HashSet::new();
    for message in messages.and_then(Value::as_array).into_iter().flatten() {
        let user = message.get("role").and_then(Value::as_str) == Some("user");
        match message.get("content") {
            Some(Value::String(text)) if user => collect_urls(text, &mut prior),
            Some(Value::Array(blocks)) => {
                for block in blocks {
                    // Assistant text is left out: the model must not mint its own URLs.
                    match block.get("type").and_then(Value::as_str) {
                        Some("text") if user => {
                            walk_urls(block.get("text"), &mut prior);
                        }
                        Some("tool_result") if user => walk_urls(block.get("content"), &mut prior),
                        Some("web_search_tool_result" | "web_fetch_tool_result") if !user => {
                            walk_urls(block.get("content"), &mut prior);
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    FetchPolicy {
        max_uses: positive("max_uses"),
        allowed: domains("allowed_domains"),
        blocked: domains("blocked_domains"),
        max_characters: positive("max_content_tokens")
            .map_or(DEFAULT_MAX_CHARACTERS, |tokens| tokens.saturating_mul(CHARS_PER_TOKEN))
            .min(HARD_MAX_CHARACTERS),
        citations: tool.pointer("/citations/enabled") == Some(&Value::Bool(true)),
        prior,
    }
}

fn normalize_url(raw: &str) -> Option<String> {
    let mut url = url::Url::parse(raw.trim_end_matches(['.', ',', ';', ':', '!', '?'])).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    url.set_fragment(None);
    Some(url.into())
}

fn collect_urls(text: &str, into: &mut HashSet<String>) {
    into.extend(URL_PATTERN.find_iter(text).filter_map(|m| normalize_url(m.as_str())));
}

fn walk_urls(value: Option<&Value>, into: &mut HashSet<String>) {
    match value {
        Some(Value::String(text)) => collect_urls(text, into),
        Some(Value::Array(items)) => items.iter().for_each(|item| walk_urls(Some(item), into)),
        Some(Value::Object(object)) => {
            object.values().for_each(|item| walk_urls(Some(item), into));
        }
        _ => {}
    }
}

struct Call {
    id: String,
    fetch: bool,
    args: Value,
}

/// The kind of a converted tool's call: Gemini names cannot start with a digit, so the model may
/// echo `_9router_...`.
fn call_kind(plan: &Plan, name: &str) -> Option<bool> {
    match name.strip_prefix('_').unwrap_or(name) {
        SEARCH_TOOL if plan.search => Some(false),
        FETCH_TOOL if plan.fetch.is_some() => Some(true),
        _ => None,
    }
}

fn handled_calls(plan: &Plan, reply: &Value, claude: bool) -> Vec<Call> {
    let text = |value: &Value, key: &str| {
        value.get(key).and_then(Value::as_str).unwrap_or_default().to_owned()
    };
    if claude {
        reply
            .get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("tool_use"))
            .filter_map(|block| {
                Some(Call {
                    fetch: call_kind(plan, block.get("name")?.as_str()?)?,
                    id: text(block, "id"),
                    args: block.get("input").cloned().unwrap_or_else(|| json!({})),
                })
            })
            .collect()
    } else {
        reply
            .pointer("/choices/0/message/tool_calls")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|call| {
                let function = call.get("function")?;
                Some(Call {
                    fetch: call_kind(plan, function.get("name")?.as_str()?)?,
                    id: text(call, "id"),
                    args: function
                        .get("arguments")
                        .and_then(Value::as_str)
                        .and_then(|raw| serde_json::from_str(raw).ok())
                        .unwrap_or_else(|| json!({})),
                })
            })
            .collect()
    }
}

/// Runs the gateway's own lane under the caller's key, so its model list and connections apply.
async fn run_tool(key_id: &str, endpoint: &'static str, payload: Value) -> Result<Value, String> {
    let tools = nr_executor::web_tools()
        .ok_or_else(|| "web tools are not configured on this gateway".to_owned())?;
    let output = crate::request_key::scope(key_id.to_owned(), tools.call(endpoint, payload)).await?;
    Ok(serde_json::from_str(&output).unwrap_or(Value::String(output)))
}

async fn run_search(state: &ChatState, plan: &Plan, key_id: &str, args: &Value) -> Value {
    let query = args.get("query").and_then(Value::as_str).unwrap_or_default().trim();
    if query.is_empty() {
        return json!({"success":false,"error":"Missing search query"});
    }
    // A provider is named bare; a combo or `provider/search` is already a model.
    let configured = plan.search_provider.as_str();
    let model = if configured.contains('/')
        || state.repo.get_combo_by_name(configured).ok().flatten().is_some()
    {
        configured.to_owned()
    } else {
        format!("{configured}/search")
    };
    let mut payload = Map::from_iter([("model".to_owned(), json!(model)), ("query".to_owned(), json!(query))]);
    for key in ["max_results", "search_type", "country", "language", "time_range"] {
        if let Some(value) = args.get(key).filter(|value| !value.is_null()) {
            payload.insert(key.to_owned(), value.clone());
        }
    }
    let listed = |key: &str| {
        args.pointer(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
    };
    // The search providers take exclusions as `-domain`.
    let domains: Vec<String> = listed("/filters/include_domains")
        .map(str::to_owned)
        .chain(listed("/filters/exclude_domains").map(|domain| format!("-{domain}")))
        .collect();
    if !domains.is_empty() {
        payload.insert("domain_filter".to_owned(), json!(domains));
    }
    match run_tool(key_id, "/v1/search", Value::Object(payload)).await {
        Ok(data) => json!({
            "success": true,
            "provider": data.get("provider"),
            "query": data.get("query").and_then(Value::as_str).unwrap_or(query),
            "results": data.get("results").and_then(Value::as_array).cloned().unwrap_or_default(),
            "answer": data.get("answer"),
        }),
        Err(error) => json!({"success":false,"error":error}),
    }
}

/// An Anthropic `error_code`, or `None` when the fetch may run.
fn refused_fetch(policy: &FetchPolicy, url: &str, uses: u64) -> Option<&'static str> {
    if url.is_empty() {
        return Some("invalid_tool_input");
    }
    if url.len() > MAX_URL_LENGTH {
        return Some("url_too_long");
    }
    if !policy.allowed.is_empty() && !policy.blocked.is_empty() {
        return Some("invalid_tool_input");
    }
    let Some(normalized) = normalize_url(url) else {
        return Some("invalid_tool_input");
    };
    if policy.max_uses.is_some_and(|max| uses >= max) {
        return Some("max_uses_exceeded");
    }
    if !policy.prior.contains(&normalized) {
        return Some("url_not_in_prior_context");
    }
    let host = url::Url::parse(&normalized)
        .ok()
        .and_then(|url| url.host_str().map(str::to_ascii_lowercase))
        .unwrap_or_default();
    let matches = |domain: &String| {
        let domain = domain.split('/').next().unwrap_or_default();
        host == domain || host.ends_with(&format!(".{domain}"))
    };
    if (!policy.allowed.is_empty() && !policy.allowed.iter().any(matches))
        || policy.blocked.iter().any(matches)
    {
        return Some("url_not_allowed");
    }
    None
}

fn fetch_error_code(error: &str) -> &'static str {
    let status = error
        .split_once("status ")
        .and_then(|(_, rest)| rest.split(':').next())
        .and_then(|status| status.parse::<u16>().ok());
    match status {
        Some(429) => "too_many_requests",
        Some(415 | 422) => "unsupported_content_type",
        Some(401 | 403) => "url_not_allowed",
        Some(502..=504) => "unavailable",
        Some(_) => "url_not_accessible",
        // The SSRF guard refuses before any request leaves.
        None if error.starts_with("web fetch:") => "url_not_allowed",
        None => "url_not_accessible",
    }
}

/// `{success, url, title, text}` or `{success:false, error_code, error}`.
async fn run_fetch(plan: &Plan, policy: &FetchPolicy, key_id: &str, url: &str) -> Value {
    let payload = json!({"model":plan.fetch_provider,"url":url,"format":"markdown","max_characters":policy.max_characters});
    let data = match run_tool(key_id, "/v1/web/fetch", payload).await {
        Ok(data) => data,
        Err(error) => {
            return json!({"success":false,"error_code":fetch_error_code(&error),"error":error});
        }
    };
    // Each fetch provider answers in its own shape; a plain text body is the page itself.
    let text = data.as_str().or_else(|| {
        ["/content/text", "/data/content", "/results/0/raw_content", "/results/0/content", "/content"]
            .iter()
            .find_map(|path| data.pointer(path).and_then(Value::as_str))
    });
    let Some(text) = text.filter(|text| !text.is_empty()) else {
        return json!({"success":false,"error_code":"unsupported_content_type","error":"No extractable content"});
    };
    let text: String = text.chars().take(policy.max_characters as usize).collect();
    let title = data.get("title").or_else(|| data.pointer("/data/title"));
    json!({"success":true,"url":url,"title":title,"content":text})
}

fn server_blocks(plan: &Plan, call: &Call, outcome: &Value) -> [Value; 3] {
    let id = format!(
        "srvtoolu_{}",
        call.id
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect::<String>()
    );
    let ok = outcome["success"] == true;
    let (name, tool, kind, content) = if call.fetch {
        let content = if ok {
            json!({
                "type":"web_fetch_result","url":outcome["url"],
                "content":{"type":"document",
                    "source":{"type":"text","media_type":"text/plain","data":outcome["content"]},
                    "title":outcome["title"],
                    "citations":{"enabled":plan.fetch.as_ref().is_some_and(|policy| policy.citations)}},
                "retrieved_at":chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            })
        } else {
            json!({"type":"web_fetch_tool_result_error","error_code":outcome["error_code"]})
        };
        ("web_fetch", FETCH_TOOL, "web_fetch_tool_result", content)
    } else {
        let content = if ok {
            outcome["results"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|result| json!({"type":"web_search_result","title":result["title"],"url":result["url"]}))
                .collect()
        } else {
            json!({"error_code":"9router_search_error","error_message":outcome["error"]})
        };
        ("web_search", SEARCH_TOOL, "web_search_tool_result", content)
    };
    [
        json!({"type":"server_tool_use","id":id,"name":name,"input":call.args}),
        json!({"type":kind,"tool_use_id":id,"content":content}),
        // The text carries the result to upstreams that drop server blocks in translation.
        json!({"type":"text","text":format!("[Skill result: {tool}]\n{outcome}")}),
    ]
}

/// The handled `tool_use` blocks become server blocks, all of them ahead of any client call.
fn rewrite_claude(plan: &Plan, reply: &mut Value, calls: &[Call], outcomes: &[Value]) {
    let blocks = std::mem::take(reply["content"].as_array_mut().expect("calls came from content"));
    let mut pending: Vec<Option<[Value; 3]>> = calls
        .iter()
        .zip(outcomes)
        .map(|(call, outcome)| Some(server_blocks(plan, call, outcome)))
        .collect();
    let mut content = Vec::new();
    for block in blocks {
        if block["type"] == "tool_use" {
            if let Some(index) = calls.iter().position(|call| block["id"] == call.id.as_str()) {
                content.extend(pending[index].take().into_iter().flatten());
                continue;
            }
            for slot in &mut pending {
                content.extend(slot.take().into_iter().flatten());
            }
        }
        content.push(block);
    }
    content.extend(pending.into_iter().flatten().flatten());
    if !content.iter().any(|block| block["type"] == "tool_use") {
        reply["stop_reason"] = json!("end_turn");
        reply["stop_sequence"] = Value::Null;
    }
    reply["content"] = Value::Array(content);
    let fetches = calls.iter().filter(|call| call.fetch).count() as u64;
    let searches = calls.len() as u64 - fetches;
    for (key, count) in [("web_search_requests", searches), ("web_fetch_requests", fetches)] {
        if count > 0 {
            let used = reply["usage"]["server_tool_use"][key].as_u64().unwrap_or(0);
            reply["usage"]["server_tool_use"][key] = json!(used + count);
        }
    }
}

/// Runs the calls the model made to the converted tools and puts their results in the reply.
pub(crate) async fn finish(
    state: &ChatState,
    plan: &Plan,
    format: ClientFormat,
    key_id: &str,
    response: &mut ExecResponse,
) {
    let ExecBody::Buffered(body) = &response.body else {
        return;
    };
    let Ok(mut reply) = serde_json::from_slice::<Value>(body) else {
        return;
    };
    let claude = format == ClientFormat::Claude;
    let calls = handled_calls(plan, &reply, claude);
    if calls.is_empty() {
        return;
    }
    let mut outcomes = Vec::with_capacity(calls.len());
    let mut uses = 0;
    for call in &calls {
        let outcome = match &plan.fetch {
            Some(policy) if call.fetch => {
                let url = call.args.get("url").and_then(Value::as_str).unwrap_or_default().trim();
                let refused = refused_fetch(policy, url, uses);
                if !matches!(refused, Some("max_uses_exceeded" | "invalid_tool_input")) {
                    uses += 1;
                }
                match refused {
                    Some(code) => json!({"success":false,"error_code":code}),
                    None => run_fetch(plan, policy, key_id, url).await,
                }
            }
            _ => run_search(state, plan, key_id, &call.args).await,
        };
        outcomes.push(outcome);
    }
    if claude {
        rewrite_claude(plan, &mut reply, &calls, &outcomes);
    } else {
        reply["tool_results"] = calls
            .iter()
            .zip(&outcomes)
            .map(|(call, outcome)| json!({"tool_call_id":call.id,"output":outcome.to_string()}))
            .collect();
    }
    response.body = ExecBody::Buffered(reply.to_string().into_bytes().into());
    response.headers.remove(http::header::CONTENT_LENGTH);
}

fn event(out: &mut String, name: &str, data: Value) {
    out.push_str(&format!("event: {name}\ndata: {data}\n\n"));
}

/// A finished Claude message as the event stream a streaming client expects.
fn claude_sse(mut message: Value) -> String {
    let mut out = String::new();
    let content = message["content"].take();
    let usage = message["usage"].clone();
    let stop_reason = message["stop_reason"].take();
    let stop_sequence = message["stop_sequence"].take();
    message["content"] = json!([]);
    event(&mut out, "message_start", json!({"type":"message_start","message":message}));
    let blocks = match content {
        Value::Array(blocks) => blocks,
        _ => Vec::new(),
    };
    for (index, mut block) in blocks.into_iter().enumerate() {
        let deltas = match block["type"].as_str() {
            Some("text") => {
                let text = std::mem::replace(&mut block["text"], json!(""));
                vec![json!({"type":"text_delta","text":text})]
            }
            Some("thinking") => {
                let thinking = std::mem::replace(&mut block["thinking"], json!(""));
                let mut deltas = vec![json!({"type":"thinking_delta","thinking":thinking})];
                if block["signature"].is_string() {
                    let signature = std::mem::replace(&mut block["signature"], json!(""));
                    deltas.push(json!({"type":"signature_delta","signature":signature}));
                }
                deltas
            }
            Some("tool_use" | "server_tool_use") => {
                let input = std::mem::replace(&mut block["input"], json!({}));
                vec![json!({"type":"input_json_delta","partial_json":input.to_string()})]
            }
            _ => Vec::new(),
        };
        event(&mut out, "content_block_start", json!({"type":"content_block_start","index":index,"content_block":block}));
        for delta in deltas {
            event(&mut out, "content_block_delta", json!({"type":"content_block_delta","index":index,"delta":delta}));
        }
        event(&mut out, "content_block_stop", json!({"type":"content_block_stop","index":index}));
    }
    event(&mut out, "message_delta", json!({"type":"message_delta","delta":{"stop_reason":stop_reason,"stop_sequence":stop_sequence},"usage":usage}));
    event(&mut out, "message_stop", json!({"type":"message_stop"}));
    out
}

/// A finished chat completion as the chunks a streaming client expects.
fn chat_sse(completion: Value) -> String {
    let message = &completion["choices"][0]["message"];
    let mut delta = Map::from_iter([("role".to_owned(), json!("assistant"))]);
    for key in ["content", "reasoning_content"] {
        if let Some(text) = message[key].as_str() {
            delta.insert(key.to_owned(), json!(text));
        }
    }
    if let Some(calls) = message["tool_calls"].as_array() {
        let calls: Vec<Value> = calls
            .iter()
            .enumerate()
            .map(|(index, call)| {
                let mut call = call.clone();
                call["index"] = json!(index);
                call
            })
            .collect();
        delta.insert("tool_calls".to_owned(), Value::Array(calls));
    }
    let chunk = |delta: Value, finish: &Value| {
        json!({"id":completion["id"],"object":"chat.completion.chunk","created":completion["created"],
            "model":completion["model"],"choices":[{"index":0,"delta":delta,"finish_reason":finish}]})
    };
    let first = chunk(Value::Object(delta), &Value::Null);
    let mut last = chunk(json!({}), &completion["choices"][0]["finish_reason"]);
    for key in ["usage", "tool_results"] {
        if !completion[key].is_null() {
            last[key] = completion[key].clone();
        }
    }
    format!("data: {first}\n\ndata: {last}\n\ndata: [DONE]\n\n")
}

/// Turns the buffered reply back into a stream for a client that asked for one.
pub(crate) fn restream(response: &mut ExecResponse, format: ClientFormat) {
    let ExecBody::Buffered(body) = &response.body else {
        return;
    };
    let Ok(reply) = serde_json::from_slice::<Value>(body) else {
        return;
    };
    let sse = if format == ClientFormat::Claude {
        claude_sse(reply)
    } else {
        chat_sse(reply)
    };
    response.body = ExecBody::Stream(Box::pin(futures::stream::once(futures::future::ready(Ok(
        bytes::Bytes::from(sse),
    )))));
    response.headers.remove(http::header::CONTENT_LENGTH);
    response.headers.insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static("text/event-stream"),
    );
}
