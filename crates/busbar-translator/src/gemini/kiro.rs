//! OpenAI Chat -> Kiro/CodeWhisperer `conversationState` envelope (Go
//! `translator/kiro.go`).
//!
//! The kiro.dev gateway answers 400 for any body that is not a
//! conversationState envelope; a top-level `systemPrompt` is rejected too, so
//! the system text travels inside the first user turn's content.

use super::kiro_content::{
    assistant_text, assistant_tool_uses, merge_consecutive_users, user_content,
};
use super::kiro_tools::normalize_tool_specs;
use base64::Engine;
use busbar_core::{Error, Result};
use serde_json::{Map, Value, json};

const DEFAULT_MAX_TOKENS: u64 = 32000;
pub(crate) const TOOL_RESULTS_PLACEHOLDER: &str = "Tool results provided.";
pub(crate) const EMPTY_USER_PLACEHOLDER: &str = "continue";
const ASSISTANT_PLACEHOLDER: &str = "...";
const MISSING_RESULT_TEXT: &str = "Tool did not return a result.";

/// Kiro translation options required by CodeWhisperer envelope.
#[derive(Debug, Clone, Default)]
pub struct KiroTranslateOptions {
    /// Upstream model ID (provider prefix already stripped).
    pub model: String,
    /// Optional CodeWhisperer profile ARN.
    pub profile_arn: String,
    /// Optional prefix inserted into the first user turn; empty adds only the timestamp.
    pub content_prefix: String,
}

fn parse_error(what: &str) -> Error {
    Error::bad_request(format!("kiro: parse openai body: {what}"))
}

/// `null`/absent -> empty; an array of objects/nulls -> the objects; anything else is a parse error.
fn object_list<'a>(body: &'a Value, key: &str) -> Result<Vec<&'a Value>> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .filter(|item| !item.is_null())
            .map(|item| {
                item.is_object()
                    .then_some(item)
                    .ok_or_else(|| parse_error(key))
            })
            .collect(),
        Some(_) => Err(parse_error(key)),
    }
}

/// Converts an OpenAI chat-completions body into the Kiro conversationState
/// envelope. Errors when the conversation cannot be shaped into a valid
/// envelope, so callers fail locally instead of spending a guaranteed 400.
pub fn openai_to_kiro(body: &Value, opts: &KiroTranslateOptions) -> Result<Value> {
    let messages = object_list(body, "messages")?;
    let tools: Vec<Value> = object_list(body, "tools")?.into_iter().cloned().collect();
    let number = |key: &str| match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) if value.is_number() => Ok(Some(value.clone())),
        Some(_) => Err(parse_error(key)),
    };
    let (temperature, top_p) = (number("temperature")?, number("top_p")?);
    // The thinking pass writes its budget here; Kiro reads it on the envelope.
    let additional = match body.get("additionalModelRequestFields") {
        None | Some(Value::Null) => None,
        Some(Value::Object(fields)) => Some(fields).filter(|f| !f.is_empty()),
        Some(_) => return Err(parse_error("additionalModelRequestFields")),
    };

    let (mut history, current) = convert_messages(&messages, &opts.model);
    stamp_model_ids(&mut history, &opts.model);

    let timestamp = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let prefix = format!(
        "{}\n\n[Context: Current time is {timestamp}]",
        opts.content_prefix
    );
    let existing = current
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or_default();

    let mut user_input = json!({
        "content": format!("{}\n\n{existing}", prefix.trim()),
        "modelId": opts.model,
        "origin": "AI_EDITOR",
    });
    if let Some(images) = current
        .get("images")
        .filter(|i| i.as_array().is_some_and(|a| !a.is_empty()))
    {
        user_input["images"] = images.clone();
    }
    if let Some(ctx) = current
        .get("userInputMessageContext")
        .filter(|c| c.as_object().is_some_and(|m| !m.is_empty()))
    {
        user_input["userInputMessageContext"] = ctx.clone();
    }
    // Kiro has no top-level `tools`: the catalogue rides on the last user turn,
    // or the model invents tools in plain text instead of emitting toolUseEvent.
    let specs = normalize_tool_specs(&tools);
    if !specs.is_empty() {
        let ctx = user_input.as_object_mut().map(|m| {
            m.entry("userInputMessageContext")
                .or_insert_with(|| json!({}))
        });
        if let Some(Value::Object(ctx)) = ctx {
            ctx.insert("tools".into(), Value::Array(specs));
        }
    }

    let conversation_id =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(uuid::Uuid::new_v4().as_bytes());
    let mut payload = json!({"conversationState": {
        "chatTriggerType": "MANUAL",
        "conversationId": conversation_id,
        "currentMessage": {"userInputMessage": user_input},
        "history": history,
    }});
    if !opts.profile_arn.is_empty() {
        payload["profileArn"] = json!(opts.profile_arn);
    }
    if let Some(fields) = additional {
        payload["additionalModelRequestFields"] = Value::Object(fields.clone());
    }
    let mut inference = json!({"maxTokens": DEFAULT_MAX_TOKENS});
    if let Some(value) = temperature {
        inference["temperature"] = value;
    }
    if let Some(value) = top_p {
        inference["topP"] = value;
    }
    payload["inferenceConfig"] = inference;
    Ok(payload)
}

/// Accumulates one run of same-role messages until the role flips.
#[derive(Default)]
struct Pending {
    role: String,
    user: Vec<String>,
    assistant: Vec<String>,
    tool_results: Vec<Value>,
    images: Vec<Value>,
}

impl Pending {
    fn flush(&mut self, history: &mut Vec<Value>) {
        match self.role.as_str() {
            "user" => {
                let mut content = self.user.join("\n\n").trim().to_owned();
                if content.is_empty() {
                    content = if self.tool_results.is_empty() {
                        EMPTY_USER_PLACEHOLDER
                    } else {
                        TOOL_RESULTS_PLACEHOLDER
                    }
                    .to_owned();
                }
                let mut input = json!({"content": content, "modelId": ""});
                if !self.images.is_empty() {
                    input["images"] = Value::Array(std::mem::take(&mut self.images));
                }
                if !self.tool_results.is_empty() {
                    input["userInputMessageContext"] =
                        json!({"toolResults": std::mem::take(&mut self.tool_results)});
                }
                history.push(json!({"userInputMessage": input}));
            }
            "assistant" => {
                let mut content = self.assistant.join("\n\n").trim().to_owned();
                if content.is_empty() {
                    content = ASSISTANT_PLACEHOLDER.to_owned();
                }
                history.push(json!({"assistantResponseMessage": {"content": content}}));
            }
            _ => {}
        }
        self.user.clear();
        self.assistant.clear();
        self.tool_results.clear();
        self.images.clear();
    }
}

/// Maps OpenAI messages onto Kiro turns: system/developer/tool become user
/// turns, consecutive same-role turns merge, and the trailing user turn is
/// returned separately as the current message (its inner `userInputMessage`).
fn convert_messages(messages: &[&Value], model: &str) -> (Vec<Value>, Value) {
    let mut history = Vec::<Value>::new();
    let mut pending = Pending::default();
    for msg in messages.iter().filter_map(|m| m.as_object()) {
        let raw_role = msg.get("role").and_then(Value::as_str).unwrap_or_default();
        let was_system = raw_role == "system" || raw_role == "developer";
        let role = if was_system || raw_role == "tool" {
            "user"
        } else {
            raw_role
        };
        if !pending.role.is_empty() && role != pending.role {
            pending.flush(&mut history);
        }
        pending.role = role.to_owned();
        match role {
            "user" => {
                let (content, images, results) = user_content(msg);
                pending.images.extend(images);
                pending.tool_results.extend(results);
                if !content.is_empty() {
                    pending.user.push(if was_system {
                        format!("<instructions>\n{content}\n</instructions>")
                    } else {
                        content
                    });
                }
            }
            "assistant" => {
                let text = assistant_text(msg);
                let uses = assistant_tool_uses(msg);
                if !text.is_empty() {
                    pending.assistant.push(text);
                }
                if !uses.is_empty() {
                    pending.flush(&mut history);
                    if let Some(arm) = history
                        .last_mut()
                        .and_then(|t| t.get_mut("assistantResponseMessage"))
                    {
                        arm["toolUses"] = Value::Array(uses);
                    }
                    pending.role.clear();
                }
            }
            _ => {}
        }
    }
    if !pending.role.is_empty() {
        pending.flush(&mut history);
    }
    // A conversation ending on an assistant turn gets a placeholder user turn.
    if history
        .last()
        .is_none_or(|turn| turn.get("userInputMessage").is_none())
    {
        history.push(
            json!({"userInputMessage": {"content": EMPTY_USER_PLACEHOLDER, "modelId": model}}),
        );
    }
    let mut history = repair_tool_pairing(history);
    let current = history
        .pop()
        .and_then(|mut turn| turn.get_mut("userInputMessage").map(Value::take));
    (
        merge_consecutive_users(history),
        current.unwrap_or_default(),
    )
}

/// Backfills `modelId` on history user turns (Kiro rejects turns without it)
/// and drops empty tool contexts.
fn stamp_model_ids(history: &mut [Value], model: &str) {
    for input in history
        .iter_mut()
        .filter_map(|t| t.get_mut("userInputMessage"))
        .filter_map(Value::as_object_mut)
    {
        if input
            .get("modelId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .is_empty()
        {
            input.insert("modelId".into(), json!(model));
        }
        if input
            .get("userInputMessageContext")
            .and_then(Value::as_object)
            .is_some_and(Map::is_empty)
        {
            input.remove("userInputMessageContext");
        }
    }
}

fn placeholder_result(id: &str) -> Value {
    json!({"toolUseId": id, "status": "error", "content": [{"text": MISSING_RESULT_TEXT}]})
}

/// Ids of the tool uses on an assistant turn; `None` when it has none.
fn uses_of(turn: &Value) -> Option<Vec<String>> {
    let uses = turn
        .pointer("/assistantResponseMessage/toolUses")?
        .as_array()
        .filter(|u| !u.is_empty())?;
    let mut ids = Vec::<String>::new();
    for id in uses
        .iter()
        .filter_map(|u| u.get("toolUseId").and_then(Value::as_str))
        .filter(|id| !id.is_empty())
    {
        if !ids.iter().any(|seen| seen == id) {
            ids.push(id.to_owned());
        }
    }
    Some(ids)
}

/// Enforces Kiro's turn contract: every toolUse is answered by a toolResult in
/// the very next turn and no toolResult answers nothing; otherwise Kiro
/// rejects the request with TOOL_USE_RESULT_MISMATCH.
pub(crate) fn repair_tool_pairing(turns: Vec<Value>) -> Vec<Value> {
    let mut out = Vec::with_capacity(turns.len() + 1);
    // Tool uses of the immediately preceding assistant turn.
    let mut open: Option<Vec<String>> = None;
    for mut turn in turns {
        if turn.get("userInputMessage").is_none_or(|u| !u.is_object()) {
            if let Some(uses) = &open {
                // Assistant followed by assistant: a user turn must answer the uses between them.
                let results: Vec<Value> = uses.iter().map(|id| placeholder_result(id)).collect();
                out.push(json!({"userInputMessage": {
                    "content": TOOL_RESULTS_PLACEHOLDER,
                    "modelId": "",
                    "userInputMessageContext": {"toolResults": results},
                }}));
            }
            open = uses_of(&turn);
            out.push(turn);
            continue;
        }
        let input = &mut turn["userInputMessage"];
        let mut results = Vec::<Value>::new();
        if let Some(uses) = open.take() {
            let given = input
                .pointer("/userInputMessageContext/toolResults")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut answered = Vec::<&str>::new();
            for result in &given {
                let id = result
                    .get("toolUseId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if uses.iter().any(|u| u == id) && !answered.contains(&id) {
                    answered.push(id);
                    results.push(result.clone());
                }
            }
            results.extend(
                uses.iter()
                    .filter(|id| !answered.contains(&id.as_str()))
                    .map(|id| placeholder_result(id)),
            );
        }
        if results.is_empty() {
            if let Some(ctx) = input
                .get_mut("userInputMessageContext")
                .and_then(Value::as_object_mut)
            {
                ctx.remove("toolResults");
            }
        } else {
            if !input
                .get("userInputMessageContext")
                .is_some_and(Value::is_object)
            {
                input["userInputMessageContext"] = json!({});
            }
            input["userInputMessageContext"]["toolResults"] = Value::Array(results);
        }
        out.push(turn);
    }
    out
}
