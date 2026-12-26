#[cfg(test)]
mod tests {
    use crate::{RTKConfig, compress_text, deduplicate_lines, detect_category};
    use serde_json::json;

    #[test]
    fn ports_rtk_dedup_and_category_tables() {
        let (output, changed) =
            deduplicate_lines("log line 1\nrepeat\nrepeat\nrepeat\nrepeat\nlog line 2");
        assert!(changed);
        assert!(output.contains("... (repeated 3 times)"));
        assert!(output.contains("log line 1") && output.contains("log line 2"));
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

    #[test]
    fn ports_rtk_compress_calls_and_limits() {
        let mut body = json!({"messages":[{"role":"tool","content":"some build log line with lots of information\n".repeat(50)}]});
        let original = serde_json::to_vec(&body).unwrap();
        let config = RTKConfig::default();
        assert!(crate::apply(&mut body, &config).changed);
        assert!(serde_json::to_vec(&body).unwrap().len() < original.len());

        let unique = (0..300)
            .map(|i| {
                format!(
                    "unique_log_line_with_content_identifying_step_{}\n",
                    char::from(b'a' + (i % 26) as u8)
                )
            })
            .collect::<String>();
        assert!(unique.len() > 8000);
        assert!(
            !compress_text(&unique, "", "", &config)
                .text
                .contains("... (output truncated at")
        );
        let under_limit = (0..150)
            .map(|i| format!("alpha beta gamma delta plain line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !compress_text(&under_limit, "", "", &config)
                .text
                .contains("lines truncated")
        );

        let status = compress_text(
            "On branch dev\n  (use \"git add <file>...\" to include in what will be committed)\n  modified: internal/db/settings.go\n",
            "",
            "",
            &config,
        );
        assert_eq!(status.detected_category, "git");
        assert!(
            status.original_tokens > 0 && status.compressed_tokens > 0 && status.saved_tokens > 0
        );
        assert!(!status.text.contains("use \"git add"));
    }

    #[test]
    fn compact_tool_results_are_written_to_user_body() {
        let long_output = format!(
            "diff --git a/file b/file\n{}",
            "@@ -1 +1 @@ context\n".repeat(300)
        );
        let mut body = json!({"messages":[{"role":"tool","content":long_output}]});
        assert!(crate::apply(&mut body, &RTKConfig::default()).changed);
        let output = body["messages"][0]["content"].as_str().unwrap();
        assert!(output.contains("... ("));
    }
}
