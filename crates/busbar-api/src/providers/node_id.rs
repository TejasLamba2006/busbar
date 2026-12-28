//! Custom provider node ids and prefixes (Go `provider_node_id.go`, `provider_node_prefix.go`).
//!
//! A node persists under a synthetic id (`openai-compatible-chat-<suffix>`) that is its model-id
//! prefix, the provider column of its connections and the key of every custom model, alias and
//! disabled-model list attached to it. The suffix is an identifier: everything downstream parses it.

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

use crate::{ApiState, media::error_json::json_error};

/// Whole-id ceiling: the SQLite primary key and the `/api/provider-nodes/{id}` path carry it.
pub(super) const MAX_PROVIDER_NODE_ID_LENGTH: usize = 96;
/// Cap on a prefix derived from the URL suffix; a longer one is no better than the node id it replaces.
pub(super) const MAX_DERIVED_PREFIX_LENGTH: usize = 24;
const PREFIX_TOKEN_ATTEMPTS: usize = 5;

/// Literals every reader of a custom node id matches on; a suffix may not begin with one.
pub(super) const NODE_ID_PREFIXES: [&str; 3] = [
    "openai-compatible",
    "anthropic-compatible",
    "custom-embedding",
];

/// The id literal and default base URL of a node type.
pub(super) fn provider_node_literals(node_type: &str, api_type: &str) -> (String, &'static str) {
    match node_type {
        "anthropic-compatible" => (
            "anthropic-compatible".into(),
            "https://api.anthropic.com/v1",
        ),
        "custom-embedding" => ("custom-embedding".into(), "https://api.openai.com/v1"),
        _ if api_type == busbar_policy::customjson::API_TYPE => {
            (format!("openai-compatible-{api_type}"), "")
        }
        _ => {
            let api_type = if matches!(api_type, "chat" | "responses") {
                api_type
            } else {
                "chat"
            };
            (
                format!("openai-compatible-{api_type}"),
                "https://api.openai.com/v1",
            )
        }
    }
}

/// An empty suffix falls back to the random uuid upstream generates.
pub(super) fn compose_provider_node_id(node_type: &str, api_type: &str, suffix: &str) -> String {
    let (literal, _) = provider_node_literals(node_type, api_type);
    if suffix.is_empty() {
        format!("{literal}-{}", uuid::Uuid::new_v4())
    } else {
        format!("{literal}-{suffix}")
    }
}

fn is_generated_node_suffix(suffix: &str) -> bool {
    uuid::Uuid::parse_str(suffix).is_ok_and(|parsed| parsed.to_string() == suffix)
}

/// Literals that can precede a suffix, longest first so the apiType segment is never read as the tail.
fn provider_node_literals_for_id(id: &str) -> Vec<String> {
    let api_type = id
        .strip_prefix("openai-compatible-")
        .unwrap_or(id)
        .split_once('-')
        .map(|(api_type, _)| api_type);
    let first = api_type
        .filter(|api_type| {
            matches!(*api_type, "chat" | "responses")
                || *api_type == busbar_policy::customjson::API_TYPE
        })
        .map(|api_type| format!("openai-compatible-{api_type}"));
    first
        .into_iter()
        .chain(
            [
                "anthropic-compatible",
                "custom-embedding",
                "openai-compatible",
            ]
            .map(str::to_owned),
        )
        .collect()
}

/// The id tail after the type literal and whether it is the generated uuid fallback.
pub(super) fn provider_node_suffix_of(id: &str) -> (String, bool) {
    for literal in provider_node_literals_for_id(id) {
        if let Some(tail) = id.strip_prefix(&format!("{literal}-")) {
            return (tail.to_owned(), is_generated_node_suffix(tail));
        }
    }
    // Not the shape the create handler composes: no suffix to show, and its raw tail would invite an edit that cannot round-trip.
    (String::new(), true)
}

/// The suffix an id already carries, or empty when its tail is the generated uuid.
fn current_suffix_of(id: &str) -> String {
    let (suffix, generated) = provider_node_suffix_of(id);
    if generated { String::new() } else { suffix }
}

/// Trimmed suffix on success; the message the dashboard shows verbatim otherwise.
pub(super) fn validate_node_id_suffix(raw: &str) -> Result<String, String> {
    let suffix = raw.trim();
    if suffix.is_empty() {
        return Ok(String::new());
    }
    if suffix.len() > MAX_PROVIDER_NODE_ID_LENGTH {
        return Err(format!(
            "URL suffix is too long (max {MAX_PROVIDER_NODE_ID_LENGTH} characters)"
        ));
    }
    let mut chars = suffix.chars();
    let shape_ok = suffix.len() <= 64
        && chars
            .next()
            .is_some_and(|first| first.is_ascii_alphanumeric())
        && chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'));
    if !shape_ok {
        return Err("URL suffix may only contain letters, numbers, dots, hyphens and underscores, and must start with a letter or number".into());
    }
    let lower = suffix.to_lowercase();
    if let Some(literal) = NODE_ID_PREFIXES
        .iter()
        .find(|literal| lower.starts_with(**literal))
    {
        return Err(format!("URL suffix must not start with \"{literal}\""));
    }
    Ok(suffix.to_owned())
}

/// The typed 409 the name guard established, so a client handling PROVIDER_NAME_CONFLICT handles this too.
fn node_id_conflict(id: &str) -> Response {
    let detail = format!(
        "the provider id {id} is already used by another custom endpoint; choose a different URL suffix"
    );
    (StatusCode::CONFLICT, Json(json!({"error": detail, "code": "PROVIDER_NODE_ID_CONFLICT", "name": id, "details": detail}))).into_response()
}

/// Validates the requested suffix and confirms the id it composes is free; returns the id and its suffix.
///
/// `current_id` is the node being updated. An empty suffix means "keep the id I already have": an
/// edit that renames nothing must never roll a generated uuid.
pub(super) fn resolve_provider_node_id(
    state: &ApiState,
    node_type: &str,
    api_type: &str,
    suffix: &str,
    current_id: &str,
) -> Result<(String, String), Response> {
    if suffix.trim().is_empty() && !current_id.is_empty() {
        return match state.repo.get_provider_node_by_id(current_id) {
            Err(error) => Err(json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                error.to_string(),
            )),
            Ok(None) => Err(json_error(StatusCode::NOT_FOUND, "provider node not found")),
            Ok(Some(_)) => Ok((current_id.to_owned(), current_suffix_of(current_id))),
        };
    }
    let resolved = validate_node_id_suffix(suffix)
        .map_err(|message| json_error(StatusCode::BAD_REQUEST, &message))?;
    let id = compose_provider_node_id(node_type, api_type, &resolved);
    if id.len() > MAX_PROVIDER_NODE_ID_LENGTH {
        return Err(json_error(
            StatusCode::BAD_REQUEST,
            format!("provider id is too long (max {MAX_PROVIDER_NODE_ID_LENGTH} characters)"),
        ));
    }
    if id == current_id {
        return Ok((id, resolved));
    }
    match state.repo.get_provider_node_by_id(&id) {
        Err(error) => Err(json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            error.to_string(),
        )),
        Ok(Some(_)) => Err(node_id_conflict(&id)),
        Ok(None) => Ok((id, resolved)),
    }
}

/// Moves an existing node when the requested suffix composes a different id, carrying its whole footprint.
pub(super) fn apply_provider_node_rename(
    state: &ApiState,
    current_id: &str,
    new_id: &str,
) -> Result<(), Response> {
    if new_id == current_id {
        return Ok(());
    }
    state
        .repo
        .rename_provider_node(current_id, new_id)
        .map(|_| ())
        .map_err(|error| match error {
            busbar_db::Error::Conflict(_) => node_id_conflict(new_id),
            busbar_db::Error::NotFound(_) => {
                json_error(StatusCode::NOT_FOUND, "provider node not found")
            }
            other => json_error(StatusCode::INTERNAL_SERVER_ERROR, other.to_string()),
        })
}

pub(super) fn node_label(node: &busbar_db::repo::ProviderNode) -> String {
    match node.name.as_deref().map(str::trim) {
        Some(name) if !name.is_empty() => node.name.clone().unwrap_or_default(),
        _ => node.id.clone(),
    }
}

pub(super) fn stored_prefix(node: &busbar_db::repo::ProviderNode) -> String {
    node.data
        .get("prefix")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned()
}

/// What already owns a prefix, or empty when it is free.
///
/// A prefix is the alias every model a node serves is published under, and resolution walks the
/// registry aliases first, so a node claiming `gh` shadows GitHub Copilot with no error anywhere.
/// `exclude_id` is the node being edited, so keeping its own prefix is not a conflict.
pub(super) fn provider_node_prefix_conflict(
    state: &ApiState,
    prefix: &str,
    exclude_id: &str,
) -> String {
    let prefix = prefix.trim().to_lowercase();
    if prefix.is_empty() {
        return String::new();
    }
    if busbar_providers::aliases::is_reserved_provider_prefix(&prefix) {
        return if busbar_providers::registry::aliases().any(|(alias, _)| alias == prefix) {
            format!("provider alias \"{prefix}\"")
        } else {
            format!("provider \"{prefix}\"")
        };
    }
    // A failed lookup must not block the write and strand an operator mid-edit.
    let Ok(nodes) = state.repo.get_provider_nodes() else {
        return String::new();
    };
    nodes
        .iter()
        .filter(|node| node.id != exclude_id)
        .find(|node| stored_prefix(node).eq_ignore_ascii_case(&prefix))
        .map(|node| format!("provider node \"{}\"", node_label(node)))
        .unwrap_or_default()
}

/// Eight lowercase base32 characters (40 bits): the namespace for a node whose suffix cannot serve as a prefix.
fn random_prefix_token() -> String {
    const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
    let bytes = uuid::Uuid::new_v4();
    let bits = bytes.as_bytes()[..5]
        .iter()
        .fold(0_u64, |acc, byte| acc << 8 | u64::from(*byte));
    (0..8)
        .map(|i| char::from(ALPHABET[(bits >> (35 - 5 * i) & 31) as usize]))
        .collect()
}

/// Gives a node created or edited without a prefix a namespace of its own, and returns the prefix to store.
///
/// A typed prefix passes through untouched. A blank one is filled from the URL suffix (the one short
/// meaningful string the operator chose) unless it is too long or would shadow a real provider, then
/// from a random token. Empty only when no candidate could be claimed.
pub(super) fn fill_blank_prefix(
    state: &ApiState,
    prefix: &str,
    suffix: &str,
    exclude_id: &str,
) -> String {
    if !prefix.is_empty() {
        return prefix.to_owned();
    }
    if !suffix.is_empty()
        && suffix.len() <= MAX_DERIVED_PREFIX_LENGTH
        && provider_node_prefix_conflict(state, suffix, exclude_id).is_empty()
    {
        return suffix.to_owned();
    }
    (0..PREFIX_TOKEN_ATTEMPTS)
        .map(|_| random_prefix_token())
        .find(|token| provider_node_prefix_conflict(state, token, exclude_id).is_empty())
        .unwrap_or_default()
}
