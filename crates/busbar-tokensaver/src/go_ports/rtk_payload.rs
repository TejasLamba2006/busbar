use super::*;
use crate::pipeline::normalize_tool_result;

fn pad_lines() -> String {
    (0..20)
        .map(|i| format!("unique output line {i} with some padding text"))
        .collect::<Vec<_>>()
        .join("\n")
}

// go: internal/tokensaver/rtk_payload_test.go::TestNormalizeStripsANSIAndTrailingWhitespace
#[test]
fn normalize_strips_ansi_and_trailing_whitespace() {
    let out = normalize_tool_result(&format!(
        "\x1b[32mGREEN\x1b[0m ok\x1b]0;title\x07   \n{}",
        pad_lines()
    ));
    assert!(!out.contains('\x1b'), "escape byte survived");
    assert_eq!(out.split('\n').next(), Some("GREEN ok"));
}

// go: internal/tokensaver/rtk_payload_test.go::TestNormalizeKeepsProgressRedrawFinalSegment
#[test]
fn normalize_keeps_progress_redraw_final_segment() {
    let out = normalize_tool_result(&format!(
        "progress 10%\rprogress 50%\rprogress 100%\n{}",
        pad_lines()
    ));
    assert!(out.contains("progress 100%"), "final redraw segment lost");
    assert!(
        !out.contains("progress 10%"),
        "superseded redraw segment kept"
    );
}

// go: internal/tokensaver/rtk_payload_test.go::TestNormalizeCRLFKeepsLineContent
#[test]
fn normalize_crlf_keeps_line_content() {
    let out = normalize_tool_result(&format!("line one   \r\nline two\r\n{}", pad_lines()));
    assert!(
        out.starts_with("line one\nline two\n"),
        "CRLF lines destroyed: {out:.60}"
    );
    assert!(!out.contains('\r'));
}

// go: internal/tokensaver/rtk_payload_test.go::TestNormalizeLeavesSubFloorTextUntouched
#[test]
fn normalize_leaves_sub_floor_text_untouched() {
    let input = "\x1b[31mred\x1b[0m  ";
    assert_eq!(normalize_tool_result(input), input);
}

// go: internal/tokensaver/rtk_payload_test.go::TestReadToolResultNeverTouched
#[test]
fn read_tool_result_never_touched() {
    let input = format!("\x1b[32m{}\x1b[0m", "x".repeat(600));
    assert_eq!(tool_round_trip("Read", &input), input);
}

// go: internal/tokensaver/rtk_payload_test.go::TestKnownToolOutputNormalized
#[test]
fn known_tool_output_normalized() {
    let input = format!(
        "\x1b[32m{}\x1b[0m",
        pad_lines().replace('\n', "\x1b[0m\n\x1b[32m")
    );
    let out = tool_round_trip("Bash", &input);
    assert!(
        !out.contains('\x1b'),
        "known-tool output not normalized: {out:.60}"
    );
    assert!(out.contains("unique output line 19"));
}

// go: internal/tokensaver/rtk_payload_test.go::TestUnknownToolResultUntouched
#[test]
fn unknown_tool_result_untouched() {
    let input = format!("\x1b[32m{}\x1b[0m", pad_lines());
    assert_eq!(tool_round_trip("", &input), input);
}

// go: internal/tokensaver/rtk_payload_test.go::TestTimestampedLogKeptVerbatim
#[test]
fn timestamped_log_kept_verbatim() {
    let mut input: String = (0..40)
        .map(|i| format!("2026-11-13 10:22:{i:02} INFO worker step {i} ok\n"))
        .collect();
    input.push_str("2026-11-13 10:23:59 ERROR database connection refused");
    assert_eq!(with_command(&input, ""), input);
}

// go: internal/tokensaver/rtk_payload_test.go::TestStackTraceKeptVerbatim
#[test]
fn stack_trace_kept_verbatim() {
    let input = [
        "TypeError: Cannot read properties of undefined (reading 'id')",
        "    at getUser (/app/src/user.js:42:17)",
        "    at main (/app/src/index.js:10:3)",
        &"padding ".repeat(80),
    ]
    .join("\n");
    assert_eq!(with_command(&input, ""), input);
}

// go: internal/tokensaver/rtk_payload_test.go::TestGoTestJSONDropsPassingOutputKeepsCounts
#[test]
fn go_test_json_drops_passing_output_keeps_counts() {
    let long_expected = format!("        expected: {}", "x".repeat(180));
    let long_got = format!("        got:      {}", "y".repeat(180));
    let quote = |s: &str| serde_json::to_string(s).expect("quote");
    let input = [
        r#"{"Action":"start","Package":"example.com/proj"}"#.to_owned(),
        r#"{"Action":"run","Package":"example.com/proj","Test":"TestOK"}"#.into(),
        r#"{"Action":"output","Package":"example.com/proj","Test":"TestOK","Output":"=== RUN   TestOK\n"}"#.into(),
        r#"{"Action":"output","Package":"example.com/proj","Test":"TestOK","Output":"--- PASS: TestOK (0.00s)\n"}"#.into(),
        r#"{"Action":"pass","Package":"example.com/proj","Test":"TestOK","Elapsed":0}"#.into(),
        r#"{"Action":"run","Package":"example.com/proj","Test":"TestFail"}"#.into(),
        r#"{"Action":"output","Package":"example.com/proj","Test":"TestFail","Output":"=== RUN   TestFail\n"}"#.into(),
        r#"{"Action":"output","Package":"example.com/proj","Test":"TestFail","Output":"    main_test.go:42: values differ\n"}"#.into(),
        format!(r#"{{"Action":"output","Package":"example.com/proj","Test":"TestFail","Output":{}}}"#, quote(&format!("{long_expected}\n"))),
        format!(r#"{{"Action":"output","Package":"example.com/proj","Test":"TestFail","Output":{}}}"#, quote(&format!("{long_got}\n"))),
        r#"{"Action":"output","Package":"example.com/proj","Test":"TestFail","Output":"--- FAIL: TestFail (0.00s)\n"}"#.into(),
        r#"{"Action":"fail","Package":"example.com/proj","Test":"TestFail","Elapsed":0}"#.into(),
        r#"{"Action":"fail","Package":"example.com/proj","Elapsed":0.1}"#.into(),
    ]
    .join("\n");
    let out = with_command(&input, "go test ./...");
    assert!(
        out.contains("Go test: 1 passed, 1 failed in 1 packages"),
        "{out:.120}"
    );
    assert!(
        !out.contains("--- PASS: TestOK"),
        "passing-test output kept"
    );
    for want in [
        "main_test.go:42: values differ",
        long_expected.trim(),
        long_got.trim(),
        "--- FAIL: TestFail",
    ] {
        assert!(
            out.contains(want),
            "failed-test payload {want:?} dropped: {out:.200}"
        );
    }
}

// go: internal/tokensaver/rtk_payload_test.go::TestCategoryControlsStillCompress
#[test]
fn category_controls_still_compress() {
    let build = format!(
        "{}error: could not compile\n",
        "Compiling crate v0.1.0\n".repeat(20)
    );
    assert!(crate::category::build(&build).contains("more Compiling"));
    let py = format!(
        "============================= test session starts =============================\ntests/test_user.py ..F                                                   [100%]\n================================== FAILURES ===================================\nE       AssertionError: {}\n",
        "v".repeat(300)
    );
    let out = with_command(&py, "pytest");
    assert!(
        !out.contains("test session starts"),
        "pytest header no longer dropped: {out:.120}"
    );
    assert!(
        out.contains(&"v".repeat(300)),
        "pytest failure payload dropped"
    );
    let logs = "2026-11-13 10:20:00 INFO app started\n".repeat(40);
    assert!(
        with_command(&logs, "docker logs web").len() < logs.len(),
        "docker logs command-scoped compression lost"
    );
}
