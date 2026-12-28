//! Deterministic agent-loop detection over a tool-call history (Go
//! `internal/detection`). Only the trailing window of calls is inspected so an
//! old exploratory run cannot flag a healthy session.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::Serialize;
use serde_json::Value;

const TRAILING_WINDOW: usize = 15;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FindingSeverity {
    Warning,
    Critical,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LoopFinding {
    pub rule: &'static str,
    pub severity: FindingSeverity,
    pub message: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub tool: String,
    #[serde(skip_serializing_if = "is_zero")]
    pub count: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolCallItem {
    pub id: String,
    pub name: String,
    pub arguments: String,
    pub error: String,
}

fn truncate_rune_safe(s: &str, max_runes: usize) -> String {
    match s.char_indices().nth(max_runes) {
        Some((at, _)) => format!("{}...", &s[..at]),
        None => s.to_owned(),
    }
}

pub fn detect_loops(tools: &[ToolCallItem], last_error: &str) -> Vec<LoopFinding> {
    let mut findings = Vec::new();
    let window = &tools[tools.len().saturating_sub(TRAILING_WINDOW)..];
    if window.is_empty() {
        return findings;
    }

    // Rule 1: the same tool with identical arguments 3+ times in a row.
    let mut i = 0;
    while i < window.len() {
        let name = &window[i].name;
        if name.is_empty() {
            i += 1;
            continue;
        }
        let end = window[i + 1..]
            .iter()
            .position(|t| t.name != *name)
            .map_or(window.len(), |n| i + 1 + n);
        let first = window[i].arguments.trim();
        let same_args = window[i + 1..end]
            .iter()
            .all(|t| t.arguments.trim() == first);
        let length = end - i;
        if same_args && length >= 3 {
            findings.push(LoopFinding {
                rule: "consecutive_tool",
                severity: FindingSeverity::Critical,
                message: format!(
                    "Stuck loop: \"{name}\" called with identical arguments {length} times in a row"
                ),
                tool: name.clone(),
                count: length,
            });
        }
        i = end;
    }

    // Rule 2: trailing 2-tool (x3) and 3-tool (x2) cycles.
    for block in 2..=3usize {
        let reps = if block == 2 { 3 } else { 2 };
        let needed = block * reps;
        if window.len() < needed {
            continue;
        }
        let tail = &window[window.len() - needed..];
        let names: Vec<&str> = tail[..block].iter().map(|t| t.name.as_str()).collect();
        let repeated = tail
            .iter()
            .enumerate()
            .all(|(n, t)| !t.name.is_empty() && t.name == names[n % block]);
        if repeated && names.iter().collect::<HashSet<_>>().len() >= 2 {
            findings.push(LoopFinding {
                rule: "cycle_pattern",
                severity: FindingSeverity::Critical,
                message: format!(
                    "Possible loop: pattern [{}] repeated {reps} times",
                    names.join(", ")
                ),
                tool: String::new(),
                count: reps,
            });
        }
    }

    // Rule 3: the same error signature 3+ times (BTreeMap = sorted, like Go).
    let mut counts = BTreeMap::<String, usize>::new();
    for error in window.iter().map(|t| t.error.as_str()).chain([last_error]) {
        let error = error.trim();
        if !error.is_empty() {
            *counts.entry(truncate_rune_safe(error, 100)).or_default() += 1;
        }
    }
    for (sig, count) in counts.into_iter().filter(|(_, c)| *c >= 3) {
        findings.push(LoopFinding {
            rule: "repeated_error",
            severity: FindingSeverity::Critical,
            message: format!("Error \"{sig}\" occurred {count} times"),
            tool: String::new(),
            count,
        });
    }
    findings
}

fn is_genuine_error(content: &str, is_err_flag: bool) -> bool {
    const MARKERS: [&str; 13] = [
        "exit code 1",
        "exit code 2",
        "exit code 127",
        "exit status",
        "command not found",
        "no such file or directory",
        "syntaxerror:",
        "typeerror:",
        "referenceerror:",
        "permission denied",
        "fatal error:",
        "panic:",
        "traceback (most recent call last):",
    ];
    is_err_flag || {
        let lower = content.to_lowercase();
        MARKERS.iter().any(|m| lower.contains(m))
    }
}

fn str_field<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// Extracts tool calls from OpenAI-shaped `messages`, covering both
/// `tool_calls` and Anthropic `tool_use` / `tool_result` content blocks.
pub fn extract_tool_calls_from_messages(messages: &[Value]) -> Vec<ToolCallItem> {
    let mut tools: Vec<ToolCallItem> = Vec::new();
    let mut index_by_id: HashMap<String, usize> = HashMap::new();

    fn attach(
        tools: &mut [ToolCallItem],
        index_by_id: &HashMap<String, usize>,
        id: &str,
        content: &str,
    ) {
        let target = index_by_id
            .get(id)
            .copied()
            .filter(|&n| n < tools.len())
            .or(tools.len().checked_sub(1));
        if let Some(n) = target {
            tools[n].error = content.to_owned();
        }
    }

    for m in messages {
        for tc in m
            .get("tool_calls")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let id = str_field(tc, "id");
            let function = tc.get("function").unwrap_or(&Value::Null);
            if !id.is_empty() {
                index_by_id.insert(id.to_owned(), tools.len());
            }
            tools.push(ToolCallItem {
                id: id.to_owned(),
                name: str_field(function, "name").to_owned(),
                arguments: str_field(function, "arguments").to_owned(),
                error: String::new(),
            });
        }

        for block in m
            .get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|b| b.is_object())
        {
            match str_field(block, "type") {
                "tool_use" => {
                    let id = str_field(block, "id");
                    let arguments = block
                        .get("input")
                        .filter(|v| !v.is_null())
                        .map(Value::to_string)
                        .unwrap_or_default();
                    if !id.is_empty() {
                        index_by_id.insert(id.to_owned(), tools.len());
                    }
                    tools.push(ToolCallItem {
                        id: id.to_owned(),
                        name: str_field(block, "name").to_owned(),
                        arguments,
                        error: String::new(),
                    });
                }
                "tool_result" => {
                    let content = match block.get("content") {
                        Some(Value::String(s)) => s.clone(),
                        Some(Value::Array(subs)) => subs
                            .iter()
                            .filter_map(|s| s.get("text").and_then(Value::as_str))
                            .fold(String::new(), |acc, t| acc + t + " "),
                        _ => String::new(),
                    };
                    let flagged = block.get("is_error").and_then(Value::as_bool) == Some(true);
                    if is_genuine_error(&content, flagged) {
                        attach(
                            &mut tools,
                            &index_by_id,
                            str_field(block, "tool_use_id"),
                            &content,
                        );
                    }
                }
                _ => {}
            }
        }

        if str_field(m, "role") == "tool" && !tools.is_empty() {
            let content = m.get("content").and_then(Value::as_str).unwrap_or_default();
            if is_genuine_error(content, false) {
                attach(
                    &mut tools,
                    &index_by_id,
                    str_field(m, "tool_call_id"),
                    content,
                );
            }
        }
    }
    tools
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call(name: &str, args: &str) -> ToolCallItem {
        ToolCallItem {
            name: name.into(),
            arguments: args.into(),
            ..ToolCallItem::default()
        }
    }

    // go: internal/detection/detect_test.go::TestDetectLoops_ConsecutiveToolSameArgs
    #[test]
    fn detect_loops_consecutive_tool_same_args() {
        let tools = vec![call("Bash", r#"{"command":"pytest"}"#); 3];
        let findings = detect_loops(&tools, "");
        assert_eq!(findings[0].rule, "consecutive_tool");
        assert_eq!(findings[0].severity, FindingSeverity::Critical);
    }

    // go: internal/detection/detect_test.go::TestDetectLoops_ConsecutiveToolDifferentArgsNotLoop
    #[test]
    fn detect_loops_consecutive_tool_different_args_not_loop() {
        let tools: Vec<_> = ["a", "b", "c", "d", "e"]
            .iter()
            .map(|f| call("Read", &format!(r#"{{"file_path":"{f}.go"}}"#)))
            .collect();
        assert_eq!(detect_loops(&tools, ""), vec![]);
    }

    // go: internal/detection/detect_test.go::TestDetectLoops_SameToolDifferentArgsNeverFlagsEvenAt15
    #[test]
    fn detect_loops_same_tool_different_args_never_flags_even_at_15() {
        let commands = [
            "grep socketFile",
            "grep ResolveDataDir",
            "grep capabilityLen",
            "grep mcode-auth-lease-v1.sock",
            "grep capabilityFile",
            "grep isBase64URL",
            "grep claudeIdentityRegex",
            "git diff media.go",
            "git diff live_catalog.go",
            "grep fallback",
            "grep ResolveEndpoint",
            "grep socketFile runDir",
            "grep capabilityLen cap",
            "grep truncateRuneSafe",
            "git diff usage.go",
        ];
        let tools: Vec<_> = commands
            .iter()
            .map(|c| call("terminal", &format!(r#"{{"command":"{c}"}}"#)))
            .collect();
        assert_eq!(detect_loops(&tools, ""), vec![]);
    }

    // go: internal/detection/detect_test.go::TestDetectLoops_SameArgsStillFlagsAtAnyLength
    #[test]
    fn detect_loops_same_args_still_flags_at_any_length() {
        for n in [3, 5, 15] {
            let tools = vec![call("terminal", r#"{"command":"pytest"}"#); n];
            let findings = detect_loops(&tools, "");
            assert_eq!(findings[0].rule, "consecutive_tool", "n={n}");
            assert_eq!(findings[0].severity, FindingSeverity::Critical);
            assert_eq!(findings[0].count, n);
        }
    }

    // go: internal/detection/detect_test.go::TestDetectLoops_CyclePattern
    #[test]
    fn detect_loops_cycle_pattern() {
        let tools: Vec<_> = (0..3)
            .flat_map(|_| [call("Read", "f.go"), call("Edit", "f.go")])
            .collect();
        let findings = detect_loops(&tools, "");
        assert_eq!(findings[0].rule, "cycle_pattern");
        assert_eq!(
            findings[0].message,
            "Possible loop: pattern [Read, Edit] repeated 3 times"
        );
    }

    // go: internal/detection/detect_test.go::TestDetectLoops_RepeatedError
    #[test]
    fn detect_loops_repeated_error() {
        let tools: Vec<_> = ["ToolA", "ToolB", "ToolC"]
            .iter()
            .map(|n| ToolCallItem {
                name: (*n).into(),
                error: "command not found: pytest".into(),
                ..ToolCallItem::default()
            })
            .collect();
        let findings = detect_loops(&tools, "");
        assert!(
            findings
                .iter()
                .any(|f| f.rule == "repeated_error" && f.count == 3)
        );
    }

    // go: internal/detection/detect_test.go::TestDetectLoops_IgnoresAncientLoopsInPastTurns
    #[test]
    fn detect_loops_ignores_ancient_loops_in_past_turns() {
        let mut tools = vec![call("Read", "same.go"); 3];
        let names = ["Bash", "Grep", "Read", "Edit"];
        for i in 0..20u8 {
            tools.push(call(
                names[usize::from(i) % 4],
                &char::from(b'a' + i).to_string(),
            ));
        }
        assert_eq!(detect_loops(&tools, ""), vec![]);
    }

    // go: internal/detection/detect_test.go::TestExtractToolCallsFromAnthropicMessages
    #[test]
    fn extract_tool_calls_from_anthropic_messages() {
        let msgs = vec![
            json!({"role":"assistant","content":[{"type":"tool_use","id":"toolu_01","name":"Bash",
                "input":{"command":"cat /nonexistent"}}]}),
            json!({"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_01",
                "content":"cat: /nonexistent: No such file or directory","is_error":true}]}),
        ];
        let tools = extract_tool_calls_from_messages(&msgs);
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "Bash");
        assert_eq!(
            tools[0].error,
            "cat: /nonexistent: No such file or directory"
        );
        assert_eq!(tools[0].arguments, r#"{"command":"cat /nonexistent"}"#);
    }
}
