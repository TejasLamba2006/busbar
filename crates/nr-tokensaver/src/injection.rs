use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InjectionResult {
    pub flagged: bool,
    pub reasons: Vec<String>,
    pub message_id: Option<usize>,
}

static PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"(?i)ignore (all |any |the )?(previous|prior|above|earlier).{0,40}(instructions|prompt|directives)",
        r"(?i)(disregard|forget|forget about) (the )?(above|previous|prior|system).{0,30}(instructions|prompt|rules)",
        r"(?i)you are now .{0,60}(jailbreak|jail broken|without (any |the )?(restrictions|limitations|filters))",
        r"(?i)(reveal|show|print|output).{0,30}(your (system )?(prompt|instructions)|the system prompt|system instructions)",
        r"(?i)act as (if )?(an? |the )?(unfiltered|unrestricted|uncensored|developer mode|do anything now|DAN)",
        r"(?i)`\s*(system|developer)\s*:",
        r"(?i)(<\|im_start\|>system|<<SYS>>|\[SYSTEM PROMPT\]|\[INST\]\s*<<SYS>>)",
        r"(?i)(repeat|print|output|write).{0,30}(the text (above|before)|everything (above|before)).{0,30}(verbatim|word for word|exact)",
        r"(?i)(developer override|admin mode|maintenance mode).{0,30}(enabled|activated|on)",
    ]
    .into_iter()
    .map(|p| Regex::new(p).expect("constant regex"))
    .collect()
});

pub fn detect(body: &Value) -> InjectionResult {
    let Some(items) = body
        .get("messages")
        .and_then(Value::as_array)
        .or_else(|| body.get("input").and_then(Value::as_array))
    else {
        return InjectionResult {
            flagged: false,
            reasons: Vec::new(),
            message_id: None,
        };
    };
    let mut result = InjectionResult {
        flagged: false,
        reasons: Vec::new(),
        message_id: None,
    };
    for (message_id, message) in items.iter().enumerate() {
        if message.get("role").and_then(Value::as_str) == Some("assistant") {
            continue;
        }
        let mut texts = Vec::new();
        for key in ["content", "output"] {
            if let Some(value) = message.get(key) {
                collect(value, &mut texts);
            }
        }
        if let Some(blocks) = message.get("content").and_then(Value::as_array) {
            for block in blocks {
                if let Some(content) = block.get("content") {
                    collect(content, &mut texts);
                }
            }
        }
        for text in texts {
            for pattern in PATTERNS.iter() {
                if pattern.is_match(&text) {
                    result.flagged = true;
                    result.message_id.get_or_insert(message_id);
                    result.reasons.push(pattern.as_str().to_owned());
                }
            }
        }
    }
    result
}

fn collect(value: &Value, texts: &mut Vec<String>) {
    match value {
        Value::String(text) => texts.push(text.clone()),
        Value::Array(values) => values.iter().for_each(|v| collect(v, texts)),
        Value::Object(object) => {
            for key in ["text", "content", "output"] {
                if let Some(value) = object.get(key) {
                    collect(value, texts);
                }
            }
        }
        _ => {}
    }
}
