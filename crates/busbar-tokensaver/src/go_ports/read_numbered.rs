use super::*;
use crate::read_numbered::{MIN_HIT_RATIO, compress_read_numbered, is_line_numbered_dump};

fn numbered_dump(lines: usize) -> String {
    (1..=lines)
        .map(|i| format!("{i:3}|content line {i} with some text"))
        .collect::<Vec<_>>()
        .join("\n")
}
fn plain_dump(lines: usize) -> String {
    (1..=lines)
        .map(|i| format!("plain content line {i} with some text"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// OpenAI chat body whose tool result belongs to `tool_name`; returns the compressed content and the changed flag.
fn tool_body_result(tool_name: &str, content: &str) -> (String, bool, Value) {
    let mut body = json!({"messages":[
        {"role":"assistant","tool_calls":[{"id":"call_1","type":"function","function":{"name":tool_name,"arguments":"{\"path\":\"/tmp/example.txt\"}"}}]},
        {"role":"tool","tool_call_id":"call_1","content":content}
    ]});
    let original = body.clone();
    let changed = apply(&mut body, &RTKConfig::default()).changed;
    assert_eq!(changed, body != original);
    (tool_content(&body), changed, original)
}

// go: internal/tokensaver/read_numbered_test.go::TestProtectedReadResultThatIsALineNumberedDumpIsUntouched
#[test]
fn protected_read_line_numbered_dump_untouched() {
    let content = numbered_dump(300);
    let (got, changed, _) = tool_body_result("read", &content);
    assert!(
        !changed,
        "a line-numbered dump under a protected tool must not be compressed"
    );
    assert_eq!(got, content);
}

// go: internal/tokensaver/read_numbered_test.go::TestProtectedGrepResultThatIsALineNumberedDumpIsUntouched
#[test]
fn protected_grep_line_numbered_dump_untouched() {
    let content = numbered_dump(300);
    let (got, changed, _) = tool_body_result("grep", &content);
    assert!(!changed);
    assert_eq!(got, content);
}

// go: internal/tokensaver/read_numbered_test.go::TestProtectedReadResultThatIsNotALineNumberedDumpIsUntouched
#[test]
fn protected_read_plain_dump_untouched() {
    let content = plain_dump(300);
    let (got, changed, _) = tool_body_result("read", &content);
    assert!(!changed, "a non-line-numbered read result was compressed");
    assert_eq!(got, content);
}

// go: internal/tokensaver/read_numbered_test.go::TestLineNumberedDumpBelowTheLineThresholdIsUntouched
#[test]
fn below_line_threshold_untouched() {
    for lines in [1, 100, 249] {
        let content = numbered_dump(lines);
        let (got, changed, _) = tool_body_result("read", &content);
        assert!(!changed, "{lines} lines");
        assert_eq!(got, content);
    }
}

// go: internal/tokensaver/read_numbered_test.go::TestLineNumberedDumpBelowTheHitRatioIsUntouched
#[test]
fn below_hit_ratio_untouched() {
    let content = (1..=300)
        .map(|i| {
            if i <= 69 {
                format!("{i:3}|content line {i} with some text")
            } else {
                format!("plain content line {i} with some text")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    const {
        assert!(
            69.0 / 100.0 < MIN_HIT_RATIO,
            "the fixture no longer exercises the ratio rule"
        )
    };
    let (got, changed, _) = tool_body_result("read", &content);
    assert!(!changed);
    assert_eq!(got, content);
}

// go: internal/tokensaver/read_numbered_test.go::TestGenericPathIsUnchangedForALineNumberedDump
#[test]
fn generic_path_unchanged_for_line_numbered_dump() {
    let content = numbered_dump(300);
    assert_eq!(with_command(&content, ""), with_command(&content, ""));
    let (got, changed, _) = tool_body_result("shell", &content);
    assert!(
        !changed,
        "commandless line-numbered output must not be smart-truncated"
    );
    assert_eq!(got, content);
}

// go: internal/tokensaver/read_numbered_test.go::TestLineNumberedShapeThresholds
#[test]
fn line_numbered_shape_thresholds() {
    assert!(is_line_numbered_dump(&numbered_dump(300)));
    assert!(!is_line_numbered_dump(&numbered_dump(249)));
    assert!(is_line_numbered_dump(&numbered_dump(250)));
    assert!(!is_line_numbered_dump(&plain_dump(300)));
    assert!(!is_line_numbered_dump(
        &"not a number | just a pipe\n".repeat(300)
    ));
}

// go: internal/tokensaver/read_numbered_test.go::TestCompressReadNumberedMatchesUpstreamShape
#[test]
fn compress_read_numbered_matches_upstream_shape() {
    let got = compress_read_numbered(&numbered_dump(400));
    let lines: Vec<&str> = got.split('\n').collect();
    assert_eq!(lines.len(), 120 + 1 + 60);
    assert_eq!(
        lines[120],
        format!("... +{} lines truncated (file continues)", 400 - 120 - 60)
    );
    let small = numbered_dump(100);
    assert_eq!(compress_read_numbered(&small), small);
}
