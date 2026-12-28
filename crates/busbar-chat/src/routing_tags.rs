//! Tag-based connection routing: a connection declares tags in its `providerSpecificData`, and a
//! request narrows the eligible pool with `metadata.tags` and an any/all match mode (Go
//! `routing_tags.go`, issue #2677). Tags are advisory filtering; an untagged request keeps every
//! connection.

use std::collections::HashSet;

use busbar_db::repo::ProviderConnection;
use serde_json::Value;

pub const MATCH_ANY: &str = "any";
pub const MATCH_ALL: &str = "all";

/// The parsed metadata steer. The default value is inert: every connection stays eligible.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RequestRoutingTags {
    pub tags: Vec<String>,
    pub match_mode: String,
}

impl RequestRoutingTags {
    pub fn armed(&self) -> bool {
        !self.tags.is_empty()
    }
}

/// A comma-separated string or an array of strings, each trimmed, lowercased and deduplicated in
/// first-seen order; anything else reads as absent.
pub fn normalize_routing_tags(value: Option<&Value>) -> Vec<String> {
    let raw: Vec<Value> = match value {
        Some(Value::String(text)) => text
            .split(',')
            .map(|part| Value::String(part.to_owned()))
            .collect(),
        Some(Value::Array(items)) => items.clone(),
        _ => return Vec::new(),
    };
    let mut seen = HashSet::new();
    raw.iter()
        .filter_map(Value::as_str)
        .map(|tag| tag.trim().to_lowercase())
        .filter(|tag| !tag.is_empty() && seen.insert(tag.clone()))
        .collect()
}

/// Keeps only "all"; every other spelling degrades to "any".
pub fn normalize_routing_tag_match_mode(value: Option<&Value>) -> &'static str {
    match value.and_then(Value::as_str) {
        Some(mode) if mode.trim().eq_ignore_ascii_case(MATCH_ALL) => MATCH_ALL,
        _ => MATCH_ANY,
    }
}

/// Reads the steer off a request body: `metadata.tags` and `metadata.tag_match_mode` (or
/// `tagMatchMode`). A body without tags is inert.
pub fn resolve_request_routing_tags(body: &Value) -> RequestRoutingTags {
    let inert = RequestRoutingTags {
        tags: Vec::new(),
        match_mode: MATCH_ANY.into(),
    };
    let Some(Value::Object(meta)) = body.get("metadata") else {
        return inert;
    };
    let mode = match meta.get("tag_match_mode").filter(|value| !value.is_null()) {
        Some(value) => normalize_routing_tag_match_mode(Some(value)),
        None => normalize_routing_tag_match_mode(meta.get("tagMatchMode")),
    };
    RequestRoutingTags {
        tags: normalize_routing_tags(meta.get("tags")),
        match_mode: mode.into(),
    }
}

/// The tags a connection declares in its `providerSpecificData`.
pub fn connection_routing_tags(conn: Option<&ProviderConnection>) -> Vec<String> {
    let Some(conn) = conn.filter(|conn| !conn.data.is_empty()) else {
        return Vec::new();
    };
    let Some(data) = crate::conn_data::parse_connection_data(&conn.data) else {
        return Vec::new();
    };
    normalize_routing_tags(data.provider_specific_data.get("tags"))
}

/// An untagged request matches every connection, a tagged request excludes untagged
/// connections, "all" requires every request tag present, "any" at least one.
pub fn matches_routing_tags(
    conn_tags: &[String],
    request_tags: &[String],
    match_mode: &str,
) -> bool {
    if request_tags.is_empty() {
        return true;
    }
    if conn_tags.is_empty() {
        return false;
    }
    let set = conn_tags.iter().collect::<HashSet<_>>();
    if match_mode == MATCH_ALL {
        return request_tags.iter().all(|tag| set.contains(tag));
    }
    request_tags.iter().any(|tag| set.contains(tag))
}

/// Drops the connections a tagged request excludes; an inert steer returns the pool untouched.
pub fn filter_connections_by_routing_tags(
    conns: Vec<ProviderConnection>,
    steer: &RequestRoutingTags,
) -> Vec<ProviderConnection> {
    if !steer.armed() {
        return conns;
    }
    conns
        .into_iter()
        .filter(|conn| {
            matches_routing_tags(
                &connection_routing_tags(Some(conn)),
                &steer.tags,
                &steer.match_mode,
            )
        })
        .collect()
}
