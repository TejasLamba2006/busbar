//! Tool calling on this upstream is a convention the model happens to follow, not a protocol
//! feature.
//!
//! There is no `tools[]` parameter on `/api/v0/chat/completion` and no tool-call topic in the
//! event stream: a model told a tool exists answers by *typing* a JSON object one character at a
//! time. So a request carrying `tools[]` is buffered to completion first, and what gets parsed is
//! always whole JSON. Every call must name a declared tool, in either dialect; anything else (prose,
//! an undeclared name, malformed JSON) returns nothing and reaches the client as ordinary content.
//!
//! The nonce binding is upstream's contract (`deepseekWebToolBinding.js`): a call whose arguments
//! carry `_nonce` must match the request's and validate against the declared schema; a call
//! without one passes through untouched; any failure rejects the whole answer, because a partial
//! list of calls is worse than none.

use jsonschema::Validator;
use parking_lot::Mutex;
use regex::Regex;
use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Instant;

use super::dsml;

/// One declared tool, folded from the OpenAI wrapper (`{"type":"function","function":{…}}`) or
/// the Claude flat spelling (`name` / `description` / `input_schema`). A declaration carrying
/// both resolves to the nested one.
#[derive(Debug, Clone, Default)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// Kept as given: clients disagree (a schema object, or a stringified one).
    pub parameters: Option<Value>,
}

impl ToolSpec {
    pub fn parse(value: &Value) -> Result<Self, String> {
        let Some(object) = value.as_object() else {
            return Err("deepseek-web: parse tool declaration: not an object".into());
        };
        let text = |source: Option<&Value>, key: &str| {
            source
                .and_then(|source| source.get(key))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let function = object
            .get("function")
            .filter(|function| function.is_object());
        let mut spec = ToolSpec {
            name: text(function, "name"),
            description: text(function, "description"),
            parameters: function
                .and_then(|function| function.get("parameters"))
                .filter(|value| !value.is_null())
                .cloned(),
        };
        if spec.name.is_empty() {
            spec.name = text(Some(value), "name");
        }
        if spec.description.is_empty() {
            spec.description = text(Some(value), "description");
        }
        if spec.parameters.is_none() {
            spec.parameters = object
                .get("input_schema")
                .or_else(|| object.get("parameters"))
                .filter(|value| !value.is_null())
                .cloned();
        }
        Ok(spec)
    }
}

/// Parses a `tools` array; a member that is not a declaration fails the whole list, as Go's
/// decoder does.
pub fn parse_tools(value: Option<&Value>) -> Result<Vec<ToolSpec>, String> {
    match value {
        Some(Value::Array(items)) => items.iter().map(ToolSpec::parse).collect(),
        _ => Ok(Vec::new()),
    }
}

/// One call recovered from the model's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolRequest {
    pub name: String,
    pub arguments: String,
    /// The exact text that was parsed, so the caller can recover whatever the model wrote
    /// around it instead of discarding it.
    pub raw: String,
}

fn valid_json(text: &str) -> bool {
    serde_json::from_str::<serde::de::IgnoredAny>(text).is_ok()
}

const EMPTY_SCHEMA: &str = r#"{"type":"object","properties":{}}"#;

/// Renders a declared schema for the prompt, accepting either shape and falling back to a
/// permissive one: a less constrained call is recoverable, a tool the model was never told about
/// is not.
pub fn schema_text(raw: Option<&Value>) -> String {
    match raw {
        None => EMPTY_SCHEMA.to_owned(),
        Some(Value::String(text)) => {
            let trimmed = text.trim();
            if valid_json(trimmed) {
                trimmed.to_owned()
            } else {
                EMPTY_SCHEMA.to_owned()
            }
        }
        Some(value) => value.to_string(),
    }
}

/// The schema with the request's nonce bound into it as a const property. The binding is
/// injected into the schema rather than only described in prose: a model reproducing the schema
/// it was shown reproduces the binding. With no nonce the schema renders unchanged.
pub fn bound_schema_text(raw: Option<&Value>, nonce: &str) -> String {
    let rendered = schema_text(raw);
    if nonce.is_empty() {
        return rendered;
    }
    let Ok(Value::Object(mut schema)) = serde_json::from_str::<Value>(&rendered) else {
        return rendered;
    };
    let mut properties = match schema.remove("properties") {
        Some(Value::Object(properties)) => properties,
        _ => Map::new(),
    };
    properties.insert("_nonce".into(), json!({"type": "string", "const": nonce}));
    let mut names: Vec<String> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    names.push("_nonce".into());
    names.sort();
    schema.insert("properties".into(), Value::Object(properties));
    schema.insert("required".into(), json!(names));
    Value::Object(schema).to_string()
}

/// Folds the declared tools into prompt text. The schema is emitted as JSON rather than prose
/// because a model reproducing a schema it has only seen in prose returns a differently-shaped
/// object more often than not.
pub fn render_tools(specs: &[ToolSpec], nonce: &str) -> String {
    let mut out = String::from("You have access to the following tools.\n\n<tools>\n");
    for tool in specs.iter().filter(|tool| !tool.name.is_empty()) {
        out.push_str(&format!(
            "{{\"name\": {}, \"description\": {}, \"parameters\": {}}}\n",
            Value::String(tool.name.clone()),
            Value::String(tool.description.clone()),
            bound_schema_text(tool.parameters.as_ref(), nonce)
        ));
    }
    out.push_str("</tools>\n\n");
    out.push_str(
        "To use a tool, reply with a single JSON object and nothing else: \
         {\"name\": \"<tool name>\", \"arguments\": {<arguments matching that tool's parameters>}}. \
         Do not wrap it in prose or a code fence.",
    );
    out.push_str(
        "\n\nThe tool syntax above is the only one this client understands. \
         Native markup is not transmitted: a reply made of `invoke`, `parameter` or \
         `calls` elements — including any spelled with a DSML namespace — is discarded \
         unread, and you will appear to have answered nothing.\n",
    );
    if !nonce.is_empty() {
        out.push_str(&format!(
            "\n\nEvery tool call must carry the secret binding \"_nonce\": \"{nonce}\" inside its \
             arguments object, exactly as shown. A call without it, or with a different value, \
             is rejected and the turn is lost.\n"
        ));
    }
    out.push_str("\n\nRules for using tools:\n");
    out.push_str(
        "- The tools above are installed and runnable. You can use them; a \
         request is not outside your abilities because it needs one.\n",
    );
    out.push_str(
        "- Never answer that you lack a capability the list above provides. \
         Call the tool instead.\n",
    );
    out.push_str(
        "- If a request needs information you do not have, call a tool that \
         can fetch it before answering.\n",
    );
    out.push_str(
        "- A tool that runs commands executes on a real machine with network \
         access. \"I have no internet access\" is not a reason to refuse while such \
         a tool is declared — the tool has it, even when you do not.\n",
    );
    out.push_str(
        "- A line reading \"[called <name> with <arguments>]\" means you already \
         made that call and its result is the following \"Tool result\" line. Do not repeat it.\n",
    );
    out.push_str(
        "- Once you have a tool result for what was asked, answer the user in plain \
         text. Calling a tool again for the same information is an error.\n",
    );
    out.push_str(
        "- A \"Tool result\" line is your only source of fact. Never state a \
         figure, date, temperature, price or count that is not in one of those lines, \
         and never present invented data as though a tool returned it.\n",
    );
    out.push_str(
        "- When a tool result is empty, an error, or says nothing was found, \
         say so plainly. Do not substitute what you recall, and do not describe output \
         that was not returned.\n",
    );
    out.push_str("- Only call a tool when you actually need data you do not already have.\n");
    out.push_str(
        "- If several calls are needed, put them all in one reply rather than \
         answering one at a time.\n",
    );
    out
}

// ---- extraction ------------------------------------------------------------------------

pub fn tool_declared(name: &str, specs: &[ToolSpec]) -> bool {
    specs.iter().any(|tool| tool.name == name)
}

/// Recovers every tool call from the model's answer. DSML is tried first: it is unambiguous,
/// where a JSON-shaped object sitting in prose has to be guessed at.
pub fn extract_tool_calls(text: &str, specs: &[ToolSpec], nonce: &str) -> Vec<ToolRequest> {
    let raw = text.trim();
    if dsml::has_dsml(raw) {
        return dsml::extract_dsml(raw, specs, nonce);
    }
    let calls = json_tool_calls(raw, specs);
    if calls.is_empty() {
        return Vec::new();
    }
    finalize_bound_calls(calls, specs, nonce).unwrap_or_default()
}

fn json_tool_calls(answer: &str, specs: &[ToolSpec]) -> Vec<ToolRequest> {
    find_json_objects(answer)
        .into_iter()
        .filter_map(|object| parse_json_call(&object, specs))
        .collect()
}

#[derive(Deserialize)]
struct RawCall<'a> {
    #[serde(default)]
    name: Option<String>,
    #[serde(borrow, default)]
    arguments: Option<&'a RawValue>,
    // Some models write "parameters" instead of "arguments".
    #[serde(borrow, default)]
    parameters: Option<&'a RawValue>,
}

fn parse_json_call(object: &str, specs: &[ToolSpec]) -> Option<ToolRequest> {
    let call: RawCall = serde_json::from_str(object).ok()?;
    let name = call.name.filter(|name| !name.is_empty())?;
    if !tool_declared(&name, specs) {
        return None;
    }
    let arguments = match call.arguments.or(call.parameters) {
        // The model's own bytes, not a re-encoding of them.
        Some(raw) => raw.get().to_owned(),
        None => "{}".to_owned(),
    };
    Some(ToolRequest {
        name,
        arguments,
        raw: object.to_owned(),
    })
}

fn arguments_object(encoded: &str) -> Option<Map<String, Value>> {
    let trimmed = encoded.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    match serde_json::from_str::<Value>(trimmed).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

/// Stable (sorted-key) encoding of an arguments object with the binding removed.
pub fn without_nonce(args: &Map<String, Value>) -> String {
    let trimmed: Map<String, Value> = args
        .iter()
        .filter(|(key, _)| key.as_str() != "_nonce")
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    Value::Object(trimmed).to_string()
}

/// The binding contract applied to the calls of one answer: a call without `_nonce` is returned
/// unchanged and not schema-validated; one with it must match and validate; the first failure
/// rejects the whole answer.
pub fn finalize_bound_calls(
    calls: Vec<ToolRequest>,
    specs: &[ToolSpec],
    nonce: &str,
) -> Option<Vec<ToolRequest>> {
    let mut cleaned = Vec::with_capacity(calls.len());
    for mut call in calls {
        let args = arguments_object(&call.arguments)?;
        let Some(bound) = args.get("_nonce") else {
            cleaned.push(call);
            continue;
        };
        if nonce.is_empty() || bound.as_str() != Some(nonce) {
            return None;
        }
        let trimmed = without_nonce(&args);
        let rebuilt = arguments_object(&trimmed)?;
        if !validate_tool_arguments(specs, &call.name, &rebuilt) {
            return None;
        }
        call.arguments = trimmed;
        cleaned.push(call);
    }
    (!cleaned.is_empty()).then_some(cleaned)
}

// ---- schema validation -----------------------------------------------------------------

pub const SCHEMA_CACHE_MAX: usize = 200;

struct SchemaEntry {
    validator: Option<Arc<Validator>>,
    at: Instant,
}

/// Compiled declared schemas, by their bytes. A schema that cannot compile is a permanent
/// property of the declaration, not of the call, so a failure is cached too; the cap keeps a
/// client-supplied key from growing the cache without bound.
#[derive(Default)]
pub struct SchemaCache {
    entries: Mutex<HashMap<String, SchemaEntry>>,
}

impl SchemaCache {
    pub fn compiled(&self, raw: &str) -> Option<Arc<Validator>> {
        if let Some(entry) = self.entries.lock().get(raw) {
            return entry.validator.clone();
        }
        let validator = serde_json::from_str::<Value>(raw)
            .ok()
            .and_then(|schema| jsonschema::options().build(&schema).ok())
            .map(Arc::new);
        let mut entries = self.entries.lock();
        entries.insert(
            raw.to_owned(),
            SchemaEntry {
                validator: validator.clone(),
                at: Instant::now(),
            },
        );
        if entries.len() > SCHEMA_CACHE_MAX
            && let Some(oldest) = entries
                .iter()
                .min_by_key(|(_, entry)| entry.at)
                .map(|(key, _)| key.clone())
        {
            entries.remove(&oldest);
        }
        validator
    }

    #[cfg_attr(not(test), expect(dead_code, reason = "Go schema cache exposes its length for parity checks"))]
    pub fn len(&self) -> usize {
        self.entries.lock().len()
    }
}

pub static SCHEMAS: LazyLock<SchemaCache> = LazyLock::new(SchemaCache::default);

/// Whether `args` validate against the schema the client declared for `name`. A tool the client
/// never declared is invalid rather than unknown; a declaration with no schema imposes nothing.
pub fn validate_tool_arguments(specs: &[ToolSpec], name: &str, args: &Map<String, Value>) -> bool {
    let Some(tool) = specs.iter().find(|tool| tool.name == name) else {
        return false;
    };
    let schema = match &tool.parameters {
        None => return true,
        // A stringified schema is a schema too.
        Some(Value::String(text)) => text.trim().to_owned(),
        Some(value) => value.to_string(),
    };
    if schema.is_empty() {
        return true;
    }
    SCHEMAS
        .compiled(&schema)
        .is_some_and(|validator| validator.is_valid(&Value::Object(args.clone())))
}

// ---- ids and surrounding prose ---------------------------------------------------------

static CALL_SEQ: AtomicU64 = AtomicU64::new(0);

/// A call id unique within the process. A clock is not a source of uniqueness (a coarse clock
/// stamped parallel calls identically and a client keyed by id merged them into `{}{}`); a
/// counter cannot repeat, and the name stays in the id so a log line names the tool.
pub fn tool_call_id(name: &str) -> String {
    format!(
        "call_{name}_{}",
        CALL_SEQ.fetch_add(1, Ordering::Relaxed) + 1
    )
}

static STRAY_TOOL_TAG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)</?(?:tool|tool_call)(?::[A-Za-z0-9_.+-]+)?(?:\s[^>]*)?>").expect("pattern")
});
static DSML_MARKUP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)</?(?:｜｜|\|\|?)DSML(?:｜｜|\|\|?)\s*(?:calls|invoke|parameter)(?-u:\b)")
        .expect("pattern")
});
static TOOL_MARKUP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)</?(?:tool|tool_call)(?::|\s|>)").expect("pattern"));

/// Removes the empty `<tool></tool>` shells a wrapper leaves behind once its inner object has
/// been promoted: markup, not prose.
pub fn strip_stray_tool_tags(text: &str) -> String {
    STRAY_TOOL_TAG.replace_all(text, "").into_owned()
}

/// What the model wrote before and after the tool calls, with the calls (and the `calls`
/// wrapper) removed. This is what stops an agent from seeing an empty stop.
pub fn surrounding_text(answer: &str, raws: &[&str]) -> String {
    if answer.is_empty() || raws.is_empty() {
        return String::new();
    }
    let mut remaining = answer;
    let mut surrounding = String::new();
    for raw in raws.iter().filter(|raw| !raw.is_empty()) {
        if let Some(index) = remaining.find(raw) {
            surrounding.push_str(&remaining[..index]);
            remaining = &remaining[index + raw.len()..];
        }
    }
    surrounding.push_str(remaining);
    let stripped = if dsml::has_dsml(&surrounding) {
        dsml::strip_dsml(&surrounding)
    } else {
        surrounding
    };
    let stripped = strip_stray_tool_tags(stripped.trim());
    let stripped = stripped.trim().trim_matches('`').trim();
    stripped
        .strip_prefix("json")
        .unwrap_or(stripped)
        .trim()
        .to_owned()
}

/// Every balanced top-level JSON object in `s`. Balanced rather than greedy, because a fenced
/// answer holds braces in prose and a regex would run from the first to the last; each returned
/// slice is one object alone.
pub fn find_json_objects(s: &str) -> Vec<String> {
    let bytes = s.as_bytes();
    let mut objects = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'{' {
            i += 1;
            continue;
        }
        let Some(end) = match_brace(bytes, i) else {
            i += 1;
            continue;
        };
        let candidate = &s[i..=end];
        if !valid_json(candidate) {
            i += 1;
            continue;
        }
        objects.push(candidate.to_owned());
        // Skip past the object: braces inside are its own, and a nested object is not a call.
        i = end + 1;
    }
    objects
}

fn match_brace(bytes: &[u8], start: usize) -> Option<usize> {
    let (mut depth, mut in_string, mut escaped) = (0_i64, false, false);
    for (offset, &byte) in bytes[start..].iter().enumerate() {
        if escaped {
            escaped = false;
        } else if byte == b'\\' {
            escaped = true;
        } else if byte == b'"' {
            in_string = !in_string;
        } else if in_string {
        } else if byte == b'{' {
            depth += 1;
        } else if byte == b'}' {
            depth -= 1;
            if depth == 0 {
                return Some(start + offset);
            }
        }
    }
    None
}

// ---- malformed envelope detection ------------------------------------------------------

/// Whether the answer still carries tool markup after extraction: the retry trigger, since a
/// model that emitted a tool envelope the parser could not read has not answered.
pub fn has_malformed_tool_markup(text: &str) -> bool {
    !text.trim().is_empty() && (DSML_MARKUP.is_match(text) || TOOL_MARKUP.is_match(text))
}

/// Markup, or a JSON object naming a declared tool with an arguments field. The prose test is
/// deliberately narrow: the whole answer must be the object, and the name one the client
/// declared, because an object inside prose is the model talking about a call, not making one.
pub fn has_malformed_tool_intent(text: &str, specs: &[ToolSpec]) -> bool {
    if has_malformed_tool_markup(text) {
        return true;
    }
    let trimmed = text.trim();
    if !trimmed.starts_with('{') {
        return false;
    }
    let Ok(Value::Object(object)) = serde_json::from_str::<Value>(trimmed) else {
        return false;
    };
    if !object.contains_key("arguments") {
        return false;
    }
    let name = object
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .or_else(|| object.get("command").and_then(Value::as_str))
        .unwrap_or_default();
    !name.is_empty() && tool_declared(name, specs)
}

/// The instruction a repair turn carries, restating the contract the first answer violated.
pub fn repair_prompt(rejected: &str) -> String {
    [
        rejected,
        "Your previous response used an invalid tool envelope and was rejected.",
        "Retry the requested next action from scratch. Follow the client tool contract exactly, \
         including its _nonce binding and argument schema. Do not emit bare JSON or unbound DSML.",
    ]
    .join("\n\n")
}

// ---- nonce -----------------------------------------------------------------------------

pub const NONCE_ALPHABET: &str = "0123456789abcdefghijklmnopqrstuvwxyz";

/// The binding nonce for one request's tool list: eight characters, empty for a request with no
/// tools, minted once per request (the prompt carries it and the parser compares against it).
pub fn tool_nonce(specs: &[ToolSpec]) -> String {
    if specs.is_empty() {
        return String::new();
    }
    let alphabet = NONCE_ALPHABET.as_bytes();
    (0..8)
        .map(|_| alphabet[rand::random_range(0..alphabet.len())] as char)
        .collect()
}

// ---- message ---------------------------------------------------------------------------

/// The tool_calls message, keeping any text the model wrote around the calls.
pub fn tool_call_message(calls: &[ToolRequest], preamble: &str) -> Value {
    let list: Vec<Value> = calls
        .iter()
        .map(|call| {
            json!({
                "id": tool_call_id(&call.name),
                "type": "function",
                "function": {"name": call.name, "arguments": call.arguments},
            })
        })
        .collect();
    json!({
        "role": "assistant",
        "content": if preamble.is_empty() { Value::Null } else { json!(preamble) },
        "tool_calls": list,
    })
}

/// "tool_calls" only when a call is present, which is what tells a client to run the tool.
pub fn finish_reason(message: &Value) -> &'static str {
    if message
        .get("tool_calls")
        .and_then(Value::as_array)
        .is_some_and(|calls| !calls.is_empty())
    {
        "tool_calls"
    } else {
        "stop"
    }
}

