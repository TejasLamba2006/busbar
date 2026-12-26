use super::*;
use crate::prompts::{get_ponytail_prompt, inject_prefix, inject_suffix};

fn parse(body: &str) -> Value {
    serde_json::from_str(body).expect("fixture json")
}

/// Flattens whatever shape the system prompt ended up in.
fn system_text_of(body: &Value, claude_native: bool) -> String {
    let flatten = |blocks: &[Value]| {
        blocks
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n\n")
    };
    if claude_native {
        match &body["system"] {
            Value::String(s) => return s.clone(),
            Value::Array(a) => return flatten(a),
            _ => {}
        }
    }
    if let Some(instr) = body["instructions"].as_str().filter(|s| !s.is_empty()) {
        return instr.to_owned();
    }
    for item in body["input"].as_array().into_iter().flatten() {
        if !matches!(item["role"].as_str(), Some("system" | "developer")) {
            continue;
        }
        if let Some(s) = item["content"].as_str() {
            return s.to_owned();
        }
        if let Some(blocks) = item["content"].as_array() {
            return flatten(blocks);
        }
    }
    let mut parts = Vec::new();
    for m in body["messages"].as_array().into_iter().flatten() {
        if !matches!(m["role"].as_str(), Some("system" | "developer")) {
            continue;
        }
        if let Some(s) = m["content"].as_str() {
            parts.push(s.to_owned());
        } else if let Some(blocks) = m["content"].as_array() {
            parts.push(flatten(blocks));
        }
    }
    parts.join("\n\n")
}

fn assert_body(got: &Value, want: &[&str], absent: &[&str]) {
    let s = serde_json::to_string(got).expect("marshal");
    for w in want {
        assert!(s.contains(w), "result missing {w:?}\ngot: {s}");
    }
    for a in absent {
        assert!(!s.contains(a), "result must not contain {a:?}\ngot: {s}");
    }
}

// go: internal/tokensaver/prompts_custom_test.go::TestInjectPrefixSystemPrompt
#[test]
fn inject_prefix_system_prompt() {
    struct Case<'a> {
        name: &'a str,
        body: &'a str,
        text: &'a str,
        claude: bool,
        skip: bool,
        want: Vec<&'a str>,
        absent: Vec<&'a str>,
    }
    let cases = [
        Case {
            name: "chat prepends to existing system message",
            body: r#"{"messages":[{"role":"system","content":"base"},{"role":"user","content":"hi"}]}"#,
            text: "HEAD",
            claude: false,
            skip: false,
            want: vec![r#""content":"HEAD\n\nbase""#, r#""role":"user""#],
            absent: vec![],
        },
        Case {
            name: "chat inserts system message at index 0 when none exists",
            body: r#"{"messages":[{"role":"user","content":"hi"}]}"#,
            text: "HEAD",
            claude: false,
            skip: false,
            want: vec![
                r#""content":"HEAD""#,
                r#""role":"system""#,
                r#""content":"hi""#,
            ],
            absent: vec![],
        },
        Case {
            name: "chat skips when text already present",
            body: r#"{"messages":[{"role":"system","content":"HEAD\n\nbase"}]}"#,
            text: "HEAD",
            claude: false,
            skip: true,
            want: vec![],
            absent: vec![r#"HEAD\n\nHEAD"#],
        },
        Case {
            name: "claude prepends to system string",
            body: r#"{"system":"base","messages":[{"role":"user","content":"hi"}]}"#,
            text: "HEAD",
            claude: true,
            skip: false,
            want: vec![r#""system":"HEAD\n\nbase""#],
            absent: vec![],
        },
        Case {
            name: "claude prepends text block to block array",
            body: r#"{"system":[{"type":"text","text":"base"}],"messages":[]}"#,
            text: "HEAD",
            claude: true,
            skip: false,
            want: vec![r#""text":"HEAD""#, r#""text":"base""#],
            absent: vec![],
        },
        Case {
            name: "claude sets system when absent",
            body: r#"{"messages":[{"role":"user","content":"hi"}]}"#,
            text: "HEAD",
            claude: true,
            skip: false,
            want: vec![r#""system":"HEAD""#],
            absent: vec![],
        },
        Case {
            name: "responses prepends to instructions",
            body: r#"{"instructions":"base","input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]}]}"#,
            text: "HEAD",
            claude: false,
            skip: false,
            want: vec![r#""instructions":"HEAD\n\nbase""#],
            absent: vec![],
        },
        Case {
            name: "responses prepends block to system item content",
            body: r#"{"input":[{"type":"message","role":"system","content":[{"type":"input_text","text":"base"}]}]}"#,
            text: "HEAD",
            claude: false,
            skip: false,
            want: vec![r#""text":"HEAD""#, r#""text":"base""#],
            absent: vec![],
        },
        Case {
            name: "responses inserts system item at index 0",
            body: r#"{"input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]}]}"#,
            text: "HEAD",
            claude: false,
            skip: false,
            want: vec![r#""text":"HEAD""#, r#""role":"system""#, r#""role":"user""#],
            absent: vec![],
        },
        Case {
            name: "blank text is a no-op",
            body: r#"{"messages":[{"role":"user","content":"hi"}]}"#,
            text: "   ",
            claude: false,
            skip: false,
            want: vec![r#"{"content":"hi","role":"user"}"#],
            absent: vec![],
        },
    ];
    for c in cases {
        let mut got = parse(c.body);
        let did = inject_prefix(&mut got, c.text, c.claude);
        if c.text.trim().is_empty() || c.skip {
            assert!(!did, "{}: expected no injection", c.name);
        } else {
            assert!(did, "{}: did = false", c.name);
        }
        assert_body(&got, &c.want, &c.absent);
    }
}

// go: internal/tokensaver/prompts_custom_test.go::TestInjectSuffixSystemPrompt
#[test]
fn inject_suffix_system_prompt() {
    let cases: [(&str, &str, bool, Vec<&str>); 9] = [
        (
            "chat appends to system message",
            r#"{"messages":[{"role":"system","content":"base"},{"role":"user","content":"hi"}]}"#,
            false,
            vec![r#""content":"base\n\nTAIL""#],
        ),
        (
            "chat appends to the last of several system messages",
            r#"{"messages":[{"role":"system","content":"one"},{"role":"system","content":"two"}]}"#,
            false,
            vec![r#""content":"one""#, r#""content":"two\n\nTAIL""#],
        ),
        (
            "chat creates system message when none exists",
            r#"{"messages":[{"role":"user","content":"hi"}]}"#,
            false,
            vec![r#""content":"TAIL""#, r#""role":"system""#],
        ),
        (
            "chat inserts a new message instead of clobbering block content",
            r#"{"messages":[{"role":"system","content":[{"type":"text","text":"base"}]}]}"#,
            false,
            vec![
                r#""content":"TAIL""#,
                r#""role":"system""#,
                r#""text":"base""#,
            ],
        ),
        (
            "claude appends to system string",
            r#"{"system":"base","messages":[]}"#,
            true,
            vec![r#""system":"base\n\nTAIL""#],
        ),
        (
            "claude appends text block to block array",
            r#"{"system":[{"type":"text","text":"base"}],"messages":[]}"#,
            true,
            vec![r#""text":"base""#, r#""text":"TAIL""#],
        ),
        (
            "responses appends to instructions",
            r#"{"instructions":"base","input":[]}"#,
            false,
            vec![r#""instructions":"base\n\nTAIL""#],
        ),
        (
            "responses appends block to system item content",
            r#"{"input":[{"type":"message","role":"system","content":[{"type":"input_text","text":"base"}]}]}"#,
            false,
            vec![r#""text":"base""#, r#""text":"TAIL""#],
        ),
        (
            "responses adds a system item when none exists",
            r#"{"input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]}]}"#,
            false,
            vec![r#""text":"TAIL""#, r#""role":"system""#, r#""role":"user""#],
        ),
    ];
    for (name, body, claude, want) in cases {
        let mut got = parse(body);
        assert!(
            inject_suffix(&mut got, "TAIL", claude),
            "{name}: did = false"
        );
        assert_body(&got, &want, &[]);
    }
    let mut not_json = Value::String("not json".into());
    assert!(
        !inject_suffix(&mut not_json, "TAIL", false),
        "unparseable body must not report a change"
    );
    assert_eq!(not_json, "not json");
}

// go: internal/tokensaver/prompts_custom_test.go::TestPrefixThenSuffixOrder
#[test]
fn prefix_then_suffix_order() {
    for (name, body, claude) in [
        (
            "chat",
            r#"{"messages":[{"role":"system","content":"base"},{"role":"user","content":"hi"}]}"#,
            false,
        ),
        ("claude", r#"{"system":"base","messages":[]}"#, true),
        ("responses", r#"{"instructions":"base","input":[]}"#, false),
        (
            "empty",
            r#"{"messages":[{"role":"user","content":"hi"}]}"#,
            false,
        ),
    ] {
        let mut got = parse(body);
        assert!(
            inject_prefix(&mut got, "HEAD", claude),
            "{name}: prefix did = false"
        );
        assert!(
            inject_suffix(&mut got, "TAIL", claude),
            "{name}: suffix did = false"
        );
        let text = system_text_of(&got, claude);
        assert!(text.starts_with("HEAD"), "{name}: {text:?}");
        assert!(text.ends_with("TAIL"), "{name}: {text:?}");
    }
}

// go: internal/tokensaver/prompts_custom_test.go::TestCustomPromptWithoutPairsKeepsTodayShape
#[test]
fn custom_prompt_without_pairs_keeps_today_shape() {
    for (name, body, lane, turns, claude) in [
        (
            "chat",
            r#"{"messages":[{"role":"system","content":"base"},{"role":"user","content":"hi"}]}"#,
            "messages",
            2,
            false,
        ),
        (
            "claude",
            r#"{"system":"base","messages":[{"role":"user","content":"hi"}]}"#,
            "messages",
            1,
            true,
        ),
        (
            "responses",
            r#"{"instructions":"base","input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]}]}"#,
            "input",
            1,
            false,
        ),
    ] {
        let mut got = parse(body);
        assert!(inject_prefix(&mut got, "HEAD", claude), "{name}");
        assert_eq!(
            got[lane].as_array().map(Vec::len),
            Some(turns),
            "{name}: {got}"
        );
        assert!(!got.to_string().contains("EX USER"), "{name}");
    }
}

// go: internal/tokensaver/prompts_custom_test.go::TestPonytailLevelsShareTheUpstreamDoctrine
#[test]
fn ponytail_levels_share_the_upstream_doctrine() {
    for level in ["lite", "full", "ultra"] {
        let got = get_ponytail_prompt(level);
        for want in [
            "shortcut: <the limit>, <when to upgrade>",
            "That is scope. Extra features are not.",
            "what you skipped or did not check",
        ] {
            assert!(got.contains(want), "level {level:?} lost {want:?}");
        }
    }
    assert_ne!(
        get_ponytail_prompt("ultra"),
        get_ponytail_prompt("full"),
        "ultra level lost its push-back line"
    );
    assert_ne!(
        get_ponytail_prompt("lite"),
        get_ponytail_prompt("full"),
        "lite level lost its smaller-option line"
    );
}
