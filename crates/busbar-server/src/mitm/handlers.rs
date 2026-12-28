//! Per-tool request rewriting for intercepted traffic (Go `internal/mitm/handlers`).
//! Each handler rewrites the tool's payload and forwards it to the local router.

use std::time::Duration;

use serde_json::{Map, Value, json};

pub const ANTIGRAVITY_IDE_VERSION: &str = "2.33.0";
const UA_BARE_PREFIX: &str = "antigravity/";
const UA_HUB_PREFIX: &str = "antigravity/hub/";

/// Where intercepted requests are forwarded and with which client.
#[derive(Clone)]
pub struct Router {
    pub proxy_base: String,
    pub client: reqwest::Client,
}

impl Router {
    pub fn new(proxy_base: impl Into<String>) -> Router {
        Router {
            proxy_base: proxy_base.into(),
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(300))
                .build()
                .unwrap_or_default(),
        }
    }

    /// The local gateway on its configured port.
    pub fn local() -> Router {
        let port = busbar_core::config::Config::from_env().port;
        Router::new(format!("http://localhost:{port}"))
    }
}

/// What the intercepted client receives.
pub struct Reply {
    pub status: u16,
    pub content_type: String,
    pub body: reqwest::Body,
}

impl Reply {
    fn error(status: u16, message: &str) -> Reply {
        let body = json!({"error": {"message": message, "type": "mitm_error", "code": status}});
        Reply {
            status,
            content_type: "application/json".into(),
            body: reqwest::Body::from(body.to_string()),
        }
    }
}

/// The inbound request as the handlers need it.
pub struct Inbound<'a> {
    pub url: &'a str,
    pub headers: &'a http::HeaderMap,
    pub body: &'a [u8],
}

impl Inbound<'_> {
    fn header(&self, name: &str) -> String {
        self.headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned()
    }
}

/// The handler for a hostname (port suffix and case ignored), if intercepted.
pub fn handler_for(host: &str) -> Option<Tool> {
    let host = host.strip_suffix(":443").unwrap_or(host).to_lowercase();
    Some(match host.as_str() {
        "cloudcode-pa.googleapis.com" | "daily-cloudcode-pa.googleapis.com" => Tool::Antigravity,
        "chatgpt.com" | "api.chatgpt.com" => Tool::Codex,
        "api.githubcopilot.com" => Tool::Copilot,
        "api.cursor.com" | "api2.cursor.com" => Tool::Cursor,
        "runtime.us-east-1.kiro.dev" => Tool::Kiro,
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Tool {
    Antigravity,
    Codex,
    Copilot,
    Cursor,
    Kiro,
}

impl Tool {
    pub async fn handle(self, router: &Router, request: &Inbound<'_>) -> Reply {
        match self {
            Tool::Antigravity => handle_antigravity(router, request).await,
            Tool::Codex => handle_codex(router, request).await,
            Tool::Kiro => handle_kiro(router, request).await,
            Tool::Copilot => {
                handle_prefixed(
                    router,
                    request,
                    "Copilot",
                    "/v1/chat/completions",
                    "github/",
                )
                .await
            }
            Tool::Cursor => {
                handle_prefixed(router, request, "Cursor", "/v1/chat/completions", "cursor/").await
            }
        }
    }
}

/// Forwards `body` to the router and returns its response; transport failure is a 502.
async fn fetch_router(
    router: &Router,
    body: Vec<u8>,
    endpoint: &str,
    headers: &[(&str, String)],
) -> Result<reqwest::Response, String> {
    let mut request = router
        .client
        .post(format!("{}{endpoint}", router.proxy_base))
        .header("Content-Type", "application/json")
        .body(body);
    for (name, value) in headers {
        if !value.is_empty() {
            request = request.header(*name, value);
        }
    }
    request.send().await.map_err(|e| e.to_string())
}

fn pipe(upstream: reqwest::Response, force_sse: bool) -> Reply {
    let status = upstream.status().as_u16();
    let is_sse = force_sse
        || upstream
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v == "text/event-stream");
    Reply {
        status,
        content_type: if is_sse {
            "text/event-stream"
        } else {
            "application/json"
        }
        .into(),
        body: reqwest::Body::wrap_stream(upstream.bytes_stream()),
    }
}

fn parse_object(request: &Inbound<'_>, what: &str) -> Result<Map<String, Value>, Reply> {
    match serde_json::from_slice::<Value>(request.body) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err(Reply::error(400, &format!("invalid {what} request body"))),
    }
}

fn forward_headers(request: &Inbound<'_>) -> Vec<(&'static str, String)> {
    vec![
        ("Authorization", request.header("authorization")),
        ("User-Agent", request.header("user-agent")),
    ]
}

/// Copilot/Cursor: namespace the model and forward to chat completions.
async fn handle_prefixed(
    router: &Router,
    request: &Inbound<'_>,
    what: &str,
    endpoint: &str,
    prefix: &str,
) -> Reply {
    let mut body = match parse_object(request, what) {
        Ok(b) => b,
        Err(e) => return e,
    };
    if let Some(model) = body
        .get("model")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty() && !m.contains('/'))
    {
        let prefixed = format!("{prefix}{model}");
        body.insert("model".into(), json!(prefixed));
    }
    match fetch_router(
        router,
        Value::Object(body).to_string().into_bytes(),
        endpoint,
        &forward_headers(request),
    )
    .await
    {
        Ok(up) => pipe(up, false),
        Err(e) => Reply::error(502, &e),
    }
}

// ---- Antigravity ---------------------------------------------------------

fn trailing_suffix<'a>(user_agent: &'a str, prefix: &str) -> &'a str {
    let rest = &user_agent[prefix.len()..];
    rest.find(' ').map_or("", |i| &rest[i..])
}

/// Replaces the version component of an Antigravity User-Agent, keeping the `hub/`
/// prefix and any platform suffix.
pub fn rewrite_antigravity_user_agent(user_agent: &str, version: &str) -> String {
    if user_agent.is_empty() {
        return String::new();
    }
    for prefix in [UA_HUB_PREFIX, UA_BARE_PREFIX] {
        if user_agent.starts_with(prefix) {
            return format!("{prefix}{version}{}", trailing_suffix(user_agent, prefix));
        }
    }
    user_agent.to_owned()
}

async fn handle_antigravity(router: &Router, request: &Inbound<'_>) -> Reply {
    let is_generation =
        request.url.contains(":generateContent") || request.url.contains(":streamGenerateContent");
    let mut body = match parse_object(request, "Antigravity") {
        Ok(b) => b,
        Err(e) => return e,
    };
    let mut user_agent = request.header("user-agent");
    // The IDE version is overridden only for generation endpoints, so catalog
    // requests keep the client's own identity.
    if is_generation {
        user_agent = if user_agent.is_empty() {
            format!("antigravity/{ANTIGRAVITY_IDE_VERSION}")
        } else {
            rewrite_antigravity_user_agent(&user_agent, ANTIGRAVITY_IDE_VERSION)
        };
        if let Some(Value::Object(meta)) = body.get_mut("metadata") {
            meta.insert("ideVersion".into(), json!(ANTIGRAVITY_IDE_VERSION));
        } else if let Some(Value::Object(inner)) = body.get_mut("request")
            && let Some(Value::Object(meta)) = inner.get_mut("metadata")
        {
            meta.insert("ideVersion".into(), json!(ANTIGRAVITY_IDE_VERSION));
        }
    }
    if let Some(model) = body
        .get("model")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
    {
        let prefixed = format!("antigravity/{model}");
        body.insert("model".into(), json!(prefixed));
    }
    body.insert("userAgent".into(), json!("antigravity"));
    let has_alt = request.url.split_once('?').is_some_and(|(_, q)| {
        q.split('&').any(|kv| {
            kv.split_once('=')
                .is_some_and(|(k, v)| k == "alt" && !v.is_empty())
        })
    });
    let is_stream = has_alt || is_generation;
    let headers = [
        ("Authorization", request.header("authorization")),
        ("User-Agent", user_agent),
    ];
    match fetch_router(
        router,
        Value::Object(body).to_string().into_bytes(),
        "/v1/chat/completions",
        &headers,
    )
    .await
    {
        Ok(up) => pipe(up, is_stream),
        Err(e) => Reply::error(502, &e),
    }
}

// ---- Codex ---------------------------------------------------------------

async fn handle_codex(router: &Router, request: &Inbound<'_>) -> Reply {
    let mut body = match parse_object(request, "Codex") {
        Ok(b) => b,
        Err(e) => return e,
    };
    if let Some(model) = body
        .get("model")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty() && !m.contains('/'))
    {
        let prefixed = format!("codex/{model}");
        body.insert("model".into(), json!(prefixed));
    }
    match fetch_router(
        router,
        Value::Object(body).to_string().into_bytes(),
        "/v1/responses",
        &forward_headers(request),
    )
    .await
    {
        Ok(up) => pipe(up, false),
        Err(e) => Reply::error(502, &e),
    }
}

// ---- Kiro ----------------------------------------------------------------

fn inline_image_mime(format: &str) -> Option<&'static str> {
    match format.to_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpeg" | "jpg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

/// Rewrites a Kiro payload for the router: drops the redundant `systemPrompt` /
/// `agentMode`, normalises tool-result-only turns, turns inline images into
/// OpenAI `image_url` parts and namespaces the model.
pub fn transform_kiro(body: &mut Map<String, Value>) {
    body.remove("systemPrompt");
    body.remove("agentMode");
    if let Some(Value::Object(cs)) = body.get_mut("conversationState") {
        cs.remove("agentContinuationId");
        cs.remove("agentTaskType");
    }
    // Normalize user turns carrying only tool results.
    if let Some(Value::Object(uim)) = body.get_mut("userInputMessage") {
        let content = uim
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if content.trim().is_empty() {
            let has_tool_results = uim
                .get("userInputMessageContext")
                .and_then(|c| c.get("toolResults"))
                .and_then(Value::as_array)
                .is_some_and(|t| !t.is_empty());
            uim.insert(
                "content".into(),
                json!(if has_tool_results {
                    "Tool results provided."
                } else {
                    "continue"
                }),
            );
        }
    }
    preserve_inline_images(body);
    if let Some(model) = body
        .get("model")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty() && !m.contains('/'))
    {
        let prefixed = format!("kiro/{model}");
        body.insert("model".into(), json!(prefixed));
    }
}

fn preserve_inline_images(body: &mut Map<String, Value>) {
    let image_parts: Vec<Value> = body
        .get("userInputMessage")
        .and_then(|u| u.get("images"))
        .and_then(Value::as_array)
        .map(|images| {
            images
                .iter()
                .filter_map(|img| {
                    let mime = inline_image_mime(img.get("format")?.as_str().unwrap_or_default())?;
                    let bytes = img.get("source")?.get("bytes")?.as_str().filter(|b| !b.is_empty())?;
                    Some(json!({"type": "image_url", "image_url": {"url": format!("data:{mime};base64,{bytes}")}}))
                })
                .collect()
        })
        .unwrap_or_default();
    if image_parts.is_empty() {
        return;
    }
    let text = body
        .get("userInputMessage")
        .and_then(|u| u.get("content"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned();
    let mut content = Vec::new();
    if !text.is_empty() {
        content.push(json!({"type": "text", "text": text}));
    }
    content.extend(image_parts.iter().cloned());
    match body.get_mut("messages") {
        None => {
            body.insert(
                "messages".into(),
                json!([{"role": "user", "content": content}]),
            );
        }
        Some(Value::Array(msgs)) if !msgs.is_empty() => {
            let last_is_user = msgs
                .last()
                .and_then(|m| m.get("role"))
                .and_then(Value::as_str)
                == Some("user");
            if last_is_user {
                let last = msgs.last_mut().and_then(Value::as_object_mut);
                if let Some(last) = last {
                    let mut existing: Vec<Value> = match last.get("content") {
                        Some(Value::String(s)) if !s.trim().is_empty() => {
                            vec![json!({"type": "text", "text": s})]
                        }
                        Some(Value::Array(a)) => a.clone(),
                        _ => Vec::new(),
                    };
                    existing.extend(image_parts);
                    last.insert("content".into(), Value::Array(existing));
                }
            } else {
                msgs.push(json!({"role": "user", "content": content}));
            }
        }
        _ => {}
    }
    if let Some(Value::Object(uim)) = body.get_mut("userInputMessage") {
        uim.remove("images");
    }
}

async fn handle_kiro(router: &Router, request: &Inbound<'_>) -> Reply {
    let mut body = match parse_object(request, "Kiro") {
        Ok(b) => b,
        Err(e) => return e,
    };
    transform_kiro(&mut body);
    match fetch_router(
        router,
        Value::Object(body).to_string().into_bytes(),
        "/v1/chat/completions",
        &forward_headers(request),
    )
    .await
    {
        Ok(up) => pipe(up, false),
        Err(e) => Reply::error(502, &e),
    }
}

/// Convenience for the server: the body bytes cap (10 MiB).
pub const MAX_BODY_BYTES: usize = 10 << 20;
