//! Claude Code-specific request conventions that do not depend on transport state.

use std::sync::LazyLock;

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

pub use super::claude_beta::{
    BetaOptions, ClientFingerprint, Detection, detect_claude_code_request, fingerprint_headers,
    select_betas,
};
pub use super::claude_error::{
    ClaudeParking, ClaudeVerdict, classify_claude_error, is_unified_rate_limit_rejection,
    parking_for,
};
pub use super::claude_tools::cloak_tools;

const BILLING_PREFIX: &str = "x-anthropic-billing-header:";
const CCH_PLACEHOLDER: &str = "cch=00000;";
const IDENTITY_PROMPT: &str = "You are Claude Code, Anthropic's official CLI for Claude.";

/// Go `canonicalClaudeModel`: lower-case id without a trailing `[...]` tag or a route prefix.
pub(crate) fn canonical_claude_model(model: &str) -> String {
    let lower = model.trim().to_lowercase();
    let mut canonical = lower.as_str();
    if let Some(inner) = canonical.strip_suffix(']') {
        let from = inner.rfind(']').map_or(0, |index| index + 1);
        if let Some(open) = inner[from..].find('[') {
            canonical = &inner[..from + open];
        }
    }
    canonical.rsplit('/').next().unwrap_or(canonical).to_owned()
}

/// Go `sanitizeClaudeRequestParams`: drops the parameter combinations Anthropic answers with
/// HTTP 400 (a forced tool_choice while thinking is on, the deprecated top_k, top_p next to
/// temperature or low while thinking).
pub fn sanitize_request_params(request: &mut Value, provider: &str) {
    let Some(object) = request.as_object_mut() else {
        return;
    };
    let thinking_active = |object: &Map<String, Value>| {
        matches!(
            object
                .get("thinking")
                .and_then(|thinking| thinking.get("type"))
                .and_then(Value::as_str),
            Some("enabled" | "adaptive")
        )
    };
    let model = canonical_claude_model(
        object
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    );
    let caps = busbar_providers::caps::get_capabilities_for_model(provider, &model);
    let forced = match object.get("tool_choice") {
        Some(Value::String(choice)) => choice == "any",
        Some(Value::Object(choice)) => matches!(
            choice.get("type").and_then(Value::as_str),
            Some("any" | "tool")
        ),
        _ => false,
    };
    if forced && (!caps.can_force_tool_choice() || thinking_active(object)) {
        if !caps.can_force_tool_choice() || !caps.can_disable_thinking() {
            let mut auto = serde_json::json!({"type": "auto"});
            if let Some(parallel) = object
                .get("tool_choice")
                .and_then(|choice| choice.get("disable_parallel_tool_use"))
            {
                auto["disable_parallel_tool_use"] = parallel.clone();
            }
            object.insert("tool_choice".into(), auto);
        } else {
            object.remove("thinking");
            if let Some(config) = object
                .get_mut("output_config")
                .and_then(Value::as_object_mut)
                && config.remove("effort").is_some()
                && config.is_empty()
            {
                object.remove("output_config");
            }
        }
    }
    object.remove("top_k");
    if let Some(top_p) = object.get("top_p") {
        let low = top_p.as_f64().is_none_or(|value| value < 0.95);
        let temperature = object.get("temperature").is_some_and(|value| !value.is_null());
        if (thinking_active(object) && low) || temperature {
            object.remove("top_p");
        }
    }
}

/// Lets the model choose where it takes no forced tool, in the form a Messages body has.
pub fn downgrade_forced_tool_choice(request: &mut Value) {
    if let Some(choice) = request.get_mut("tool_choice").and_then(Value::as_object_mut)
        && matches!(choice.get("type").and_then(Value::as_str), Some("any" | "tool"))
    {
        choice.insert("type".into(), "auto".into());
        choice.remove("name");
    }
}

/// Compact-model override header. Only honored for a Claude Code compaction turn.
pub const COMPACT_MODEL_HEADER: &str = "x-busbar-compact-model";
/// Claude Code marker identifying compaction requests.
pub const COMPACTION_MARKER_HEADER: &str = "x-claude-code-compaction";
/// Request-class header used to reject non-compaction turns.
pub const REQUEST_CLASS_HEADER: &str = "x-claude-code-request-class";
const MAX_COMPACT_MODEL_LEN: usize = 512;

/// Validate compact routing target; rejects control bytes and comma-separated ambiguity.
pub fn valid_compact_model(model: &str) -> bool {
    if model.is_empty() || model.len() > MAX_COMPACT_MODEL_LEN || model.contains(',') {
        return false;
    }
    if !model.bytes().all(|byte| (0x20..=0x7e).contains(&byte)) {
        return false;
    }
    let trimmed = model.trim();
    let bare = trimmed.strip_suffix("[1m]").unwrap_or(trimmed).trim();
    !bare.is_empty()
}

/// Go `stripModelContextMarker`: the trailing `[1m]` Claude Code appends for the 1M-context beta is
/// a client-side annotation, not part of the model id.
pub fn strip_context_marker(model: &str) -> String {
    let trimmed = model.trim();
    match trimmed.len().checked_sub(4).and_then(|cut| trimmed.get(cut..)) {
        Some(tail) if tail.eq_ignore_ascii_case("[1m]") => trimmed[..trimmed.len() - 4].trim().to_owned(),
        _ => model.to_owned(),
    }
}

/// Return the requested compact model only when request explicitly identifies a valid compaction turn.
pub fn compact_model(model: &str, marker: &str, request_class: &str) -> Option<String> {
    let model = model.trim();
    if !valid_compact_model(model) {
        return None;
    }
    if !matches!(
        marker.trim().to_ascii_lowercase().as_str(),
        "auto" | "manual" | "reactive"
    ) {
        return None;
    }
    let class = request_class.trim();
    if !class.is_empty() && !class.eq_ignore_ascii_case("compaction") {
        return None;
    }
    Some(model.to_owned())
}

/// The billing text of a request: a system block, the system string or the legacy top-level key
/// (Go `findClaudeBillingText`).
pub(crate) fn find_billing_text(request: &Value) -> Option<&str> {
    let billing = |text: &str| text.starts_with(BILLING_PREFIX);
    let from_blocks = request
        .get("system")
        .and_then(Value::as_array)
        .and_then(|blocks| {
            blocks
                .iter()
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .find(|text| billing(text))
        });
    from_blocks
        .or_else(|| request.get("system").and_then(Value::as_str).filter(|text| billing(text)))
        .or_else(|| {
            request
                .get("x-anthropic-billing-header")
                .and_then(Value::as_str)
                .filter(|text| billing(text))
        })
}

fn set_billing_text(request: &mut Value, text: &str) {
    let billing = |value: &Value| {
        value
            .as_str()
            .is_some_and(|candidate| candidate.starts_with(BILLING_PREFIX))
    };
    if let Some(blocks) = request.get_mut("system").and_then(Value::as_array_mut) {
        if let Some(block) = blocks
            .iter_mut()
            .find(|block| block.get("text").is_some_and(billing))
        {
            block["text"] = Value::String(text.to_owned());
        }
        return;
    }
    if request.get("system").is_some_and(billing) {
        request["system"] = Value::String(text.to_owned());
    } else if request.get("x-anthropic-billing-header").is_some_and(billing) {
        request["x-anthropic-billing-header"] = Value::String(text.to_owned());
    }
}

/// Removes any billing text so the gateway always rebuilds it from the current fingerprint (Go
/// `stripClaudeBillingBlock`).
fn strip_billing_block(request: &mut Value) {
    let Some(object) = request.as_object_mut() else {
        return;
    };
    let billing = |value: &Value| {
        value
            .as_str()
            .is_some_and(|candidate| candidate.starts_with(BILLING_PREFIX))
    };
    match object.get_mut("system") {
        Some(Value::Array(blocks)) => {
            let before = blocks.len();
            blocks.retain(|block| !block.get("text").is_some_and(billing));
            if blocks.is_empty() && before > 0 {
                object.remove("system");
            }
        }
        Some(text) if billing(text) => {
            object.remove("system");
        }
        _ => {}
    }
    if object.get("x-anthropic-billing-header").is_some_and(billing) {
        object.remove("x-anthropic-billing-header");
    }
}

/// Go `systemHasClaudeIdentity`.
fn has_identity(system: Option<&Value>) -> bool {
    let named = |text: &str| text.contains("You are Claude Code") || text.contains("Claude Agent SDK");
    match system {
        Some(Value::String(text)) => named(text),
        Some(Value::Array(blocks)) => blocks.iter().any(|block| {
            block
                .get("text")
                .and_then(Value::as_str)
                .is_some_and(|text| !text.is_empty() && !text.starts_with(BILLING_PREFIX) && named(text))
        }),
        _ => false,
    }
}

/// Go `prependClaudeSystemBlock`: a text block at the head of `system`, keeping what the client sent.
fn prepend_system_block(request: &mut Map<String, Value>, text: &str) {
    let block = serde_json::json!({"type": "text", "text": text});
    let system = match request.remove("system") {
        Some(Value::Array(mut blocks)) => {
            blocks.insert(0, block);
            blocks
        }
        Some(Value::String(existing)) if !existing.trim().is_empty() => {
            vec![block, serde_json::json!({"type": "text", "text": existing})]
        }
        _ => vec![block],
    };
    request.insert("system".into(), Value::Array(system));
}

/// Derive stable UUID-v4-shaped identifier from account-local seed.
pub fn derive_uuid(seed: &str) -> String {
    let digest = Sha256::digest(seed.as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    let variant = ((bytes[8] >> 4) & 0x03) | 0x08;
    bytes[8] = (variant << 4) | (bytes[8] & 0x0f);
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    )
}

/// Stable Claude account/device identity bound to the connection, not access token.
pub fn connection_identity(api_key: &str, connection_id: &str) -> (String, String) {
    let seed = if connection_id.is_empty() {
        api_key
    } else {
        connection_id
    };
    let device = Sha256::digest(format!("claude-device:{seed}").as_bytes());
    let device_id = device.iter().map(|byte| format!("{byte:02x}")).collect();
    (device_id, derive_uuid(&format!("claude-account:{seed}")))
}

/// Find first user-turn textual content, preferring text outside harness reminder blocks.
pub fn first_user_message_text(request: &Value) -> String {
    let Some(messages) = request.get("messages").and_then(Value::as_array) else {
        return String::new();
    };
    for message in messages {
        if message.get("role").and_then(Value::as_str) != Some("user") {
            continue;
        }
        if let Some(text) = message.get("content").and_then(Value::as_str) {
            return text.to_owned();
        }
        if let Some(blocks) = message.get("content").and_then(Value::as_array) {
            let mut fallback = None;
            for block in blocks {
                if block.get("type").and_then(Value::as_str) != Some("text") {
                    continue;
                }
                let Some(text) = block.get("text").and_then(Value::as_str) else {
                    continue;
                };
                fallback.get_or_insert(text);
                if !text.trim_start().starts_with("<system-reminder>") {
                    return text.to_owned();
                }
            }
            return fallback.unwrap_or_default().to_owned();
        }
    }
    String::new()
}

/// Go `computeClaudeBuildHash`: `SHA256(salt + text[4] + text[7] + text[20] + version)[:3]`, `0x30`
/// standing in past the end. Go indexes the UTF-8 bytes of the text and hashes the sampled bytes
/// raw, and so does this; the JS CLI samples UTF-16 units, which only differs for non-ASCII text
/// in the first 21 positions.
pub fn build_hash(message: &str, version: &str) -> String {
    let bytes = message.as_bytes();
    let mut digest = Sha256::new();
    digest.update(b"59cf53e54c78");
    for position in [4, 7, 20] {
        digest.update([bytes.get(position).copied().unwrap_or(b'0')]);
    }
    digest.update(version.as_bytes());
    hex::encode(digest.finalize())[..3].to_owned()
}

/// xxHash64 for Claude billing content hashes.
pub fn xxhash64(data: &[u8], seed: u64) -> u64 {
    const P1: u64 = 0x9E3779B185EBCA87;
    const P2: u64 = 0xC2B2AE3D27D4EB4F;
    const P3: u64 = 0x165667B19E3779F9;
    const P4: u64 = 0x85EBCA77C2B2AE63;
    const P5: u64 = 0x27D4EB2F165667C5;
    fn round(acc: u64, input: u64) -> u64 {
        (acc.wrapping_add(input.wrapping_mul(P2)))
            .rotate_left(31)
            .wrapping_mul(P1)
    }
    fn read64(data: &[u8], index: usize) -> u64 {
        u64::from_le_bytes(data[index..index + 8].try_into().unwrap_or([0; 8]))
    }
    fn read32(data: &[u8], index: usize) -> u64 {
        u64::from(u32::from_le_bytes(
            data[index..index + 4].try_into().unwrap_or([0; 4]),
        ))
    }
    let mut index = 0;
    let mut hash;
    if data.len() >= 32 {
        let (mut v1, mut v2, mut v3, mut v4) = (
            seed.wrapping_add(P1).wrapping_add(P2),
            seed.wrapping_add(P2),
            seed,
            seed.wrapping_sub(P1),
        );
        while index <= data.len() - 32 {
            v1 = round(v1, read64(data, index));
            v2 = round(v2, read64(data, index + 8));
            v3 = round(v3, read64(data, index + 16));
            v4 = round(v4, read64(data, index + 24));
            index += 32;
        }
        hash = v1
            .rotate_left(1)
            .wrapping_add(v2.rotate_left(7))
            .wrapping_add(v3.rotate_left(12))
            .wrapping_add(v4.rotate_left(18));
        for value in [v1, v2, v3, v4] {
            hash = (hash ^ round(0, value)).wrapping_mul(P1).wrapping_add(P4);
        }
    } else {
        hash = seed.wrapping_add(P5);
    }
    hash = hash.wrapping_add(data.len() as u64);
    while index + 8 <= data.len() {
        hash = (hash ^ round(0, read64(data, index)))
            .rotate_left(27)
            .wrapping_mul(P1)
            .wrapping_add(P4);
        index += 8;
    }
    if index + 4 <= data.len() {
        hash = (hash ^ read32(data, index).wrapping_mul(P1))
            .rotate_left(23)
            .wrapping_mul(P2)
            .wrapping_add(P3);
        index += 4;
    }
    while index < data.len() {
        hash = (hash ^ u64::from(data[index]).wrapping_mul(P5))
            .rotate_left(11)
            .wrapping_mul(P1);
        index += 1;
    }
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(P2);
    hash ^= hash >> 29;
    hash = hash.wrapping_mul(P3);
    hash ^ (hash >> 32)
}

static MODEL_VIEW: LazyLock<regex::bytes::Regex> =
    LazyLock::new(|| regex::bytes::Regex::new(r#""model":"[^"]*""#).expect("model view regex"));
static MAX_TOKENS_VIEW: LazyLock<regex::bytes::Regex> = LazyLock::new(|| {
    regex::bytes::Regex::new(r#""max_tokens":\d+,|,?"max_tokens":\d+"#).expect("max_tokens view regex")
});
static CCH: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"\bcch=[0-9a-f]{5};").expect("cch regex"));
static ENTRYPOINT: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"cc_entrypoint=[^;]+;").expect("entrypoint regex"));

/// Go `computeClaudeCCH`: xxHash64 of the serialized body with model strings emptied and
/// `max_tokens` members removed, the low 20 bits as five hex characters. The caller passes the
/// bytes that go on the wire, with the billing placeholder still in place.
pub fn compute_cch(body: &[u8]) -> String {
    let view = MODEL_VIEW.replace_all(body, &br#""model":"""#[..]);
    let view = MAX_TOKENS_VIEW.replace_all(&view, &b""[..]);
    format!("{:05x}", xxhash64(&view, 0x4D659218E32A3268) & 0xFFFFF)
}

/// Hash of a request value as it serializes.
pub fn content_hash(payload: &Value) -> String {
    compute_cch(&serde_json::to_vec(payload).unwrap_or_default())
}

/// Replaces the billing block's `cch` with the hash of the body as it serializes now, so the
/// signature covers the bytes `serde_json` writes next (Go `signClaudeBilling`). Reports whether a
/// billing block was found.
pub fn sign_billing(request: &mut Value) -> bool {
    let Some(billing) = find_billing_text(request) else {
        return false;
    };
    let placeholder = if billing.contains(CCH_PLACEHOLDER) {
        billing.to_owned()
    } else if CCH.is_match(billing) {
        CCH.replace_all(billing, CCH_PLACEHOLDER).into_owned()
    } else if let Some(entrypoint) = ENTRYPOINT.find(billing) {
        let mut text = billing.to_owned();
        text.insert_str(entrypoint.end(), &format!(" {CCH_PLACEHOLDER}"));
        text
    } else {
        return false;
    };
    set_billing_text(request, &placeholder);
    let signature = content_hash(request);
    set_billing_text(
        request,
        &placeholder.replacen(CCH_PLACEHOLDER, &format!("cch={signature};"), 1),
    );
    true
}

/// Build the Claude Code billing header for request body; signature is added after all body shaping.
pub fn billing_text(request: &Value, version: &str) -> String {
    format!(
        "x-anthropic-billing-header: cc_version={}.{}; cc_entrypoint=cli; cch=00000;",
        version,
        build_hash(&first_user_message_text(request), version)
    )
}

/// Go `cleanClaudeSessionID`: the CLI's `claude:` prefix and surrounding space stripped.
fn clean_session_id(session: &str) -> &str {
    session
        .get(..7)
        .filter(|prefix| prefix.eq_ignore_ascii_case("claude:"))
        .map_or(session, |_| &session[7..])
        .trim()
}

/// Rebuilds `metadata.user_id` from the connection identity (Go `rebuildClaudeUserID`): the
/// client's own session when it sent a UUID, the gateway key otherwise, and the client's
/// `parent_session_id` when it carried one.
fn rebuild_user_id(
    request: &mut Value,
    api_key: &str,
    session_id: &str,
    connection_id: &str,
    account_uuid: Option<&str>,
) {
    let (device_id, derived_account) = connection_identity(api_key, connection_id);
    let user_id = request
        .pointer("/metadata/user_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let parent = user_id
        .starts_with('{')
        .then(|| serde_json::from_str::<Value>(user_id).ok())
        .flatten()
        .and_then(|existing| {
            existing
                .get("parent_session_id")
                .and_then(Value::as_str)
                .filter(|parent| is_lower_uuid(parent))
                .map(str::to_owned)
        });
    let client_session = extract_session_id_from_user_id(user_id);
    let resolved = if is_lower_uuid(&client_session) {
        client_session
    } else {
        clean_session_id(session_id).to_owned()
    };
    let mut identity = serde_json::json!({
        "device_id": device_id,
        "account_uuid": account_uuid.unwrap_or(&derived_account),
        "session_id": session_uuid(&resolved),
    });
    if let Some(parent) = parent {
        identity["parent_session_id"] = Value::String(parent);
    }
    if !request.get("metadata").is_some_and(Value::is_object) {
        request["metadata"] = Value::Object(Map::new());
    }
    request["metadata"]["user_id"] = Value::String(identity.to_string());
}

/// Shapes a Claude Messages body as Claude Code would (Go `applyClaudeCloaking`): any gateway billing
/// block is replaced, the identity line is present and `metadata.user_id` is rebuilt from the
/// connection identity. The billing `cch` stays a placeholder until the final body is signed.
/// `account_uuid` is the real profile uuid when the lookup has one.
pub fn cloak_request(
    request: &mut Value,
    access_token: &str,
    session_id: &str,
    connection_id: &str,
    version: &str,
    account_uuid: Option<&str>,
) {
    if !request.is_object() {
        return;
    }
    strip_billing_block(request);
    let billing = billing_text(request, version);
    if let Some(object) = request.as_object_mut() {
        if !has_identity(object.get("system")) {
            prepend_system_block(object, IDENTITY_PROMPT);
        }
        prepend_system_block(object, &billing);
    }
    rebuild_user_id(request, access_token, session_id, connection_id, account_uuid);
}

fn extract_session_id(value: &str) -> Option<String> {
    let session = if value.starts_with('{') {
        let parsed = serde_json::from_str::<Value>(value).ok()?;
        clean_session_id(parsed.get("session_id").and_then(Value::as_str)?).to_owned()
    } else {
        clean_session_id(value).to_owned()
    };
    (!session.is_empty()).then_some(session)
}

/// Read session ID from the Claude Code `metadata.user_id` string or a bare ID.
pub fn extract_session_id_from_user_id(value: &str) -> String {
    extract_session_id(value).unwrap_or_default()
}

/// Go `claudeSessionUUID`: a real UUID is kept, a gateway key is derived deterministically and an
/// empty key becomes a random one.
pub fn session_uuid(session_id: &str) -> String {
    let session = clean_session_id(session_id);
    if session.is_empty() {
        return uuid::Uuid::new_v4().to_string();
    }
    if is_lower_uuid(session) {
        return session.to_owned();
    }
    derive_uuid(&format!("claude-session:{session}"))
}

/// Go `claudeUUIDRE`: lower-case hex only.
pub(crate) fn is_lower_uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                matches!(byte, b'0'..=b'9' | b'a'..=b'f')
            }
        })
}

/// The session the cloak wrote into `metadata.user_id`, for `x-claude-code-session-id` (Go
/// `claudeSessionIDFromBody`): an explicit `metadata.session_id` wins.
fn body_session_id(request: &Value) -> String {
    let metadata = request.get("metadata");
    if let Some(session) = metadata
        .and_then(|metadata| metadata.get("session_id"))
        .and_then(Value::as_str)
        .filter(|session| !session.is_empty())
    {
        return session.to_owned();
    }
    extract_session_id_from_user_id(
        metadata
            .and_then(|metadata| metadata.get("user_id"))
            .and_then(Value::as_str)
            .unwrap_or_default(),
    )
}

/// Anthropic bills a subscription request carrying OpenCode's environment heading as "extra usage"
/// (a 400), and OpenCode cannot leave the block out (Go `NeutralizeClaudeOpenCodeEnvBlock`).
fn neutralize_opencode_env(request: &mut Value) {
    const HEADING: &str = "Here is some useful information about the environment you are running in:";
    let rewrite = |value: &mut Value| {
        if let Value::String(text) = value
            && text.contains(HEADING)
        {
            *text = text.replace(HEADING, "Environment information for this session:");
        }
    };
    match request.get_mut("system") {
        Some(Value::Array(blocks)) => {
            blocks.iter_mut().filter_map(|block| block.get_mut("text")).for_each(rewrite);
        }
        Some(system) => rewrite(system),
        None => {}
    }
}

/// What one Claude subscription attempt needs to shape and sign its final body (Go
/// `fallback_forward.go`: cloaking, tool cloaking, cache anchors, per-request betas, session and
/// fingerprint headers, the `cch` signature). It runs inside the executor, after every conversion,
/// so the signature covers the bytes that are sent.
#[derive(Clone, Debug, Default)]
pub struct SubscriptionLane {
    pub provider: String,
    pub model: String,
    pub credential: String,
    pub session_id: String,
    pub connection_id: String,
    /// One version for the billing block and the `User-Agent`.
    pub version: String,
    pub account_uuid: Option<String>,
    /// The connection is an OAuth one on Anthropic's own endpoint.
    pub oauth: bool,
    /// The per-request `Anthropic-Beta` assembly owns this lane.
    pub assemble_betas: bool,
    pub client_beta: String,
    pub client: ClientFingerprint,
    pub cache_ttl: String,
    /// Header names an operator set; they win over the lane's own.
    pub operator_headers: Vec<String>,
}

impl SubscriptionLane {
    pub fn finalize(&self, body: &mut Value) -> busbar_executor::ClaudeFinish {
        neutralize_opencode_env(body);
        cloak_request(
            body,
            &self.credential,
            &self.session_id,
            &self.connection_id,
            &self.version,
            self.account_uuid.as_deref(),
        );
        let tool_names = cloak_tools(body);
        let length = serde_json::to_vec(&*body).map_or(0, |bytes| bytes.len());
        *body = busbar_translator::claude::anchor_claude_cache(body, length, &self.cache_ttl);
        let mut headers = Vec::new();
        if self.assemble_betas {
            headers.push((
                "anthropic-beta".to_owned(),
                select_betas(
                    &self.model,
                    body,
                    BetaOptions {
                        oauth: self.oauth || self.credential.contains("sk-ant-oat"),
                        first_party: self.provider == "claude",
                        client_beta: Some(&self.client_beta),
                        client: Some(&self.client),
                    },
                ),
            ));
        }
        let session = body_session_id(body);
        if !session.is_empty() {
            headers.push(("x-claude-code-session-id".to_owned(), session));
        }
        if self.provider == "claude" {
            headers.extend(fingerprint_headers(&self.client, body));
        }
        headers.retain(|(name, _)| {
            !self
                .operator_headers
                .iter()
                .any(|operator| operator.eq_ignore_ascii_case(name))
        });
        sign_billing(body);
        busbar_executor::ClaudeFinish { tool_names, headers }
    }
}
