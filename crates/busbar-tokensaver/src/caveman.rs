use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

use crate::prompt_text::{CAVEMAN_FULL_ID, CAVEMAN_LITE_ID, CAVEMAN_ULTRA_ID};

static DESTRUCTIVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:rm\s+(-[a-zA-Z]*r[a-zA-Z]*f|-[a-zA-Z]*f[a-zA-Z]*r|\-rf|\-fr)\s+|DROP\s+(?:TABLE|DATABASE|SCHEMA|VIEW)|TRUNCATE\s+TABLE|DELETE\s+FROM\s+\w+|format\s+[a-zA-Z]:|mkfs(?:\.\w+)?\s+|dd\s+if=.*of=|fdisk\s+|parted\s+|shutdown\s+|reboot\s+|init\s+[06]|chmod\s+-R\s+777)").expect("constant regex")
});
static SECURITY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:security\s+(?:warning|alert|vulnerability|issue|flaw|incident)|cve-\d{4}-\d{4,}|privilege\s+escalation|remote\s+code\s+execution|sql\s+injection|cross-site\s+scripting|zero-day|0-day|ransomware|peringatan\s+keamanan|kerentanan\s+keamanan|kebocoran\s+data)").expect("constant regex")
});
static DETAILED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:(?:explain|clarify|elaborate|walk\s+me\s+through|break\s+down)\s+in\s+detail|detailed\s+(?:explanation|analysis|breakdown|guide|steps|walkthrough)|explain\s+(?:thoroughly|comprehensively|deeply|step\s+by\s+step)|step\s+by\s+step\s+explanation|comprehensive\s+analysis|deep\s+dive|jelaskan\s+(?:secara\s+detail|secara\s+rinci|dengan\s+jelas|langkah\s+demi\s+langkah)|analisis\s+(?:mendalam|lengkap|komprehensif)|uraikan\s+secara\s+detail)").expect("constant regex")
});
static GREETING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:hello|hi|hey(?:\s+there)?|good\s+(?:morning|afternoon|evening)|halo|hai|selamat\s+(?:pagi|siang|sore|malam))[\s,!.-]+").expect("constant regex")
});
static REQUEST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:can\s+you\s+please\s+help\s+me\s+to|could\s+you\s+please\s+help\s+me\s+to|please\s+help\s+me\s+to|can\s+you\s+please\s+help\s+me|could\s+you\s+please\s+help\s+me|please\s+help\s+me|can\s+you\s+please|could\s+you\s+please|would\s+you\s+please|would\s+you\s+mind|please\s+kindly|please|kindly|bisa\s+tolong\s+bantu\s+saya\s+untuk|tolong\s+bantu\s+saya\s+untuk|bisa\s+tolong\s+bantu\s+saya|tolong\s+bantu\s+saya|bisa\s+tolong|tolong|mohon|i\s+want\s+you\s+to|i\s+would\s+like\s+you\s+to|i\s+need\s+you\s+to|i'd\s+like\s+you\s+to|bantu\s+saya\s+untuk|can\s+you|could\s+you)[\s,]+").expect("constant regex")
});
static PLEASANT_TAIL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)[\s,!.-]*(?:thank\s+you\s+(?:so\s+much|very\s+much|in\s+advance)|thank\s+you|thanks\s+a\s+lot|many\s+thanks|thanks|terima\s+kasih\s+banyak|terima\s+kasih|makasih)[\s,!.-]*$").expect("constant regex")
});

pub fn get_prompt(level: &str, language: &str) -> &'static str {
    if language.eq_ignore_ascii_case("id") {
        return match level.to_ascii_lowercase().as_str() {
            "lite" => CAVEMAN_LITE_ID,
            "ultra" => CAVEMAN_ULTRA_ID,
            _ => CAVEMAN_FULL_ID,
        };
    }
    crate::prompts::get_caveman_prompt(level)
}

pub fn should_bypass(input: &Value) -> bool {
    match input {
        Value::String(text) => bypass_text(text),
        Value::Array(messages) => bypass_messages(messages),
        Value::Object(req) => req
            .get("messages")
            .and_then(Value::as_array)
            .or_else(|| req.get("input").and_then(Value::as_array))
            .is_some_and(|messages| bypass_messages(messages)),
        _ => false,
    }
}

fn bypass_text(text: &str) -> bool {
    DESTRUCTIVE.is_match(text) || SECURITY.is_match(text) || DETAILED.is_match(text)
}

fn bypass_messages(messages: &[Value]) -> bool {
    let start = messages.len().saturating_sub(3);
    messages[start..].iter().any(|message| {
        message
            .get("content")
            .and_then(Value::as_str)
            .is_some_and(bypass_text)
            || message
                .get("content")
                .and_then(Value::as_array)
                .is_some_and(|blocks| {
                    blocks.iter().any(|block| {
                        block
                            .get("text")
                            .and_then(Value::as_str)
                            .is_some_and(bypass_text)
                    })
                })
    })
}

pub fn compress_prompt(text: &str, preserve_keywords: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let preserved = preserve_keywords
        .split(',')
        .map(str::trim)
        .filter(|keyword| !keyword.is_empty())
        .collect::<Vec<_>>();
    let should_strip = |matched: &str| {
        !preserved
            .iter()
            .any(|keyword| matched.to_lowercase().contains(&keyword.to_lowercase()))
    };

    let mut current = trimmed.to_owned();
    for pattern in [&*GREETING, &*REQUEST] {
        if let Some(matched) = pattern.find(&current)
            && should_strip(matched.as_str())
        {
            current = current[matched.end()..].trim().to_owned();
        }
    }
    if let Some(matched) = PLEASANT_TAIL.find(&current)
        && should_strip(matched.as_str())
    {
        current.truncate(matched.start());
        current = current.trim().to_owned();
    }
    current = current
        .trim_start_matches([',', ';', ':', ' '])
        .to_owned();
    if current.is_empty() {
        trimmed.to_owned()
    } else {
        current
    }
}

pub fn compress_messages(body: &mut Value, preserve_keywords: &str) -> bool {
    let Some(req) = body.as_object_mut() else {
        return false;
    };
    let key = if req.get("messages").and_then(Value::as_array).is_some() {
        "messages"
    } else {
        "input"
    };
    let Some(messages) = req.get_mut(key).and_then(Value::as_array_mut) else {
        return false;
    };
    let mut changed = false;
    for message in messages {
        if message.get("role").and_then(Value::as_str) != Some("user") {
            continue;
        }
        if let Some(content) = message.get_mut("content") {
            if let Some(text) = content.as_str() {
                let compressed = compress_prompt(text, preserve_keywords);
                if !compressed.is_empty() && compressed != text {
                    *content = Value::String(compressed);
                    changed = true;
                }
            } else if let Some(blocks) = content.as_array_mut() {
                for block in blocks {
                    if block.get("type").and_then(Value::as_str) != Some("text") {
                        continue;
                    }
                    if let Some(text) = block.get("text").and_then(Value::as_str).map(str::to_owned)
                    {
                        let compressed = compress_prompt(&text, preserve_keywords);
                        if !compressed.is_empty() && compressed != text {
                            block["text"] = Value::String(compressed);
                            changed = true;
                        }
                    }
                }
            }
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn prompt_language_and_level_selection() {
        assert!(get_prompt("full", "en").contains("terse caveman"));
        assert!(get_prompt("full", "id").contains("manusia purba"));
        assert!(get_prompt("wenyan", "en").contains("文言文"));
    }

    #[test]
    fn bypass_detects_risks_and_explicit_detail_only_in_recent_messages() {
        for text in [
            "Please run rm -rf /var/log/* and restart the server",
            "DROP TABLE users;",
            "critical CVE-2024-1234 remote code execution vulnerability",
            "Explain in detail how hashing works",
        ] {
            assert!(should_bypass(&Value::String(text.into())), "{text}");
        }
        assert!(!should_bypass(&Value::String(
            "Write a sorting function".into()
        )));
        assert!(!should_bypass(
            &json!({"messages":[{"role":"user","content":"DROP TABLE users"},{"role":"user","content":"safe"},{"role":"user","content":"safe"},{"role":"user","content":"safe"}]})
        ));
        assert!(should_bypass(
            &json!({"input":[{"role":"user","content":[{"type":"text","text":"Explain in detail"}]}]})
        ));
    }

    #[test]
    fn input_compression_strips_fillers_respects_keywords_and_user_boundaries() {
        let compressed = compress_prompt(
            "Hello, can you please help me to write a quicksort in Go? Thank you!",
            "",
        );
        assert_eq!(compressed, "write a quicksort in Go?");
        assert!(
            compress_prompt("Please help me debug this error", "please")
                .to_lowercase()
                .contains("please")
        );
        let mut body = json!({"messages":[
            {"role":"assistant","content":"Please keep"},
            {"role":"user","content":"Hi, please help me to create a Dockerfile. Thanks!"},
            {"role":"user","content":[{"type":"image","text":"Please preserve"},{"type":"text","text":"Hello, can you help me?"}]}
        ]});
        assert!(compress_messages(&mut body, ""));
        assert_eq!(body["messages"][0]["content"], "Please keep");
        assert_eq!(body["messages"][1]["content"], "create a Dockerfile");
        assert_eq!(body["messages"][2]["content"][0]["text"], "Please preserve");
        assert_eq!(body["messages"][2]["content"][1]["text"], "help me?");
        for text in ["- first item", "--- a/src/lib.rs"] {
            assert_eq!(compress_prompt(text, ""), text);
        }
    }
}
