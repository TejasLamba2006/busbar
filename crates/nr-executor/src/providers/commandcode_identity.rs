use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;

/// Go `commandcodeMaxRetries`: 502/503/504 answers are retried this many times.
pub(super) const MAX_RETRIES: usize = 2;

/// The gateway's own working directory, reported as `config.workingDir` and (slugified) as
/// `x-project-slug`, as upstream does.
pub(super) static WORKING_DIR: LazyLock<String> = LazyLock::new(|| {
    std::env::current_dir()
        .ok()
        .map(|dir| dir.to_string_lossy().into_owned())
        .filter(|dir| !dir.is_empty())
        .unwrap_or_else(|| "/".to_owned())
});

/// Falls back to `9router-go` when the working dir slugifies to nothing (cwd `/` in a container):
/// upstream rejects an empty `x-project-slug` with 400.
pub(super) static PROJECT_SLUG: LazyLock<String> = LazyLock::new(|| {
    let slug = slugify(&WORKING_DIR);
    if slug.is_empty() { "9router-go".to_owned() } else { slug }
});

static NON_ALNUM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^a-z\d]+").unwrap());
static CAMEL: LazyLock<[Regex; 4]> = LazyLock::new(|| {
    [
        r"([A-Z]{2,})(\d+)",
        r"([a-z\d]+)([A-Z]{2,})",
        r"([a-z\d])([A-Z])",
        r"([A-Z]+)([A-Z][a-rt-z\d]+)",
    ]
    .map(|pattern| Regex::new(pattern).unwrap())
});

/// Go `commandcodeSlugify`, mirroring `@sindresorhus/slugify` defaults as the official CLI uses
/// them for `x-project-slug`: `/home/u/My Project` becomes `home-u-my-project`.
// shortcut: removes every combining mark (Go removes only category Mn); only Indic-script paths differ.
pub(super) fn slugify(value: &str) -> String {
    let mut text = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => text.push_str(" and "),
            'ß' => text.push_str("ss"),
            'ẞ' => text.push_str("Ss"),
            'ä' | 'æ' => text.push_str("ae"),
            'Ä' => text.push_str("Ae"),
            'ö' | 'œ' => text.push_str("oe"),
            'Ö' => text.push_str("Oe"),
            'ü' => text.push_str("ue"),
            'Ü' => text.push_str("Ue"),
            'Æ' => text.push_str("AE"),
            'Ø' => text.push('O'),
            'ø' => text.push('o'),
            'Œ' => text.push_str("OE"),
            'Ð' | 'Đ' => text.push('D'),
            'ð' | 'đ' => text.push('d'),
            'Þ' => text.push_str("TH"),
            'þ' => text.push_str("th"),
            'Ł' => text.push('L'),
            'ł' => text.push('l'),
            'ı' => text.push('i'),
            other => text.push(other),
        }
    }
    let mut text: String = text
        .nfd()
        .filter(|ch| !unicode_normalization::char::is_combining_mark(*ch))
        .collect();
    for pattern in CAMEL.iter() {
        text = pattern.replace_all(&text, "$1 $2").into_owned();
    }
    let lowered = text.to_lowercase();
    NON_ALNUM.replace_all(&lowered, "-").trim_matches('-').to_owned()
}

pub(super) fn session_key(body: &Value, header: &str, connection: &str) -> String {
    if !header.is_empty() {
        return header.to_owned();
    }
    if let Some(key) = body_session(body) {
        return key;
    }
    if let Some(key) = prefix_key(body) {
        return format!("prefix\0{key}");
    }
    if !connection.is_empty() {
        return format!("conn\0{connection}");
    }
    String::new()
}

pub(super) fn session_uuid(session: &str) -> String {
    if session.is_empty() {
        return uuid::Uuid::new_v4().to_string();
    }
    let digest = Sha256::digest(session.as_bytes());
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(bytes).to_string()
}

fn body_session(body: &Value) -> Option<String> {
    if let Some(metadata_id) = body.pointer("/metadata/user_id").and_then(Value::as_str) {
        let id = metadata_id.trim();
        if !id.is_empty() {
            if let Some((_, suffix)) = id.rsplit_once("_session_") {
                let valid = !suffix.is_empty()
                    && suffix.len() <= 36
                    && suffix.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
                if valid {
                    return Some(format!("claude\0{}", suffix.to_ascii_lowercase()));
                }
            }
            if id.starts_with('{')
                && let Ok(value) = serde_json::from_str::<Value>(id)
                && let Some(session) = value
                    .get("session_id")
                    .and_then(Value::as_str)
                    .filter(|session| !session.is_empty())
            {
                return Some(format!("claude\0{}", session.trim()));
            }
            return Some(format!("claude\0{id}"));
        }
    }
    ["prompt_cache_key", "session_id", "conversation_id"]
        .iter()
        .filter_map(|key| body.get(key).and_then(Value::as_str))
        .map(str::trim)
        .find(|value| !value.is_empty())
        .map(str::to_owned)
}

fn prefix_key(body: &Value) -> Option<String> {
    let system = flatten(body.get("system"));
    let first_user = body
        .get("messages")
        .and_then(Value::as_array)?
        .iter()
        .find(|message| message.get("role").and_then(Value::as_str) == Some("user"))
        .map(|message| flatten(message.get("content")))
        .unwrap_or_default();
    if system.is_empty() && first_user.is_empty() {
        return None;
    }
    Some(format!(
        "{:x}",
        Sha256::digest(format!("{system}\n\n\0{first_user}").as_bytes())
    ))
}

fn flatten(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn session_key_prefers_header_then_body_then_conversation_prefix() {
        let body = json!({"system":"rules","messages":[{"role":"user","content":"hello"}]});
        let first = session_key(&body, "", "one");
        let later = json!({"system":"rules","messages":[{"role":"user","content":"hello"},{"role":"assistant","content":"ok"},{"role":"user","content":"next"}]});
        assert_eq!(session_key(&later, "", "two"), first);
        assert_eq!(session_key(&body, "header", "one"), "header");
        assert_eq!(
            session_key(&json!({"session_id":"client"}), "", "one"),
            "client"
        );
        assert_ne!(
            first,
            session_key(
                &json!({"messages":[{"role":"user","content":"different"}]}),
                "",
                "one"
            )
        );
    }

    // go: internal/proxy/executor/commandcode_request_test.go::TestCommandcodeBodySession
    // go: internal/proxy/executor/commandcode_request_test.go::TestCommandcodeSessionKeyStablePerConversation
    #[test]
    fn body_session_and_prefix_fallback_match_go_precedence() {
        for (body, expected) in [
            (json!({"metadata":{"user_id":"user_abc_account__session_9f0c1a2b-3d4e-5f60-7a8b-9c0d1e2f3a4b"}}), "claude\09f0c1a2b-3d4e-5f60-7a8b-9c0d1e2f3a4b"),
            (json!({"metadata":{"user_id":"{\"account_id\":\"acc\",\"session_id\":\"abc123\"}"}}), "claude\0abc123"),
            (json!({"metadata":{"user_id":"user_abc"}}), "claude\0user_abc"),
            (json!({"prompt_cache_key":"pc","session_id":"s"}), "pc"),
            (json!({"session_id":"s"}), "s"),
            (json!({"conversation_id":"c"}), "c"),
        ] {
            assert_eq!(session_key(&body, "", "conn"), expected);
        }
        assert_eq!(session_key(&json!({"metadata":{"user_id":" "},"prompt_cache_key":"  "}), "", ""), "");
        let prefix = json!({"system":"rules","messages":[{"role":"user","content":"first"}]});
        let later = json!({"system":"rules","messages":[{"role":"user","content":"first"},{"role":"assistant","content":"ok"},{"role":"user","content":"next"}]});
        assert_eq!(session_key(&later, "", "two"), session_key(&prefix, "", "one"));
        assert_ne!(session_key(&json!({"messages":[{"role":"user","content":"other"}]}), "", "one"), session_key(&prefix, "", "one"));
        assert_eq!(session_key(&Value::Null, "header", "connection"), "header");
        assert_eq!(session_key(&Value::Null, "", "connection"), "conn\0connection");
    }

    // go: internal/proxy/executor/commandcode_request_test.go::TestCommandcodeSlugifyAndSessionUUID
    #[test]
    fn slugify_mirrors_the_cli_and_session_uuid_is_stable() {
        assert_eq!(slugify("/home/u/My Project"), "home-u-my-project");
        assert_eq!(slugify("/srv/fooBar/Ünï"), "srv-foo-bar-ueni");
        assert!(slugify("/").is_empty(), "an empty slug must fall back");
        assert!(!PROJECT_SLUG.is_empty(), "the project slug must never be empty");
        let (a, b) = (session_uuid("s1"), session_uuid("s1"));
        assert!(a == b && a != session_uuid("s2"), "session uuid not stable/distinct: {a} {b}");
        assert!(uuid::Uuid::parse_str(&a).is_ok(), "not a uuid: {a}");
        assert_ne!(session_uuid(""), session_uuid(""), "an empty session must be random");
    }

    #[test]
    fn session_uuid_is_stable_and_valid() {
        let first = session_uuid("conversation");
        assert_eq!(first, session_uuid("conversation"));
        assert_ne!(first, session_uuid("another"));
        assert!(uuid::Uuid::parse_str(&first).is_ok());
        assert_ne!(session_uuid(""), session_uuid(""));
    }
}
