use super::*;
use regex::Regex;

fn package_json(entries: usize) -> String {
    let mut b = String::from("{\n  \"name\": \"demo-service\",\n  \"dependencies\": {\n");
    for i in 0..entries {
        let sep = if i == entries - 1 { "" } else { "," };
        b.push_str(&format!("    \"package{i:02}\": \"^1.0.0\"{sep}\n"));
    }
    b.push_str("  },\n  \"engines\": {\n    \"node\": \">=20.0.0\"\n  }\n}\n");
    b
}

/// Log body of distinct lines; the line at `at` is the diagnostic one.
fn log_body(lines: usize, at: usize, diagnostic: &str) -> String {
    (0..lines)
        .map(|i| {
            if i == at {
                format!("{diagnostic}\n")
            } else {
                format!("service {i} healthy\n")
            }
        })
        .collect()
}

// go: internal/tokensaver/rtk_regression_test.go::TestRTK_NeverCorruptsStructuredOutputSelectedByCommand
#[test]
fn never_corrupts_structured_output_selected_by_command() {
    for command in ["cat package.json", "jq . package.json", "cat ./config.json"] {
        let content = package_json(30);
        let got = tool_result(command, &content);
        assert_eq!(
            got, content,
            "a JSON document was rewritten under {command}"
        );
        assert!(serde_json::from_str::<Value>(&got).is_ok());
    }
}

// go: internal/tokensaver/rtk_regression_test.go::TestRTK_NeverCorruptsStructuredOutputWithoutACommand
#[test]
fn never_corrupts_structured_output_without_a_command() {
    let content = package_json(30);
    assert_eq!(detailed(&content, "").text, content);
}

// go: internal/tokensaver/rtk_regression_test.go::TestRTK_TruncationKeepsTheDiagnosticLine
#[test]
fn truncation_keeps_the_diagnostic_line() {
    let content = log_body(401, 200, "ERROR failed to connect to database");
    let got = tool_result("docker compose up", &content);
    assert!(
        got.contains("ERROR failed to connect to database"),
        "{}",
        truncate_for_message(&got)
    );
}

// go: internal/tokensaver/rtk_regression_test.go::TestRTK_TruncationKeepsOnlyTheDiagnostics
#[test]
fn truncation_keeps_only_the_diagnostics() {
    let got = tool_result(
        "docker compose up",
        &log_body(401, 200, "ERROR database unreachable"),
    );
    assert!(
        got.contains("ERROR database unreachable"),
        "{}",
        truncate_for_message(&got)
    );
    let got = tool_result(
        "docker compose up",
        &log_body(401, 200, "DEBUG tracing span 42"),
    );
    assert!(
        !got.contains("DEBUG tracing span 42"),
        "{}",
        truncate_for_message(&got)
    );
}

// go: internal/tokensaver/rtk_regression_test.go::TestRTK_TruncationStaysBounded
#[test]
fn truncation_stays_bounded() {
    let content: String = (0..400)
        .map(|i| format!("ERROR service {i} failed\n"))
        .collect();
    let got = tool_result("docker compose up", &content);
    assert!(
        got.len() < content.len(),
        "{} -> {}",
        content.len(),
        got.len()
    );
    assert!(
        got.contains("lines truncated"),
        "{}",
        truncate_for_message(&got)
    );
}

// go: internal/tokensaver/rtk_regression_test.go::TestRTK_TruncationMarkerCountsTheDroppedLines
#[test]
fn truncation_marker_counts_the_dropped_lines() {
    let content = log_body(601, 300, "ERROR database unreachable");
    let got = tool_result("docker compose up", &content);
    let marker = Regex::new(r"\((\d+) lines truncated").expect("regex");
    let claimed: usize = marker.captures(&got).unwrap_or_else(|| {
        panic!(
            "the truncation marker is missing:\n{}",
            truncate_for_message(&got)
        )
    })[1]
        .parse()
        .expect("marker count");
    let dropped = body_line_count(&content) - (body_line_count(&got) - 1);
    assert_eq!(claimed, dropped, "{}", truncate_for_message(&got));
    assert!(got.contains("ERROR database unreachable"));
}
