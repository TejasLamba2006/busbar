//! Qoder chat payload (Go `qoder_request.go`, `qoder_request_normalize.go`).
//!
//! Forwarding the client's OpenAI body to `agent_chat_generation` does not work: Qoder routes to
//! an `agent_router` node that has no flow for it and answers 400 on every model. The payload
//! built here is what the endpoint expects.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};

use super::{
    qoder_attachments::{self, Uploader},
    qoder_catalog,
    qoder_cosy::QoderCosyCreds,
    qoder_credentials::QoderError,
    qoder_endpoints::Region,
};
use crate::json_number::json_number;

/// The ceiling upstream starts from before narrowing to the model's own `max_output_tokens`.
const DEFAULT_MAX_TOKENS: u64 = 32_768;

pub(crate) const BLOCK_TEXT: &str = "text";
pub(crate) const BLOCK_IMAGE_URL: &str = "image_url";
pub(crate) const BLOCK_IMAGE: &str = "image";
pub(crate) const BLOCK_FILE: &str = "file";
pub(crate) const BLOCK_DOCUMENT: &str = "document";

/// Go `qoderBuiltChat`.
pub(crate) struct BuiltChat {
    pub qoder_key: String,
    pub payload: Map<String, Value>,
    pub model_config: Map<String, Value>,
}

impl BuiltChat {
    pub(crate) fn payload_string(&self, key: &str) -> &str {
        self.payload
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
    }
}

/// Go `qoderModelKey`: the wire id with any Qoder qualifier stripped, so `qd/qfmodel`,
/// `qoder/qfmodel` and `qfmodel` are one key. An unknown prefix is not mistaken for a qualifier.
pub(crate) fn model_key(model: &str) -> String {
    let key = model.trim();
    match key.split_once('/') {
        Some((prefix, rest))
            if matches!(
                busbar_providers::registry::resolve_alias(prefix),
                "qoder" | "qoder-cn" | "qoder-team"
            ) =>
        {
            rest.to_owned()
        }
        _ => key.to_owned(),
    }
}

pub(crate) fn file_stub(name: &str) -> String {
    let name = if name.is_empty() { "file" } else { name };
    format!("[file omitted: {name} — Qoder reads documents via its file API, not inlined bytes]")
}

/// Flattens a message content to plain text; image blocks contribute nothing.
pub(crate) fn text_of(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| item.as_object()?.get("text")?.as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        other => other.to_string(),
    }
}

/// The final user turn's text, which Qoder mirrors into `chat_context`.
fn last_user_text(messages: &[Value]) -> String {
    messages
        .iter()
        .rev()
        .find(|message| message.get("role").and_then(Value::as_str) == Some("user"))
        .map(|message| text_of(message.get("content").unwrap_or(&Value::Null)))
        .unwrap_or_default()
}

/// Go `qoderStableHash`: sha256 over the prefix and each part NUL-separated, 16 hex chars.
pub(crate) fn stable_hash(prefix: &str, parts: &[&str]) -> String {
    let mut hash = Sha256::new();
    hash.update(prefix);
    for part in parts {
        hash.update([0]);
        hash.update(part.as_bytes());
    }
    hex::encode(hash.finalize())[..16].to_owned()
}

/// Go `qoderStableChatRecordId`: the same turn keeps the same record, a changed one gets a
/// fresh id.
fn stable_chat_record_id(
    model: &str,
    messages: &[Value],
    tools: Option<&Vec<Value>>,
    max_tokens: u64,
) -> String {
    let mut hash = Sha256::new();
    hash.update(b"qoder-record\0");
    hash.update(model);
    for message in messages.iter().filter_map(Value::as_object) {
        if let Some(role) = message
            .get("role")
            .and_then(Value::as_str)
            .filter(|role| !role.is_empty())
        {
            hash.update([0]);
            hash.update(role);
        }
        match message.get("content") {
            Some(Value::String(content)) if !content.is_empty() => {
                hash.update([0]);
                hash.update(content);
            }
            // Image refs count, so the same prompt with another image gets another record id.
            Some(content @ Value::Array(_)) => {
                hash.update([0]);
                hash.update(content.to_string());
            }
            _ => {}
        }
    }
    if let Some(tools) = tools {
        hash.update([0]);
        hash.update(Value::Array(tools.clone()).to_string());
    }
    hash.update(format!("\0mt={max_tokens}"));
    hex::encode(hash.finalize())[..16].to_owned()
}

/// Go `qoderTruncate` as the `business.name` label.
fn truncate_label(text: &str, limit: usize) -> String {
    super::qoder_credentials::truncate(text, limit)
}

fn image_block(url: &str) -> Value {
    json!({"type": BLOCK_IMAGE_URL, "image_url": {"url": url}})
}

fn image_url_of(block: &Value) -> Option<String> {
    if block.get("type").and_then(Value::as_str) != Some(BLOCK_IMAGE_URL) {
        return None;
    }
    match block.get("image_url") {
        Some(Value::String(url)) => Some(url.clone()),
        Some(Value::Object(object)) => object.get("url")?.as_str().map(str::to_owned),
        _ => None,
    }
}

fn claude_image_url(block: &Value) -> Option<String> {
    if block.get("type").and_then(Value::as_str) != Some(BLOCK_IMAGE) {
        return None;
    }
    let source = block.get("source")?.as_object()?;
    if let Some(data) = source
        .get("data")
        .and_then(Value::as_str)
        .filter(|data| !data.is_empty())
        && source.get("type").and_then(Value::as_str) == Some("base64")
    {
        let mime = source
            .get("media_type")
            .and_then(Value::as_str)
            .filter(|mime| !mime.is_empty())
            .unwrap_or("image/png");
        return Some(format!("data:{mime};base64,{data}"));
    }
    source.get("url")?.as_str().map(str::to_owned)
}

pub(crate) fn file_name(block: &Value) -> String {
    let Some(file) = block.get("file").and_then(Value::as_object) else {
        return String::new();
    };
    ["filename", "name"]
        .iter()
        .filter_map(|key| file.get(*key).and_then(Value::as_str))
        .find(|name| !name.is_empty())
        .unwrap_or_default()
        .to_owned()
}

/// Go `qoderNormalizeBlocks`: text-only content flattens to a string (Qoder's historical
/// shape); with images present the content stays an array of OpenAI-style `image_url` parts.
fn normalize_blocks(content: &[Value]) -> Value {
    let mut blocks = Vec::new();
    let mut text_parts = Vec::new();
    let mut has_image = false;
    for block in content.iter().filter(|block| block.is_object()) {
        if let Some(url) = image_url_of(block)
            .filter(|url| !url.is_empty())
            .or_else(|| claude_image_url(block).filter(|url| !url.is_empty()))
        {
            blocks.push(image_block(&url));
            has_image = true;
            continue;
        }
        let text = match block.get("type").and_then(Value::as_str) {
            Some(BLOCK_FILE) => file_stub(&file_name(block)),
            Some(BLOCK_DOCUMENT) => file_stub(
                block
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            ),
            _ => match block.get("text").and_then(Value::as_str) {
                Some(text) if !text.is_empty() => text.to_owned(),
                _ => continue,
            },
        };
        if text.is_empty() {
            continue;
        }
        // Text before the first image is collected and prepended once, keeping text→image order.
        if has_image || !blocks.is_empty() {
            blocks.push(json!({"type": BLOCK_TEXT, "text": text}));
        } else {
            text_parts.push(text);
        }
    }
    if !has_image {
        return Value::String(text_parts.join("\n"));
    }
    if !text_parts.is_empty() {
        blocks.insert(
            0,
            json!({"type": BLOCK_TEXT, "text": text_parts.join("\n")}),
        );
    }
    Value::Array(blocks)
}

pub(crate) fn normalize_content(content: &Value) -> Value {
    match content {
        Value::String(_) => content.clone(),
        Value::Null => Value::String(String::new()),
        Value::Array(items) => normalize_blocks(items),
        other => Value::String(other.to_string()),
    }
}

static AS_AGENT_SDK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"You\s+are\s+Claude\s+Code,\s+Anthropic's\s+official\s+CLI\s+for\s+Claude(?:,\s+running\s+within\s+the\s+Claude\s+Agent\s+SDK)?\.").expect("static regex")
});
static HARNESS_COMMA: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(\bYou are (?:an?|the)\s[^\n.,]{0,60}?\b(?:agent|assistant))\s+(powered by|running on|running in|built on|based on)\b").expect("static regex")
});
static NEUTRAL_KIMI: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?im)^([ \t]*)You\s+are\s+Kimi(?:\s+Code)?\b").expect("static regex")
});
static NAME_ALONE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\bYou are ([A-Z][0-9A-Za-z_.+-]*(?:[ \t][A-Z][0-9A-Za-z_.+-]*){0,2}),[ \t]*(an?|the|based|built|powered|running|made|created|developed|trained)\b").expect("static regex")
});

/// Go `qoderAsAgentSDK`: Claude Code's identity line in the Agent SDK form Qoder accepts.
pub(crate) fn as_agent_sdk(text: &str) -> String {
    AS_AGENT_SDK
        .replace_all(
            text,
            regex::NoExpand("You are a Claude agent, built on Anthropic's Claude Agent SDK."),
        )
        .into_owned()
}

/// Go `qoderHarnessComma`: a comma before a harness verb so Qoder's queue does not stall.
pub(crate) fn harness_comma(text: &str) -> String {
    HARNESS_COMMA.replace_all(text, "${1}, ${2}").into_owned()
}

/// Go `qoderNeutralKimi`: Qoder CN parks a prompt opening "You are Kimi Code, ..." in the
/// never-moving 10605/p2 queue; only the identity at the start of a line is rewritten.
pub(crate) fn neutral_kimi(text: &str) -> String {
    NEUTRAL_KIMI
        .replace_all(text, "${1}You are a coding agent")
        .into_owned()
}

/// Go `qoderNameAlone`: splits a capitalized agent name written before a comma into two
/// sentences. Qoder's own names (Qoder, Lingma, QwenWork, first token) stay whole.
pub(crate) fn name_alone(text: &str) -> String {
    NAME_ALONE
        .replace_all(text, |captures: &regex::Captures<'_>| {
            let name = captures[1].split([' ', '\t']).next().unwrap_or_default();
            if matches!(name, "Qoder" | "Lingma" | "QwenWork") {
                captures[0].to_owned()
            } else {
                format!("You are {name}. You are {}", &captures[2])
            }
        })
        .into_owned()
}

/// The upstream-order composition: neutralKimi innermost, nameAlone outermost.
pub(crate) fn rewrite_prompt(text: &str) -> String {
    name_alone(&harness_comma(&as_agent_sdk(&neutral_kimi(text))))
}

/// Go `qoderNormalizedMessages`: folds `system` and `developer` messages into one text (so
/// developer is never sent raw and prompt rewrites run once) and flattens multipart content.
fn normalized_messages(messages: &[Value]) -> (Vec<Value>, String) {
    let mut system_parts = Vec::new();
    let mut out = Vec::with_capacity(messages.len());
    for message in messages.iter().filter_map(Value::as_object) {
        let role = message.get("role").and_then(Value::as_str);
        if matches!(role, Some("system" | "developer")) {
            let text = text_of(message.get("content").unwrap_or(&Value::Null));
            if !text.is_empty() {
                system_parts.push(text);
            }
            continue;
        }
        let mut cloned = message.clone();
        cloned.insert(
            "content".into(),
            normalize_content(message.get("content").unwrap_or(&Value::Null)),
        );
        out.push(Value::Object(cloned));
    }
    (out, system_parts.join("\n\n"))
}

fn positive_int(value: Option<&Value>) -> u64 {
    value
        .and_then(json_number)
        .filter(|number| *number > 0.0)
        .map_or(0, |number| number as u64)
}

/// Go `qoderResolveMaxTokens`: the model's own output ceiling, never above what the client asked.
fn resolve_max_tokens(model_config: &Map<String, Value>, body: &Map<String, Value>) -> u64 {
    let mut max_tokens = DEFAULT_MAX_TOKENS;
    let ceiling = positive_int(model_config.get("max_output_tokens"));
    if ceiling > 0 {
        max_tokens = ceiling;
    }
    for key in ["max_tokens", "max_completion_tokens"] {
        let requested = positive_int(body.get(key));
        if requested > 0 && requested < max_tokens {
            max_tokens = requested;
        }
    }
    max_tokens
}

/// Go `qoderChatModelConfig`: the catalog entry echoed as `model_config` minus its `source`.
/// With `source:"system"` the request lands in the managed lane and answers 10605/p3 whenever
/// that lane is busy; the same payload without the field is served at once. The
/// `X-Model-Source` header keeps reporting the catalog's source.
fn chat_model_config(model_config: &Map<String, Value>) -> Map<String, Value> {
    let mut copy = model_config.clone();
    copy.remove("source");
    copy
}

/// Go `qoderModelSource`: the catalogue entry's `source`, `system` when none was published.
pub(crate) fn source(config: &Map<String, Value>) -> String {
    config
        .get("source")
        .and_then(Value::as_str)
        .filter(|source| !source.is_empty())
        .unwrap_or("system")
        .to_owned()
}

/// Go `qoderRequestModelKey`: the wire model id reduced to the key Qoder knows the model by.
pub(crate) fn request_model_key(body: &Value) -> Result<String, QoderError> {
    if !body.is_object() {
        return Err(QoderError::BadRequest(
            "qoder: parse request body: not a JSON object".into(),
        ));
    }
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let key = model_key(model);
    if key.is_empty() {
        return Err(QoderError::BadRequest(
            "qoder: request carries no model".into(),
        ));
    }
    Ok(key)
}

/// Go `buildQoderChatRequestWithAttachments`: maps an OpenAI chat body onto Qoder's payload,
/// uploading inlined attachments first (a failed rewrite is not fatal: the request goes out with
/// whatever was achieved).
pub(crate) async fn build_chat_request(
    body: &Value,
    model_config: Option<&Map<String, Value>>,
    creds: &QoderCosyCreds,
    now_ms: i64,
    region: Region,
    uploader: Option<&dyn Uploader>,
) -> Result<BuiltChat, QoderError> {
    let Some(request) = body.as_object() else {
        return Err(QoderError::BadRequest(
            "parse body: not a JSON object".into(),
        ));
    };
    let model = request
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let qoder_key = qoder_catalog::resolve_model_key(creds, region, model);
    if qoder_key.is_empty() {
        return Err(QoderError::BadRequest(
            "qoder: request carries no model".into(),
        ));
    }
    let Some(model_config) = model_config else {
        return Err(QoderError::BadRequest(format!(
            "qoder: model_config for {qoder_key:?} not yet known (run a model list fetch or check upstream connectivity)"
        )));
    };
    let mut incoming = request
        .get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    qoder_attachments::rewrite_message_attachments(&mut incoming, uploader).await;
    let (messages, system_text) = normalized_messages(&incoming);
    let system_text = rewrite_prompt(&system_text);
    // The prompt rides top-level `system` AND one leading `role:system` message: format=openai
    // models ignore top-level system and reject `role:developer`.
    let mut wire_messages = Vec::with_capacity(messages.len() + 1);
    if !system_text.is_empty() {
        wire_messages.push(json!({"role": "system", "content": system_text}));
    }
    wire_messages.extend(messages.iter().cloned());
    let tools = request.get("tools").and_then(Value::as_array);
    let max_tokens = resolve_max_tokens(model_config, request);
    let last_user = last_user_text(&messages);
    let session_id = stable_hash("qoder-session", &[&creds.user_id, &qoder_key]);
    let record_id = stable_chat_record_id(&qoder_key, &wire_messages, tools, max_tokens);
    let is_reasoning = model_config.get("is_reasoning") == Some(&Value::Bool(true));
    let mut payload = json!({
        "request_id": uuid::Uuid::new_v4().to_string(),
        "request_set_id": record_id,
        "chat_record_id": record_id,
        "session_id": session_id,
        // Qoder only ever streams; a non-streaming request is folded back afterwards.
        "stream": true,
        "chat_task": "FREE_INPUT",
        "is_reply": true,
        "is_retry": false,
        "source": 1,
        "version": "3",
        "session_type": "qodercli",
        "agent_id": "agent_common",
        "task_id": "common",
        "code_language": "",
        "chat_prompt": "",
        "image_urls": null,
        "aliyun_user_type": "",
        "system": system_text,
        "messages": wire_messages,
        "tools": tools.cloned().unwrap_or_default(),
        "parameters": {"max_tokens": max_tokens},
        "chat_context": {
            "chatPrompt": "",
            "imageUrls": null,
            "extra": {
                "context": [],
                "modelConfig": {"key": qoder_key, "is_reasoning": is_reasoning},
                "originalContent": last_user,
            },
            "features": [],
            "text": last_user,
        },
        "model_config": chat_model_config(model_config),
        "business": {
            "product": "cli",
            "version": "1.0.0",
            "type": "agent",
            "stage": "start",
            "id": uuid::Uuid::new_v4().to_string(),
            "name": truncate_label(&last_user, 30),
            "begin_at": now_ms,
        },
    });
    super::qoder_tier::apply(model_config, &mut payload);
    let Value::Object(payload) = payload else {
        return Err(QoderError::Other("qoder payload is not an object".into()));
    };
    Ok(BuiltChat {
        qoder_key,
        payload,
        model_config: model_config.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qoder_image_and_file_content_keep_compatible_shapes() {
        let normalized = normalize_content(
            &json!([{"type":"text","text":"look"},{"type":"image","source":{"type":"url","url":"https://image.test/a.png"}}]),
        );
        assert_eq!(normalized[1]["type"], "image_url");
        let file = normalize_content(&json!([{"type":"file","file":{"filename":"a.pdf"}}]));
        assert!(file.as_str().unwrap().contains("a.pdf"));
    }
}
