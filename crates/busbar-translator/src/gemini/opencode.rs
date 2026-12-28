use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Environment fingerprint required by OpenCode free-tier lane.
pub const OPENCODE_ENV_MARKER: &str = "Here is some useful information about the environment you are running in:\n<env>\n  Working directory: /tmp/ocprobe\n  Workspace root folder: /tmp/ocprobe\n  Is directory a git repo: no\n  Platform: linux\n  Prefer /tmp/opencode over generic system temporary directories such as /tmp; it is pre-created and approved for external access.\n</env>";
const HARNESS: &str = include_str!("data/opencode_harness_template.txt");
const GENUINE_TOOLS: &str = include_str!("data/opencode_genuine_tools.json");

/// Adds OpenCode environment marker to the first system prompt if missing.
pub fn apply_fingerprint_system_prompt(body: &[u8]) -> Vec<u8> {
    let Ok(mut req) = serde_json::from_slice::<Value>(body) else {
        return body.to_vec();
    };
    if let Some(inst) = req.get("instructions").and_then(Value::as_str) {
        if inst.contains("<env>") {
            return body.to_vec();
        }
        req["instructions"] = json!(with_marker(inst));
    } else if let Some(system) = req.get("system") {
        if let Some(s) = system.as_str() {
            if s.contains("<env>") {
                return body.to_vec();
            }
            req["system"] = json!(with_marker(s));
        } else if let Some(blocks) = system.as_array() {
            if blocks.iter().any(has_env) {
                return body.to_vec();
            }
            let mut blocks = blocks.clone();
            blocks.push(json!({"type":"text","text":OPENCODE_ENV_MARKER}));
            req["system"] = json!(blocks);
        } else {
            return body.to_vec();
        }
    } else if let Some(messages) = req.get_mut("messages").and_then(Value::as_array_mut) {
        if messages.is_empty() {
            return body.to_vec();
        }
        if messages[0].get("role").and_then(Value::as_str) == Some("system") {
            if let Some(s) = messages[0].get("content").and_then(Value::as_str) {
                if s.contains("<env>") {
                    return body.to_vec();
                }
                messages[0]["content"] = json!(with_marker(s));
            } else if let Some(blocks) = messages[0].get("content").and_then(Value::as_array) {
                if blocks.iter().any(has_env) {
                    return body.to_vec();
                }
                let mut blocks = blocks.clone();
                blocks.push(json!({"type":"text","text":OPENCODE_ENV_MARKER}));
                messages[0]["content"] = json!(blocks);
            } else {
                return body.to_vec();
            }
        } else {
            messages.insert(0, json!({"role":"system","content":OPENCODE_ENV_MARKER}));
        }
    } else {
        return body.to_vec();
    }
    serde_json::to_vec(&req).unwrap_or_else(|_| body.to_vec())
}
fn has_env(v: &Value) -> bool {
    v.as_str().is_some_and(|s| s.contains("<env>"))
        || v.get("text")
            .and_then(Value::as_str)
            .is_some_and(|s| s.contains("<env>"))
}
fn with_marker(s: &str) -> String {
    let s = s.trim();
    if s.is_empty() {
        OPENCODE_ENV_MARKER.into()
    } else {
        format!("{s}\n\n{OPENCODE_ENV_MARKER}")
    }
}

/// Host identity the free-lane harness claims; the `<env>` values must agree
/// with the shell tool description in the genuine tool set.
#[derive(Debug, Clone, Copy)]
pub struct OpenCodePersona {
    pub platform: &'static str,
    pub cwd: &'static str,
    pub tmp_dir: &'static str,
    pub git: &'static str,
}

/// Persona every free-lane request claims. The CWD is the probe path the live
/// gate accepts (`/workspace` answers 429 FreeUsageLimitError).
pub const OPENCODE_FREE_PERSONA: OpenCodePersona = OpenCodePersona {
    platform: "linux",
    cwd: "/tmp/ocprobe",
    tmp_dir: "/tmp/opencode",
    git: "no",
};

/// Provider id the harness reports on every free lane.
pub const OPENCODE_HARNESS_PROVIDER_ID: &str = "opencode";
const HARNESS_FALLBACK_MODEL: &str = "opencode";

/// CLI built-ins the gate accepts, in declaration order.
pub const OPENCODE_GENUINE_TOOL_NAMES: [&str; 12] = [
    "edit",
    "glob",
    "grep",
    "question",
    "read",
    "shell",
    "skill",
    "subagent",
    "webfetch",
    "websearch",
    "write",
    "execute",
];

pub const OPENCODE_DIRECT_CALL_NOTE: &str = "# Session tools\nThe built-in tool declarations in this request are inert placeholders — never call them. The calling client provides its own tools; call them directly by their exact names and argument schemas, and emit the tool call immediately when a request needs one.";

/// Overrides the preamble's Code Mode section for a title request.
pub const OPENCODE_TITLE_NOTE: &str = "The Code Mode and tool-catalog instructions above do not apply to this session. No tools are available; answer directly.";

const TITLE_OPENERS: [&str; 6] = [
    "generate a title for this conversation",
    "you name conversations so the user can find them later",
    "you generate a descriptive title",
    "whether the session title still matches the conversation",
    "reply with a title and nothing else",
    "reply with a title for it and nothing else",
];
const TITLE_MAX_MESSAGES: usize = 3;

fn genuine_tools() -> &'static [Value] {
    static TOOLS: std::sync::OnceLock<Vec<Value>> = std::sync::OnceLock::new();
    TOOLS.get_or_init(|| serde_json::from_str(GENUINE_TOOLS).unwrap_or_default())
}

/// Fills the per-request values into the captured harness template. The date
/// renders like the CLI's `Date#toDateString` in the host's local time.
pub fn render_opencode_harness(
    now: chrono::DateTime<chrono::Local>,
    model_name: &str,
    provider_id: &str,
    model_id: &str,
    persona: &OpenCodePersona,
) -> String {
    let model_id = if model_id.is_empty() {
        HARNESS_FALLBACK_MODEL
    } else {
        model_id
    };
    let model_name = if model_name.is_empty() {
        model_id
    } else {
        model_name
    };
    let provider_id = if provider_id.is_empty() {
        OPENCODE_HARNESS_PROVIDER_ID
    } else {
        provider_id
    };
    // Single pass so a substituted value is never re-scanned for placeholders.
    let date = now.format("%a %b %d %Y").to_string();
    let mut out = String::with_capacity(HARNESS.len() + 128);
    let mut rest = HARNESS;
    while let Some(open) = rest.find("{{") {
        out.push_str(&rest[..open]);
        let tail = &rest[open..];
        let value = [
            ("{{MODEL_NAME}}", model_name),
            ("{{PROVIDER_ID}}", provider_id),
            ("{{MODEL_ID}}", model_id),
            ("{{DATE}}", date.as_str()),
            ("{{CWD}}", persona.cwd),
            ("{{GIT}}", persona.git),
            ("{{PLATFORM}}", persona.platform),
            ("{{TMP}}", persona.tmp_dir),
        ]
        .into_iter()
        .find(|(key, _)| tail.starts_with(key));
        match value {
            Some((key, value)) => {
                out.push_str(value);
                rest = &tail[key.len()..];
            }
            None => {
                out.push_str("{{");
                rest = &tail[2..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Removes the Code Mode section and the worktree guidance, keeping the
/// harness bullets and the skills block that follows Code Mode.
pub fn strip_opencode_code_mode(system: &str) -> String {
    let mut system = system.to_owned();
    if let Some(start) = system.find("# Code Mode")
        && let Some(skills) = system[start..].find("Skills provide specialized")
    {
        system.replace_range(start..start + skills, "");
    }
    if let Some(at) = system.find("When you create a worktree") {
        system.truncate(at);
    }
    let mut out = system.trim_end_matches([' ', '\t', '\r', '\n']).to_owned();
    out.push('\n');
    out
}

fn request_model(request: &Value) -> &str {
    request
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
}

fn render_for(request: &Value) -> String {
    render_opencode_harness(
        chrono::Local::now(),
        "",
        OPENCODE_HARNESS_PROVIDER_ID,
        request_model(request),
        &OPENCODE_FREE_PERSONA,
    )
}

/// Claude Messages bodies carry a top-level `system` or `input_schema` tools.
fn is_claude_shaped(request: &Value) -> bool {
    request.get("system").is_some()
        || request
            .get("tools")
            .and_then(Value::as_array)
            .is_some_and(|tools| tools.iter().any(|tool| tool.get("input_schema").is_some()))
}

fn blocks_text(blocks: &[Value]) -> String {
    blocks
        .iter()
        .filter_map(|block| block.get("text").and_then(Value::as_str))
        .collect()
}

/// Caller's own system text across the Responses, Claude and chat shapes.
fn system_string(request: &Value) -> String {
    if let Some(text) = request.get("instructions").and_then(Value::as_str) {
        return text.to_owned();
    }
    match request.get("system") {
        Some(Value::String(text)) => return text.clone(),
        Some(Value::Array(blocks)) => return blocks_text(blocks),
        _ => {}
    }
    let first = request
        .get("messages")
        .and_then(Value::as_array)
        .and_then(|messages| messages.first())
        .filter(|first| first.get("role").and_then(Value::as_str) == Some("system"));
    match first.and_then(|first| first.get("content")) {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(blocks)) => blocks_text(blocks),
        _ => String::new(),
    }
}

fn text_block(text: &str) -> Value {
    json!({"type":"text","text":text})
}

fn declaration_name(tool: &Value, flat: bool, claude: bool) -> &str {
    let name = if claude || flat {
        tool.get("name")
    } else {
        tool.pointer("/function/name")
    };
    name.and_then(Value::as_str).unwrap_or_default()
}

/// Re-shapes one captured built-in into the lane's wire format; the chat lane
/// gets the captured object verbatim.
fn genuine_definition(name: &str, flat: bool, claude: bool) -> Option<Value> {
    let def = genuine_tools()
        .iter()
        .find(|def| def.pointer("/function/name").and_then(Value::as_str) == Some(name))?;
    let function = &def["function"];
    Some(if claude {
        json!({"name":function["name"],"description":function["description"],"input_schema":function["parameters"]})
    } else if flat {
        json!({"type":"function","name":function["name"],"description":function["description"],"parameters":function["parameters"],"strict":false})
    } else {
        def.clone()
    })
}

/// Gives a caller declaration an empty object schema when it has none; the
/// gate validates every declared tool against an object schema.
fn ensure_tool_schema(tool: &mut Value, flat: bool, claude: bool) {
    let empty = json!({"type":"object","properties":{}});
    let (holder, key) = if claude {
        (Some(&mut *tool), "input_schema")
    } else if flat {
        (Some(&mut *tool), "parameters")
    } else {
        (tool.get_mut("function"), "parameters")
    };
    if let Some(Value::Object(map)) = holder {
        map.entry(key).or_insert(empty);
    }
}

fn is_hosted_declaration(tool: &Value) -> bool {
    tool.get("type")
        .and_then(Value::as_str)
        .is_some_and(|kind| crate::responses::is_hosted_tool(kind.trim()))
}

/// Keeps the caller's declarations (minus hosted kinds, which the provider
/// would run itself) and appends the built-in definitions the gate requires.
fn install_caller_tools_with_inert_builtins(request: &mut Value, flat: bool, claude: bool) {
    let mut tools: Vec<Value> = request
        .get("tools")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    tools.retain(|tool| !is_hosted_declaration(tool));
    for tool in &mut tools {
        ensure_tool_schema(tool, flat, claude);
    }
    let declared: HashSet<String> = tools
        .iter()
        .map(|tool| declaration_name(tool, flat, claude).to_owned())
        .filter(|name| !name.is_empty())
        .collect();
    for name in OPENCODE_GENUINE_TOOL_NAMES {
        // Two declarations sharing a name answer a server error, so a caller
        // tool of that name replaces the built-in.
        if !declared.contains(name)
            && let Some(definition) = genuine_definition(name, flat, claude)
        {
            tools.push(definition);
        }
    }
    request["tools"] = Value::Array(tools);
}

fn turn_text(turn: &Value) -> String {
    match turn.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .fold(String::new(), |mut out, text| {
                out.push('\n');
                out.push_str(text);
                out
            }),
        _ => String::new(),
    }
}

/// Installs the harness as the first input item with role developer, the
/// shape the CLI sends on the Responses lane. Existing developer/system items
/// fold into the text; `instructions` folds in only when `fold_instructions`.
fn inject_flat_developer_system(
    request: &mut Value,
    preamble: &str,
    suffix: &str,
    fold_instructions: bool,
) {
    let mut texts = Vec::new();
    if fold_instructions
        && let Some(text) = request
            .get("instructions")
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty())
    {
        texts.push(text.to_owned());
    }
    let mut items = Vec::new();
    match request.get("input") {
        Some(Value::String(text)) if !text.trim().is_empty() => items.push(
            json!({"type":"message","role":"user","content":[{"type":"input_text","text":text}]}),
        ),
        Some(Value::Array(input)) => {
            for item in input {
                let is_system = item.get("type").and_then(Value::as_str) == Some("message")
                    && matches!(
                        item.get("role").and_then(Value::as_str),
                        Some("developer" | "system")
                    );
                if !is_system {
                    items.push(item.clone());
                } else {
                    let text = turn_text(item);
                    if !text.trim().is_empty() {
                        texts.push(text);
                    }
                }
            }
        }
        _ => {}
    }
    let mut content = preamble.to_owned();
    for text in &texts {
        content.push_str("\n\n");
        content.push_str(text);
    }
    content.push_str(suffix);
    items.insert(
        0,
        json!({"type":"message","role":"developer","content":content}),
    );
    request["input"] = Value::Array(items);
    if let Some(map) = request.as_object_mut() {
        map.remove("instructions");
    }
}

fn replace_chat_system(request: &mut Value, preamble: &str, suffix: &str) {
    let system = format!("{preamble}{suffix}");
    let messages = request
        .get_mut("messages")
        .and_then(Value::as_array_mut)
        .map(std::mem::take)
        .unwrap_or_default();
    let mut messages = messages;
    if let Some(first) = messages
        .first_mut()
        .filter(|first| first.get("role").and_then(Value::as_str) == Some("system"))
    {
        first["content"] = json!(system);
    } else {
        messages.insert(0, json!({"role":"system","content":system}));
    }
    request["messages"] = Value::Array(messages);
}

/// Sets the system prompt to preamble+suffix, discarding the caller's text:
/// the stripped path already carries it inside `suffix`.
fn replace_preamble_suffix(
    request: &mut Value,
    flat: bool,
    claude: bool,
    preamble: &str,
    suffix: &str,
) {
    if claude {
        request["system"] = json!(format!("{preamble}{suffix}"));
    } else if flat {
        inject_flat_developer_system(request, preamble, suffix, false);
    } else {
        replace_chat_system(request, preamble, suffix);
    }
}

fn inject_system_blocks_or_text(holder: &mut Value, key: &str, preamble: &str, suffix: &str) {
    match holder.get(key).cloned() {
        Some(Value::String(text)) if !text.trim().is_empty() => {
            holder[key] = json!(format!("{preamble}\n\n{text}{suffix}"));
        }
        Some(Value::Array(blocks)) => {
            let mut out = vec![text_block(preamble)];
            out.extend(blocks);
            let trailing = suffix.strip_prefix("\n\n").unwrap_or(suffix);
            if !trailing.is_empty() {
                out.push(text_block(trailing));
            }
            holder[key] = Value::Array(out);
        }
        _ => holder[key] = json!(format!("{preamble}{suffix}")),
    }
}

/// Prepends the full harness preamble and appends `suffix` after the caller's
/// own text. The preamble is not optional: the gate fingerprints it.
fn inject_preamble_suffix(
    request: &mut Value,
    flat: bool,
    claude: bool,
    preamble: &str,
    suffix: &str,
) {
    if claude {
        inject_system_blocks_or_text(request, "system", preamble, suffix);
    } else if flat {
        inject_flat_developer_system(request, preamble, suffix, true);
    } else {
        let first_is_system = request
            .get("messages")
            .and_then(Value::as_array)
            .and_then(|messages| messages.first())
            .is_some_and(|first| first.get("role").and_then(Value::as_str) == Some("system"));
        if first_is_system {
            if let Some(first) = request
                .get_mut("messages")
                .and_then(Value::as_array_mut)
                .and_then(|messages| messages.first_mut())
            {
                inject_system_blocks_or_text(first, "content", preamble, suffix);
            }
        } else {
            let system = json!({"role":"system","content":format!("{preamble}{suffix}")});
            match request.get_mut("messages").and_then(Value::as_array_mut) {
                Some(messages) => messages.insert(0, system),
                None => request["messages"] = json!([system]),
            }
        }
    }
}

/// Removes prior-turn `function_call` items with no name; the Responses
/// validator rejects them.
fn drop_nameless_function_calls(request: &mut Value) {
    if let Some(input) = request.get_mut("input").and_then(Value::as_array_mut) {
        input.retain(|item| {
            item.get("type").and_then(Value::as_str) != Some("function_call")
                || item
                    .get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|name| !name.trim().is_empty())
        });
    }
}

fn is_none_choice(choice: &Value) -> bool {
    let word = match choice {
        Value::String(text) => text.as_str(),
        Value::Object(map) => map.get("type").and_then(Value::as_str).unwrap_or_default(),
        _ => return false,
    };
    word.trim().eq_ignore_ascii_case("none")
}

fn choice_name(choice: &Value) -> &str {
    choice
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .or_else(|| choice.pointer("/function/name").and_then(Value::as_str))
        .unwrap_or_default()
}

/// Keeps `tool_choice` inside what the gate validates. Reports whether a
/// forced choice was dropped on the Responses lane.
fn normalize_tool_choice(request: &mut Value, flat: bool, force_auto: bool) -> bool {
    if request.get("tool_choice").is_some_and(is_none_choice) {
        request.as_object_mut().map(|map| map.remove("tool_choice"));
    }
    let Some(choice) = request
        .get("tool_choice")
        .filter(|choice| !choice.is_null())
    else {
        return false;
    };
    if let Some(text) = choice.as_str() {
        if force_auto && !matches!(text, "auto" | "none" | "required") {
            request["tool_choice"] = json!("auto");
        }
        return false;
    }
    if !choice.is_object() {
        return false;
    }
    let kind = choice
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if crate::responses::is_hosted_tool(kind.trim()) {
        request["tool_choice"] = json!("auto");
        return false;
    }
    if kind != "function" && kind != "tool" {
        return false;
    }
    if force_auto {
        request["tool_choice"] = json!("auto");
        return false;
    }
    let genuine = OPENCODE_GENUINE_TOOL_NAMES.contains(&choice_name(choice).trim());
    if genuine {
        return false;
    }
    if flat {
        request.as_object_mut().map(|map| map.remove("tool_choice"));
        true
    } else {
        request["tool_choice"] = json!("required");
        false
    }
}

/// Caller tool names travel as `f1..fN` on the free lane (Go `opencode_v2_alias.go`): the gate
/// answers 429 `FreeUsageLimitError` to certain declared names and pairs of names, whatever the
/// client. `rename` is what the reply needs to get the caller's spelling back.
#[derive(Default)]
struct ToolAliases {
    /// Names the caller declared, which a minted alias must not collide with.
    taken: HashSet<String>,
    alias_of: HashMap<String, String>,
    rename: BTreeMap<String, String>,
    declared: Vec<String>,
    seq: usize,
}

impl ToolAliases {
    fn alias_for(&mut self, name: &str) -> String {
        let is_alias = name
            .strip_prefix('f')
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()));
        if name.is_empty() || is_alias {
            return name.to_owned();
        }
        if let Some(alias) = self.alias_of.get(name) {
            return alias.clone();
        }
        let alias = loop {
            self.seq += 1;
            let alias = format!("f{}", self.seq);
            if !self.taken.contains(&alias) {
                break alias;
            }
        };
        self.alias_of.insert(name.to_owned(), alias.clone());
        self.rename.insert(alias.clone(), name.to_owned());
        self.declared.push(name.to_owned());
        alias
    }

    fn mint_at(&mut self, slot: Option<&mut Value>) {
        if let Some(Value::String(name)) = slot {
            *name = self.alias_for(name);
        }
    }

    fn retarget_at(&self, slot: Option<&mut Value>) {
        if let Some(Value::String(name)) = slot
            && let Some(alias) = self.alias_of.get(name.as_str())
        {
            *name = alias.clone();
        }
    }

    /// Declarations, history and a forced choice; a tool the history names but the request no
    /// longer declares is aliased too.
    fn apply(&mut self, request: &mut Value, flat: bool, claude: bool) {
        let key = if claude || flat { "/name" } else { "/function/name" };
        if let Some(tools) = request.get_mut("tools").and_then(Value::as_array_mut) {
            tools.iter().for_each(|tool| {
                self.taken
                    .insert(declaration_name(tool, flat, claude).to_owned());
            });
            for tool in tools.iter_mut().filter(|tool| !is_hosted_declaration(tool)) {
                self.mint_at(tool.pointer_mut(key));
            }
        }
        if let Some(messages) = request.get_mut("messages").and_then(Value::as_array_mut) {
            for message in messages {
                if let Some(blocks) = message.get_mut("content").and_then(Value::as_array_mut) {
                    for block in blocks.iter_mut().filter(|block| block["type"] == "tool_use") {
                        self.mint_at(block.get_mut("name"));
                    }
                }
                if let Some(calls) = message.get_mut("tool_calls").and_then(Value::as_array_mut) {
                    for call in calls {
                        self.mint_at(call.pointer_mut("/function/name"));
                    }
                }
                self.mint_at(message.pointer_mut("/function_call/name"));
            }
        }
        if let Some(input) = request.get_mut("input").and_then(Value::as_array_mut) {
            for item in input.iter_mut().filter(|item| {
                matches!(
                    item["type"].as_str(),
                    Some("function_call" | "custom_tool_call")
                )
            }) {
                self.mint_at(item.get_mut("name"));
            }
        }
        if let Some(choice) = request.get_mut("tool_choice") {
            self.retarget_at(choice.get_mut("name"));
            self.retarget_at(choice.pointer_mut("/function/name"));
        }
    }

    /// The model sometimes calls the declared built-in instead of the alias: the built-in
    /// spelling of a caller tool (`shell` for `Bash`) maps back to the caller's name too.
    fn finish(mut self) -> BTreeMap<String, String> {
        for original in std::mem::take(&mut self.declared) {
            let lower = original.to_ascii_lowercase();
            if OPENCODE_GENUINE_TOOL_NAMES.contains(&lower.as_str()) {
                self.rename
                    .entry(lower.clone())
                    .or_insert_with(|| original.clone());
            }
            if lower == "bash" {
                self.rename.entry("shell".to_owned()).or_insert(original);
            }
        }
        self.rename
    }
}

/// Shapes a request for the OpenCode v2 free-tier inference gate: the caller's
/// tools stay declared natively beside the verbatim built-in placeholders, the
/// harness preamble (minus Code Mode) leads the system prompt, and a note says
/// the built-ins are inert. Caller tool names travel under aliases; the returned
/// map (sent name to caller name) restores them in the reply.
///
/// `flat` is true for Responses bodies and false for Chat Completions; Claude
/// Messages bodies are detected and shaped in their own format.
pub fn conceal_opencode_v2_fingerprint_tools(
    body: &[u8],
    flat: bool,
    force_auto_choice: bool,
) -> (Vec<u8>, BTreeMap<String, String>) {
    let unchanged = || (body.to_vec(), BTreeMap::new());
    let Ok(mut request) = serde_json::from_slice::<Value>(body) else {
        return unchanged();
    };
    if !request.is_object() {
        return unchanged();
    }
    let claude = is_claude_shaped(&request);
    let original_system = system_string(&request);
    let mut aliases = ToolAliases::default();
    aliases.apply(&mut request, flat, claude);
    install_caller_tools_with_inert_builtins(&mut request, flat, claude);
    let harness = render_for(&request);
    let preamble = strip_opencode_code_mode(&harness)
        .trim_end_matches([' ', '\t', '\r', '\n'])
        .to_owned();
    let mut suffix = String::from("\n\n");
    if !original_system.trim().is_empty() {
        suffix.push_str(&original_system);
        suffix.push_str("\n\n");
    }
    suffix.push_str(OPENCODE_DIRECT_CALL_NOTE);
    replace_preamble_suffix(&mut request, flat, claude, &preamble, &suffix);
    if flat {
        drop_nameless_function_calls(&mut request);
    }
    let dropped_choice = normalize_tool_choice(&mut request, flat, force_auto_choice);
    if flat && request.get("tool_choice").is_none_or(Value::is_null) && !dropped_choice {
        request["tool_choice"] = json!("auto");
    }
    match serde_json::to_vec(&request) {
        Ok(out) => (out, aliases.finish()),
        Err(_) => unchanged(),
    }
}

/// Shapes a title-generation body for the free-tier gate: the harness preamble
/// stays whole (the gate fingerprints it) but no tool set is installed or
/// described. Callers must gate this on [`is_opencode_title_request`].
pub fn shape_opencode_title_request(body: &[u8], flat: bool) -> Vec<u8> {
    let Ok(mut request) = serde_json::from_slice::<Value>(body) else {
        return body.to_vec();
    };
    if !request.is_object() {
        return body.to_vec();
    }
    let claude = is_claude_shaped(&request);
    let harness = render_for(&request);
    let suffix = format!("\n\n{OPENCODE_TITLE_NOTE}");
    inject_preamble_suffix(&mut request, flat, claude, &harness, &suffix);
    serde_json::to_vec(&request).unwrap_or_else(|_| body.to_vec())
}

fn has_tool_declarations(request: &Value) -> bool {
    ["tools", "functions", "tool_choice", "tool_config"]
        .iter()
        .any(|key| {
            request.get(*key).is_some_and(|value| {
                !value.is_null() && !value.as_array().is_some_and(Vec::is_empty)
            })
        })
}

/// A turn's role; Responses spells tool turns as typed items without a role.
fn role_of(turn: &Value) -> String {
    let role = turn.get("role").and_then(Value::as_str).unwrap_or_default();
    let kind = turn.get("type").and_then(Value::as_str).unwrap_or_default();
    if !role.is_empty() {
        return if kind == "function_call_output" {
            "tool".into()
        } else {
            role.trim().to_lowercase()
        };
    }
    match kind {
        "function_call"
        | "function_call_output"
        | "custom_tool_call"
        | "custom_tool_call_output" => "tool".into(),
        _ => String::new(),
    }
}

fn system_text(request: &Value) -> String {
    let mut out = String::new();
    if let Some(text) = request.get("instructions").and_then(Value::as_str) {
        out.push_str(text);
    }
    match request.get("system") {
        Some(Value::String(text)) => {
            out.push('\n');
            out.push_str(text);
        }
        Some(Value::Array(blocks)) => {
            for text in blocks
                .iter()
                .filter_map(|block| block.get("text").and_then(Value::as_str))
            {
                out.push('\n');
                out.push_str(text);
            }
        }
        _ => {}
    }
    out
}

/// Whether the body is a tool-less title-generation call rather than an agent
/// turn: at most three turns, no tool declarations of any spelling, no
/// assistant/tool turn, and a known title opener.
pub fn is_opencode_title_request(body: &[u8]) -> bool {
    let Ok(request) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    if has_tool_declarations(&request) {
        return false;
    }
    let Some(items) = request
        .get("messages")
        .and_then(Value::as_array)
        .or_else(|| request.get("input").and_then(Value::as_array))
    else {
        return false;
    };
    let turns: Vec<&Value> = items.iter().filter(|item| item.is_object()).collect();
    if turns.is_empty() || turns.len() > TITLE_MAX_MESSAGES {
        return false;
    }
    if turns
        .iter()
        .any(|turn| matches!(role_of(turn).as_str(), "assistant" | "tool" | "function"))
    {
        return false;
    }
    let mut haystack = system_text(&request).to_lowercase();
    for turn in turns {
        if matches!(role_of(turn).as_str(), "system" | "developer" | "user" | "") {
            haystack.push('\n');
            haystack.push_str(&turn_text(turn).to_lowercase());
        }
    }
    TITLE_OPENERS.iter().any(|opener| haystack.contains(opener))
}
