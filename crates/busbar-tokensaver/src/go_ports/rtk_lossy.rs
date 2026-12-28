use super::*;

fn big_pytest_output() -> String {
    let mut s = String::from(
        "============================= test session starts =============================\nplatform linux -- Python 3.12.0, pytest-8.0.0\ncollected 300 items\n\n",
    );
    s.push_str(
        &"tests/test_mod.py ..                                                       [ 50%]\n"
            .repeat(200),
    );
    s.push_str("\n================================== FAILURES ===================================\n______________________________ test_critical ______________________________\n    def test_critical():\n>       assert compute() == 42\n");
    s.push_str(&format!(
        "E       AssertionError: expected a very long value {}\n",
        "x".repeat(200)
    ));
    s.push_str("tests/test_mod.py:99: AssertionError\n=========================== short test summary info ===========================\nFAILED tests/test_mod.py::test_critical - AssertionError\n========================= 1 failed, 299 passed in 0.42s =========================\n");
    s
}

fn tail(s: &str) -> &str {
    let mut start = s.len().saturating_sub(200);
    while !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}

// go: internal/tokensaver/rtk_lossy_test.go::TestPytestFailuresKeptVerbatim
#[test]
fn pytest_failures_kept_verbatim() {
    let out = with_command(&big_pytest_output(), "pytest");
    assert!(
        out.contains("FAILURES"),
        "FAILURES section dropped entirely"
    );
    assert!(
        out.contains(&"x".repeat(200)),
        "long assertion line was truncated/dropped: {}",
        tail(&out)
    );
    assert!(
        out.contains("FAILED tests/test_mod.py::test_critical"),
        "FAILED summary line dropped: {}",
        tail(&out)
    );
}

// go: internal/tokensaver/rtk_lossy_test.go::TestPytestBOMStillDetected
#[test]
fn pytest_bom_still_detected() {
    let out = with_command(&format!("\u{feff}{}", big_pytest_output()), "pytest");
    assert!(
        out.contains(&"x".repeat(200)),
        "BOM hid the failure section: {}",
        tail(&out)
    );
}

// go: internal/tokensaver/rtk_lossy_test.go::TestPytestANSIStrippedFailureKept
#[test]
fn pytest_ansi_stripped_failure_kept() {
    let input = format!(
        "=== test session starts ===\n\x1b[31m================================== FAILURES ===================================\x1b[0m\nE       AssertionError: \x1b[1mboom\x1b[0m {}\n========================= 1 failed in 0.42s =========================\n",
        "y".repeat(120)
    );
    let out = with_command(&input, "pytest");
    assert!(!out.contains("\x1b["), "ANSI escapes survived: {out:?}");
    assert!(
        out.contains(&"y".repeat(120)),
        "failure line dropped: {out:.200}"
    );
}

// go: internal/tokensaver/rtk_lossy_test.go::TestGoTestFailuresKeptVerbatim
#[test]
fn go_test_failures_kept_verbatim() {
    let mut input = String::new();
    for i in 0..100 {
        input.push_str(&format!(
            "=== RUN   TestOK{i}\n--- PASS: TestOK{i} (0.00s)\n"
        ));
    }
    input.push_str(
        "=== RUN   TestFail\n--- FAIL: TestFail (0.00s)\n    main_test.go:42: values differ\n",
    );
    input.push_str(&format!(
        "        expected: {}\n        got:      {}\nFAIL\t./pkg\t0.1s\n",
        "x".repeat(180),
        "y".repeat(180)
    ));
    let out = with_command(&input, "go test ./...");
    assert!(out.contains("main_test.go:42: values differ"), "{out:.300}");
    assert!(
        out.contains(&"x".repeat(180)) && out.contains(&"y".repeat(180)),
        "long diff lines dropped"
    );
    assert!(out.contains("FAIL\t./pkg"), "package FAIL line dropped");
}

// go: internal/tokensaver/rtk_lossy_test.go::TestBuildOutputKeepsUnrecognizedLines
#[test]
fn build_output_keeps_unrecognized_lines() {
    let mut input: String = (0..300)
        .map(|i| format!("Compiling crate{i} v0.1.0\n"))
        .collect();
    input.push_str(
        "Step 7: custom pipeline note the model must see\nmake: *** [Makefile:10: all] Error 1\n",
    );
    let out = with_command(&input, "make");
    assert!(
        out.contains("Step 7: custom pipeline note"),
        "unrecognized line dropped"
    );
    assert!(
        out.contains("make: *** [Makefile:10: all] Error 1"),
        "error line dropped"
    );
}

// go: internal/tokensaver/rtk_lossy_test.go::TestLossyFiltersDisabled
#[test]
fn lossy_filters_disabled() {
    let mut diff = String::from("diff --git a/f b/f\n");
    for i in 0..150 {
        diff.push_str(&format!("+line {i}\n"));
    }
    assert_eq!(compress_text_legacy(&diff), diff, "git-diff was truncated");
    let mut log = String::from("abcdef1234567890 commit msg\n");
    for i in 0..250 {
        log.push_str(&format!("{}abcdef commit {i}\n", 1_000_000 + i));
    }
    assert_eq!(compress_text_legacy(&log), log, "git-log was truncated");
    let plain: String = (0..260)
        .map(|i| format!("plain output line {i}\n"))
        .collect();
    assert_eq!(
        compress_text_legacy(&plain),
        plain,
        "smart-truncate fallthrough still truncates"
    );
}

// go: internal/tokensaver/rtk_lossy_test.go::TestGitStatusPaddedNumberedUntouched
#[test]
fn git_status_padded_numbered_untouched() {
    let input = "   1\tfoo.go\n   2\tbar.go\n  10\tbaz.go\n";
    assert_eq!(crate::category::git_status(input), input);
}

// go: internal/tokensaver/rtk_lossy_test.go::TestReadFileToolExempt
#[test]
fn read_file_tool_exempt() {
    let mut content = String::from("diff --git a/f b/f\n");
    for i in 0..150 {
        content.push_str(&format!("+line {i}\n"));
    }
    let body = serde_json::to_vec(&json!({"messages":[
        {"role":"assistant","tool_calls":[{"id":"c1","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"f\"}"}}]},
        {"role":"tool","tool_call_id":"c1","content":content}
    ]}))
    .expect("marshal");
    let (_, changed) = crate::compress_messages(&body);
    assert!(!changed, "read_file output was compressed");
}
