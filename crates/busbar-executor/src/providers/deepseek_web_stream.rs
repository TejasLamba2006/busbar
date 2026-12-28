//! Turns the upstream event stream into the text a client should see.
//!
//! The upstream is a generic pub/sub envelope: `p` names the topic, `v` carries the payload and
//! `o` marks a batched patch. One accumulator serves both paths: the streaming executor reads its
//! deltas as they arrive, the non-streaming one reads the same state once the stream ends.

use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

use super::enforce::{self as enforce, Enforcement};

#[derive(Debug, Clone, Default)]
pub struct SearchResult {
    pub url: String,
    pub title: String,
    pub cite_index: i64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Channel {
    Thinking,
    Content,
}

pub struct Accumulator {
    /// Set for a reasoning model before any fragment named a channel: untyped fragments for
    /// those ids are reasoning.
    thinking_only: bool,
    model: String,
    channel: Option<Channel>,
    content: String,
    thinking: String,
    pub cites: Vec<SearchResult>,
    pub saw_finished: bool,
    /// The upstream's own id for the answer, the parent the next turn of a pinned session
    /// threads on.
    pub response_message_id: Option<i64>,
    /// Set when the upstream refused the turn inside the stream instead of answering.
    pub enforcement: Option<Enforcement>,
}

pub fn is_thinking_model(model: &str) -> bool {
    let name = model.to_lowercase();
    name.contains("r1") || name.contains("think") || name.contains("reason")
}

/// Upstream's `isSearchModel` also matches "fold": the fold ids are search models without the word.
pub fn is_search_model(model: &str) -> bool {
    let name = model.to_lowercase();
    name.contains("search") || name.contains("fold")
}

pub fn is_search_silent(model: &str) -> bool {
    model.to_lowercase().contains("search-silent")
}

static SEARCH_PREFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(SEARCH|WEB_SEARCH|SEARCHING)\s*").expect("static pattern"));
static CITATION_MARKER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[citation:(\d+)\]").expect("static pattern"));

/// The web client sometimes attaches a FINISHED token or opens a search turn with a SEARCH /
/// WEB_SEARCH / SEARCHING marker; neither belongs in the answer.
pub fn clean_token(text: &str) -> String {
    SEARCH_PREFIX
        .replace(&text.replace("FINISHED", ""), "")
        .into_owned()
}

pub fn format_stream_content(raw: &str, model: &str) -> String {
    let text = clean_token(raw);
    if !is_search_model(model) {
        return text;
    }
    if is_search_silent(model) {
        return CITATION_MARKER.replace_all(&text, "").into_owned();
    }
    CITATION_MARKER.replace_all(&text, "[${1}]").into_owned()
}

fn payload_string(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str)
}

impl Accumulator {
    pub fn new(model: &str) -> Self {
        Self {
            thinking_only: is_thinking_model(model),
            model: model.to_owned(),
            channel: None,
            content: String::new(),
            thinking: String::new(),
            cites: Vec::new(),
            saw_finished: false,
            response_message_id: None,
            enforcement: None,
        }
    }

    /// Reads one raw `data:` payload, recording a refusal before folding it in. The enforcement
    /// fields sit at the top level of an error frame beside `p` and `v`, so the payload's shape,
    /// not its topic, is what says the upstream refused.
    pub fn consume(&mut self, payload: &[u8]) {
        if let Some(enforcement) = enforce::from_event(payload) {
            self.enforcement = Some(enforcement);
        }
        let Ok(event) = serde_json::from_slice::<Value>(payload) else {
            return;
        };
        if event.is_object() {
            self.apply(&event);
        }
    }

    /// The live stream carries three shapes and only one of them names a topic: the topicless
    /// `{"v":{"response":{...}}}` answer, per-character `APPEND`s into a fragment slot, and
    /// `BATCH` patches. Dispatching on `p` alone would drop the topicless object while still
    /// finding FINISHED, reporting success with no text.
    fn apply(&mut self, event: &Value) {
        let topic = payload_string(event.get("p")).unwrap_or_default();
        let op = payload_string(event.get("o")).unwrap_or_default();
        let value = event.get("v");
        if topic.is_empty() {
            self.apply_topicless(value);
            return;
        }
        match topic {
            "response/status" => {
                if payload_string(value) == Some("FINISHED") {
                    self.saw_finished = true;
                }
                return;
            }
            "response/search_status" => return,
            "response/search_results" => {
                self.apply_search_results(op, value);
                return;
            }
            "response/fragments" => {
                self.apply_fragments(value);
                return;
            }
            "response" => {
                self.apply_response_topic(value);
                return;
            }
            _ => {}
        }
        // A per-character append into a fragment slot (the index is negative upstream, naming a
        // slot that does not exist yet), or any other topic carrying a bare string: visible text
        // on whichever channel is already open.
        if let Some(text) = payload_string(value) {
            self.append(text);
        }
    }

    fn apply_topicless(&mut self, value: Option<&Value>) {
        match value {
            Some(Value::String(text)) => self.append(text),
            Some(object @ Value::Object(_)) => self.apply_response_payload(object),
            _ => {}
        }
    }

    fn apply_response_topic(&mut self, value: Option<&Value>) {
        match value {
            Some(Value::Array(entries)) => {
                for entry in entries {
                    self.apply_response_payload(entry);
                }
            }
            Some(object @ Value::Object(_)) => self.apply_response_payload(object),
            _ => {}
        }
    }

    fn apply_response_payload(&mut self, payload: &Value) {
        let Some(response) = payload
            .get("response")
            .filter(|response| response.is_object())
        else {
            return;
        };
        // thinking_enabled is sticky: every fragment after it belongs to the reasoning channel
        // until one names another.
        if response
            .get("thinking_enabled")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            self.channel = Some(Channel::Thinking);
        }
        if let Some(id) = response.get("message_id").and_then(Value::as_i64) {
            self.response_message_id = Some(id);
        }
        if let Some(fragments) = response.get("fragments").and_then(Value::as_array) {
            for fragment in fragments {
                self.append_fragment(fragment);
            }
        }
    }

    fn apply_fragments(&mut self, value: Option<&Value>) {
        match value {
            Some(Value::Array(fragments)) => {
                for fragment in fragments {
                    self.append_fragment(fragment);
                }
            }
            Some(fragment @ Value::Object(_)) => self.append_fragment(fragment),
            _ => {}
        }
    }

    /// A fragment's own type selects the channel, and that choice persists for every fragment
    /// after it, empty ones included.
    fn append_fragment(&mut self, fragment: &Value) {
        match payload_string(fragment.get("type"))
            .unwrap_or_default()
            .to_uppercase()
            .as_str()
        {
            "THINK" => self.channel = Some(Channel::Thinking),
            "ANSWER" | "RESPONSE" => self.channel = Some(Channel::Content),
            _ => {}
        }
        let content = payload_string(fragment.get("content")).unwrap_or_default();
        if !content.is_empty() {
            self.append(content);
        }
    }

    /// Routes one piece of text to the active channel.
    pub fn append(&mut self, text: &str) {
        let text = format_stream_content(text, &self.model);
        match self.channel {
            Some(Channel::Thinking) => self.thinking.push_str(&text),
            Some(Channel::Content) => self.content.push_str(&text),
            None if self.thinking_only => self.thinking.push_str(&text),
            None => self.content.push_str(&text),
        }
    }

    fn apply_search_results(&mut self, op: &str, value: Option<&Value>) {
        let Some(Value::Array(items)) = value else {
            return;
        };
        if op == "BATCH" {
            for patch in items {
                let (Some(path), Some(index)) = (
                    payload_string(patch.get("p")),
                    patch.get("v").and_then(Value::as_i64),
                ) else {
                    continue;
                };
                if let Some(slot) = parse_cite_index(path)
                    && let Some(cite) = self.cites.get_mut(slot)
                {
                    cite.cite_index = index;
                }
            }
            return;
        }
        if items.is_empty() {
            return;
        }
        self.cites = items
            .iter()
            .map(|item| SearchResult {
                url: payload_string(item.get("url"))
                    .unwrap_or_default()
                    .to_owned(),
                title: payload_string(item.get("title"))
                    .unwrap_or_default()
                    .to_owned(),
                cite_index: item.get("cite_index").and_then(Value::as_i64).unwrap_or(0),
            })
            .collect();
    }

    /// The accumulated search results as upstream's trailing block: `[N]: [title](url)` lines in
    /// ascending cite order after a blank line; a search-silent model gets none, and neither does
    /// an answer that cited nothing.
    pub fn citations(&self) -> String {
        if self.cites.is_empty() || is_search_silent(&self.model) {
            return String::new();
        }
        let mut ordered: Vec<&SearchResult> = self
            .cites
            .iter()
            .filter(|cite| cite.cite_index > 0)
            .collect();
        if ordered.is_empty() {
            return String::new();
        }
        ordered.sort_by_key(|cite| cite.cite_index);
        let lines: Vec<String> = ordered
            .iter()
            .map(|cite| format!("[{}]: [{}]({})", cite.cite_index, cite.title, cite.url))
            .collect();
        format!("\n\n{}", lines.join("\n"))
    }

    pub fn content_text(&self) -> String {
        format!("{}{}", self.content, self.citations())
    }

    pub fn thinking_text(&self) -> &str {
        &self.thinking
    }
}

/// The `<n>/cite_index` operation path a batched search-results patch is keyed by.
fn parse_cite_index(path: &str) -> Option<usize> {
    let head = path.strip_suffix("/cite_index")?;
    if head.is_empty() || !head.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    head.parse().ok()
}

/// The part of `text` that follows what the caller already emitted, plus the new offset.
pub fn delta_from(text: &str, sent: usize) -> (&str, usize) {
    if sent >= text.len() {
        return ("", text.len());
    }
    (text.get(sent..).unwrap_or(""), text.len())
}
