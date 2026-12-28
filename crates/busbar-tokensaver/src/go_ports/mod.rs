//! 1:1 ports of the Go `internal/tokensaver` and `internal/headroom` test files.

use crate::{CompressionResult, RTKConfig, apply, compress_text};
use serde_json::{Value, json};

mod base64_blob_filter;
mod build_cpp_filter;
mod build_go_filter;
mod build_ninja_filter;
mod cargo_build_filter;
mod caveman;
mod command_scoped_filter;
mod compact;
mod dedup;
mod devserver_requests_filter;
mod fixtures;
mod git_diff_lockfile_filter;
#[cfg(unix)] // reads process images from /proc
mod headroom_process;
mod hexdump_filter;
mod http_exchange_filter;
mod injection_toolresult;
mod journalctl_filter;
mod jvm_build_filter;
mod kubectl_conditions_filter;
mod kubectl_logs_filter;
mod legacy_shapes;
mod misc;
mod npm_ls_filter;
mod npm_test_filter;
mod p1_gateway_tools;
mod prompts_claude;
mod prompts_custom;
mod prompts_presets;
mod protected_tools;
mod rea_allow;
mod read_numbered;
mod rtk;
mod rtk_category_stats;
mod rtk_gate;
mod rtk_lossy;
mod rtk_network;
mod rtk_payload;
mod rtk_regression;
mod small_headroom;
mod sql_result_filter;
mod structured_output;
mod terraform_apply_filter;
mod test_coverage_filter;
mod tokensaver_compress;
mod tokensaver_inject;
mod truncate_boundary;
mod uv_install_filter;

/// `CompressTextWithCommand` with the default RTK config.
pub(crate) fn with_command(text: &str, command: &str) -> String {
    compress_text(text, command, "", &RTKConfig::default()).text
}

/// `CompressTextDetailedWithCommand` with the default RTK config.
pub(crate) fn detailed(text: &str, command: &str) -> CompressionResult {
    compress_text(text, command, "", &RTKConfig::default())
}

/// Number of lines in a body, ignoring the empty tail a trailing newline leaves.
pub(crate) fn body_line_count(body: &str) -> usize {
    if body.is_empty() {
        0
    } else {
        body.strip_suffix('\n').unwrap_or(body).split('\n').count()
    }
}

/// Drives the public request path with an OpenAI-shaped bash tool call + result.
pub(crate) fn tool_result_with(command: &str, content: &str, cfg: &RTKConfig) -> String {
    let mut body = json!({"messages":[
        {"role":"assistant","tool_calls":[{"id":"call_1","type":"function","function":{
            "name":"bash","arguments":json!({"command":command}).to_string()}}]},
        {"role":"tool","tool_call_id":"call_1","name":"bash","content":content}
    ]});
    apply(&mut body, cfg);
    tool_content(&body)
}

/// `rtkToolResult` with the default config.
pub(crate) fn tool_result(command: &str, content: &str) -> String {
    tool_result_with(command, content, &RTKConfig::default())
}

/// Extracts the tool message's text from a compressed body.
pub(crate) fn tool_content(body: &Value) -> String {
    body["messages"]
        .as_array()
        .and_then(|m| m.iter().find(|m| m["role"] == "tool"))
        .and_then(|m| m["content"].as_str())
        .expect("tool message")
        .to_owned()
}

/// Truncates a long body for assertion messages.
pub(crate) fn truncate_for_message(s: &str) -> String {
    s.chars().take(600).collect()
}

/// `toolRoundTrip`: one tool result through the request path; an empty tool name omits the name.
pub(crate) fn tool_round_trip(tool_name: &str, text: &str) -> String {
    let mut function = json!({"arguments": "{}"});
    if !tool_name.is_empty() {
        function["name"] = json!(tool_name);
    }
    let mut body = json!({"messages":[
        {"role":"assistant","content":null,"tool_calls":[{"id":"c1","type":"function","function":function}]},
        {"role":"tool","tool_call_id":"c1","content":text}
    ]});
    apply(&mut body, &RTKConfig::default());
    assert_eq!(body["messages"].as_array().map(Vec::len), Some(2));
    body["messages"][1]["content"]
        .as_str()
        .expect("tool content")
        .to_owned()
}

/// Go `CompressText`: the content-scoped legacy entry point.
pub(crate) fn compress_text_legacy(text: &str) -> String {
    if text.len() < crate::MIN_COMPRESS_SIZE {
        text.to_owned()
    } else {
        with_command(text, "")
    }
}

/// Go `longGitDiff`: a diff header plus `GitDiffMaxLines + 10` hunk lines.
pub(crate) fn long_git_diff() -> String {
    format!(
        "diff --git a/file.go b/file.go\n{}",
        "@@ -1 +1 @@ context\n".repeat(110)
    )
}
pub(crate) fn long_git_log() -> String {
    (0..210)
        .map(|i| format!("abc{i:04} some commit message\n"))
        .collect()
}
pub(crate) fn long_grep_output() -> String {
    (0..250)
        .map(|i| format!("file{}.go:{i}: content\n", i % 5))
        .collect()
}
pub(crate) fn long_tree_output() -> String {
    "├── some_file.go\n".repeat(210)
}
pub(crate) fn long_generic_text() -> String {
    "plain line of text without any special pattern\n".repeat(260)
}

/// `toolResultBody`: an assistant bash call carrying `command` plus the tool result, as a request body.
pub(crate) fn tool_result_body(command: &str, content: &str) -> Value {
    json!({"messages":[
        {"role":"assistant","tool_calls":[{"id":"call_1","type":"function","function":{"name":"bash","arguments":json!({"command":command}).to_string()}}]},
        {"role":"tool","tool_call_id":"call_1","name":"bash","content":content}
    ]})
}
