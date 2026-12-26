use super::*;

// go: internal/tokensaver/protected_tools_test.go::TestProtectedToolNamesAreCaseInsensitive
#[test]
fn protected_tool_names_are_case_insensitive() {
    for name in [
        "Read", "read", "READ", "rEaD", "Grep", "grep", "GREP", "Edit", "edit", "Write", "write",
        "patch", "PATCH", "Patch", "anchor", "ANCHOR", "glob", "GLOB", "Glob", "view", "VIEW",
        "list_dir", "LIST_DIR",
    ] {
        assert!(crate::protected(name), "protected({name:?}) = false");
    }
}

// go: internal/tokensaver/protected_tools_test.go::TestUnrelatedToolsAreNotProtected
#[test]
fn unrelated_tools_are_not_protected() {
    for name in ["", "bash", "shell", "Bash", "webfetch", "  "] {
        assert!(!crate::protected(name), "protected({name:?}) = true");
    }
}

// go: internal/tokensaver/protected_tools_test.go::TestOpenAIToolErrorIsDetected
#[test]
fn openai_tool_error_is_detected() {
    for content in [
        "Error: command not found",
        "Exception: null pointer",
        "Traceback (most recent call last):\n  File \"x.py\", line 1",
        "  Error: indented error still an error",
    ] {
        assert!(
            crate::is_error(&json!({"role":"tool","tool_call_id":"call_1","content":content})),
            "{content:?}"
        );
    }
}

// go: internal/tokensaver/protected_tools_test.go::TestNormalToolResultIsNotAnError
#[test]
fn normal_tool_result_is_not_an_error() {
    for content in [
        "file.txt:12: the error was handled by the caller",
        "2 errors and 0 warnings",
        "no problems here",
        "",
    ] {
        assert!(
            !crate::is_error(&json!({"role":"tool","tool_call_id":"call_1","content":content})),
            "{content:?}"
        );
    }
}

// go: internal/tokensaver/protected_tools_test.go::TestAnthropicStructuredErrorFlagsStillWork
#[test]
fn anthropic_structured_error_flags_still_work() {
    assert!(crate::is_error(
        &json!({"type":"tool_result","is_error":true})
    ));
    assert!(crate::is_error(
        &json!({"type":"tool_result","isError":true})
    ));
    assert!(crate::is_error(
        &json!({"type":"tool_result","status":"Error"})
    ));
    assert!(!crate::is_error(
        &json!({"type":"tool_result","is_error":false})
    ));
}
