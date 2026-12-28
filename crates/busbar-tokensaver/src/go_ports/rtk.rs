use super::*;
use crate::{deduplicate_lines, detect_category};

// go: internal/tokensaver/rtk_test.go::TestRTK_DeduplicateLines
#[test]
fn deduplicate_lines_reports_repetition() {
    let (out, did) = deduplicate_lines("log line 1\nrepeat\nrepeat\nrepeat\nrepeat\nlog line 2");
    assert!(did);
    assert!(out.contains("... (repeated 3 times)"), "{out}");
    assert!(
        out.contains("log line 1") && out.contains("log line 2"),
        "{out}"
    );
}

// go: internal/tokensaver/rtk_test.go::TestRTK_DetectCategory
#[test]
fn detect_category_cases() {
    for (name, input, expected) in [
        (
            "git diff",
            "diff --git a/foo.go b/foo.go\n--- a/foo.go\n+++ b/foo.go",
            "git",
        ),
        (
            "git status",
            "On branch main\nChanges not staged for commit:\n  modified: main.go",
            "git",
        ),
        (
            "tsc error",
            "src/index.ts:14:5 - error TS2322: Type 'string' is not assignable to type 'number'.",
            "build",
        ),
        (
            "go build error",
            "main.go:42:10: undefined: SomeService",
            "build",
        ),
        (
            "jest test",
            "FAIL src/app.test.ts\n  ● Test suite\nTests: 1 failed, 4 passed",
            "test",
        ),
        (
            "pytest",
            "=== FAILURES ===\n____ test_login ____\nFAILED test_app.py::test_login",
            "test",
        ),
        (
            "pip requirement",
            "Requirement already satisfied: requests in /usr/lib/python",
            "package",
        ),
        (
            "npm warning",
            "npm WARN deprecated package\nadded 15 packages in 2s",
            "package",
        ),
        (
            "docker ps",
            "CONTAINER ID   IMAGE          COMMAND    CREATED\n123abc456def   nginx:latest   \"nginx\"   2 hours ago",
            "docker",
        ),
    ] {
        assert_eq!(detect_category(input), expected, "{name}");
    }
}

// go: internal/tokensaver/rtk_test.go::TestRTK_CompressTextDetailed
#[test]
fn compress_text_detailed() {
    let input = format!(
        "On branch dev\n  (use \"git add <file>...\" to include in what will be committed)\n  modified: internal/db/settings.go\n{}",
        "repeated log line\n".repeat(10)
    );
    let res = detailed(&input, "");
    assert_eq!(res.detected_category, "git");
    assert!(res.original_tokens > 0 && res.compressed_tokens > 0);
    assert!(res.saved_tokens > 0, "{res:?}");
    assert!(!res.text.contains("use \"git add"));
}

// go: internal/tokensaver/rtk_test.go::TestRTK_CompressMessagesWithConfig
#[test]
fn compress_messages_with_config_shrinks_body() {
    let body = serde_json::to_vec(&json!({"messages":[{"role":"tool","content":"some build log line with lots of information\n".repeat(50)}]}))
        .expect("marshal");
    let (out, changed) = crate::compress_messages_with_config(&body, &RTKConfig::default(), None);
    assert!(
        changed,
        "expected CompressMessagesWithConfig to compress large input"
    );
    assert!(out.len() < body.len());
}

// go: internal/tokensaver/rtk_test.go::TestRTK_NoCharTruncationUnder10MB
#[test]
fn no_char_truncation_under_10mb() {
    let text: String = (0..300)
        .map(|i| {
            format!(
                "unique_log_line_with_content_identifying_step_{}\n",
                char::from(b'a' + (i % 26) as u8)
            )
        })
        .collect();
    assert!(text.len() > 8000);
    let res = detailed(&text, "");
    assert!(
        !res.text.contains("... (output truncated at"),
        "output was aggressively char-truncated"
    );
}

// go: internal/tokensaver/rtk_test.go::TestRTK_NoSmartTruncationUnder250Lines
#[test]
fn no_smart_truncation_under_250_lines() {
    let text = (0..150)
        .map(|i| format!("alpha beta gamma delta plain line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let res = detailed(&text, "");
    assert!(
        !res.text.contains("lines truncated"),
        "techs={:?}",
        res.techniques_used
    );
}
