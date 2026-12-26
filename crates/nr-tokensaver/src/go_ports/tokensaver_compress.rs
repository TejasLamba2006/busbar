use super::*;
use crate::{compress_messages, compress_messages_with_config};

fn marshal(v: &Value) -> Vec<u8> {
    serde_json::to_vec(v).expect("marshal")
}
fn decode(out: &[u8]) -> Value {
    serde_json::from_slice(out).expect("valid JSON output")
}
fn contains_marker(v: &Value) {
    let s = v.as_str().expect("string");
    assert!(s.contains("... ("), "{}", truncate_for_message(s));
}
fn cfg_with(filter: &str, enabled: bool) -> RTKConfig {
    let mut cfg = RTKConfig::default();
    cfg.filters.insert(filter.into(), enabled);
    cfg
}
fn run(command: &str, content: &str, cfg: &RTKConfig) -> (Vec<u8>, Vec<u8>, bool) {
    let body = marshal(&tool_result_body(command, content));
    let (out, changed) = compress_messages_with_config(&body, cfg, None);
    let out = out.into_owned();
    (body, out, changed)
}
/// The saver-off control: the body must come back byte-identical.
fn assert_off(command: &str, content: &str, cfg: &RTKConfig) {
    let (body, out, changed) = run(command, content, cfg);
    assert!(!changed, "saver-off control reported a compression change");
    assert_eq!(out, body, "saver-off control re-encoded the request body");
}

// go: internal/tokensaver/tokensaver_test.go::TestCompressMessages_NonMapItem
#[test]
fn compress_messages_non_map_item() {
    let input = br#"{"messages":["string"]}"#;
    let (out, changed) = compress_messages(input);
    assert!(!changed);
    assert_eq!(out.as_ref(), input.as_slice());
}

// go: internal/tokensaver/tokensaver_test.go::TestCompressMessages_ToolResultShort
#[test]
fn compress_messages_tool_result_short() {
    let input = br#"{"messages":[{"content":[{"type":"tool_result","text":"short"}]}]}"#;
    let (out, changed) = compress_messages(input);
    assert!(!changed);
    assert_eq!(out.as_ref(), input.as_slice());
}

// go: internal/tokensaver/tokensaver_test.go::TestCompressMessages_ToolResultLong
#[test]
fn compress_messages_tool_result_long() {
    let body =
        marshal(&json!({"messages":[{"content":[{"type":"tool_result","text":long_git_diff()}]}]}));
    let (out, changed) = compress_messages(&body);
    assert!(changed, "expected true for long tool_result");
    contains_marker(&decode(&out)["messages"][0]["content"][0]["text"]);
}

// go: internal/tokensaver/tokensaver_test.go::TestCompressMessages_MultipleMessagesAllCompressed
#[test]
fn compress_messages_multiple_messages_all_compressed() {
    let diff = long_git_diff();
    let body = marshal(&json!({"messages":[
        {"type":"function_call_output","output":diff},
        {"type":"function_call_output","output":diff}
    ]}));
    let (out, changed) = compress_messages(&body);
    assert!(changed);
    for item in decode(&out)["messages"].as_array().expect("messages") {
        contains_marker(&item["output"]);
    }
}

// go: internal/tokensaver/tokensaver_test.go::TestCompressMessages_InputOnlyMessagesFallback
#[test]
fn compress_messages_input_only_messages_fallback() {
    let body =
        marshal(&json!({"input":[{"content":[{"type":"tool_result","text":long_git_diff()}]}]}));
    let (out, changed) = compress_messages(&body);
    assert!(changed, "expected true when using input fallback");
    contains_marker(&decode(&out)["input"][0]["content"][0]["text"]);
}

// go: internal/tokensaver/tokensaver_test.go::TestCompressMessagesWithConfig_PerBlockPreservation
#[test]
fn per_block_preservation() {
    let diff = long_git_diff();
    let cfg = RTKConfig::default();
    let compress = |payload: Value| {
        let body = marshal(&payload);
        let (out, changed) = compress_messages_with_config(&body, &cfg, None);
        assert!(changed, "expected compression for the unprotected block");
        decode(&out)
    };

    let res = compress(json!({"messages":[
        {"role":"tool","tool_call_id":"c1","is_error":true,"content":diff},
        {"role":"tool","tool_call_id":"c2","name":"Read","content":diff},
        {"role":"tool","tool_call_id":"c3","name":"bash","content":diff}
    ]}));
    let msgs = res["messages"].as_array().expect("messages");
    assert_eq!(msgs.len(), 3);
    assert_eq!(
        msgs[0]["content"],
        diff.as_str(),
        "c1 (is_error) must remain uncompressed"
    );
    assert_eq!(
        msgs[1]["content"],
        diff.as_str(),
        "c2 (Read) must remain uncompressed"
    );
    contains_marker(&msgs[2]["content"]);

    let res = compress(json!({"messages":[{"role":"user","content":[
        {"type":"tool_result","tool_use_id":"tu1","is_error":true,"content":diff},
        {"type":"tool_result","tool_use_id":"tu2","name":"Grep","content":diff},
        {"type":"tool_result","tool_use_id":"tu3","name":"shell","content":diff},
        {"type":"tool_result","tool_use_id":"tu4","isError":true,"text":diff},
        {"type":"tool_result","tool_use_id":"tu5","status":"error","text":diff}
    ]}]}));
    let blocks = res["messages"][0]["content"].as_array().expect("blocks");
    assert_eq!(blocks.len(), 5);
    assert_eq!(blocks[0]["content"], diff.as_str(), "tu1 (is_error)");
    assert_eq!(blocks[1]["content"], diff.as_str(), "tu2 (Grep)");
    contains_marker(&blocks[2]["content"]);
    assert_eq!(blocks[3]["text"], diff.as_str(), "tu4 (isError)");
    assert_eq!(blocks[4]["text"], diff.as_str(), "tu5 (status error)");

    let res = compress(json!({"messages":[{"role":"user","content":[
        {"type":"tool_result","name":"Edit","content":[{"type":"text","text":diff}]},
        {"type":"tool_result","name":"terminal","content":[{"type":"text","text":diff}]}
    ]}]}));
    let blocks = &res["messages"][0]["content"];
    assert_eq!(
        blocks[0]["content"][0]["text"],
        diff.as_str(),
        "Edit nested text must remain uncompressed"
    );
    contains_marker(&blocks[1]["content"][0]["text"]);

    let res = compress(json!({"input":[
        {"type":"function_call_output","call_id":"fc1","status":"error","output":diff},
        {"type":"function_call_output","call_id":"fc2","name":"Write","output":diff},
        {"type":"function_call_output","call_id":"fc3","name":"command_runner","output":diff}
    ]}));
    let items = res["input"].as_array().expect("input");
    assert_eq!(items.len(), 3);
    assert_eq!(items[0]["output"], diff.as_str(), "fc1 (status error)");
    assert_eq!(items[1]["output"], diff.as_str(), "fc2 (Write)");
    contains_marker(&items[2]["output"]);

    let res = compress(json!({"messages":[
        {"role":"assistant","tool_calls":[
            {"id":"tc_read","type":"function","function":{"name":"patch"}},
            {"id":"tc_cmd","type":"function","function":{"name":"cmd"}}
        ]},
        {"role":"tool","tool_call_id":"tc_read","content":diff},
        {"role":"tool","tool_call_id":"tc_cmd","content":diff}
    ]}));
    assert_eq!(
        res["messages"][1]["content"],
        diff.as_str(),
        "tc_read (patch) must remain uncompressed"
    );
    contains_marker(&res["messages"][2]["content"]);

    for tool in ["Read", "Grep", "Edit", "Write", "patch", "anchor"] {
        assert!(crate::protected(tool), "{tool}");
        assert!(
            crate::protected(&format!("  {tool}  ")),
            "{tool} with whitespace"
        );
    }
    for tool in ["bash", "sh", "terminal", "python", "curl"] {
        assert!(!crate::protected(tool), "{tool}");
    }
    assert!(!crate::is_error(&Value::Null));
    assert!(crate::is_error(&json!({"is_error":true})));
    assert!(!crate::is_error(&json!({"is_error":false})));
    assert!(crate::is_error(&json!({"isError":true})));
    assert!(crate::is_error(&json!({"status":"error"})));
    assert!(crate::is_error(&json!({"status":"ERROR"})));
    assert!(!crate::is_error(&json!({"status":"success"})));
}

// go: internal/tokensaver/tokensaver_test.go::TestCompressMessages_TestCoverageFilter
#[test]
fn coverage_filter_request_path() {
    let input = super::test_coverage_filter::pytest_cov(34, 3);
    let (_, out, changed) = run("pytest --cov=src", &input, &RTKConfig::default());
    assert!(changed, "expected true for a long coverage report");
    let val = tool_content(&decode(&out));
    assert!(
        val.contains("... (34 files ≥ 90% elided)") && val.contains("TOTAL"),
        "{val}"
    );
    assert_off(
        "pytest --cov=src",
        &input,
        &cfg_with("test-coverage", false),
    );
}

// go: internal/tokensaver/tokensaver_test.go::TestCompressMessages_KubectlLogsFilter
#[test]
fn kubectl_logs_filter_request_path() {
    let mut b = String::new();
    for i in 0..120 {
        if i == 60 {
            b.push_str(
                "2026-12-17T09:12:44.001Z ERROR db query failed: context deadline exceeded\n",
            );
        } else {
            b.push_str(&format!(
                "2026-12-17T09:12:{:02}.{i:03}Z INFO http GET /api/v1/items 200 {}ms\n",
                i % 60,
                1 + i % 3
            ));
        }
    }
    let input = b.trim_end_matches('\n');
    let (_, out, changed) = run(
        "kubectl logs api-pod --tail=5000",
        input,
        &RTKConfig::default(),
    );
    assert!(changed, "expected true for a long kubectl logs stream");
    let val = tool_content(&decode(&out));
    assert!(
        val.contains("ERROR db query failed") && !val.contains("GET /api/v1/items"),
        "{val}"
    );
    assert_off(
        "kubectl logs api-pod --tail=5000",
        input,
        &cfg_with("kubectl-logs", false),
    );
}

// go: internal/tokensaver/tokensaver_test.go::TestCompressMessages_HexdumpFilter
#[test]
fn hexdump_filter_request_path() {
    let input = super::hexdump_filter::xxd_dump(4, 12, 4);
    let (_, out, changed) = run("xxd payload.bin", &input, &RTKConfig::default());
    assert!(changed, "expected true for a dump with a zero-fill run");
    let val = tool_content(&decode(&out));
    assert!(
        val.contains("... (rows 0x40-0xf0 identical to previous)"),
        "{val}"
    );
    assert_off("xxd payload.bin", &input, &cfg_with("hexdump", false));
}

// go: internal/tokensaver/tokensaver_test.go::TestCompressMessages_BuildGoDownloadRunCollapsed
#[test]
fn build_go_download_run_collapsed() {
    let (_, out, changed) = run(
        "go mod download",
        &super::build_go_filter::download_flood(60),
        &RTKConfig::default(),
    );
    assert!(changed, "expected the build-go lane to compress the body");
    assert!(tool_content(&decode(&out)).contains(
        "... (60 modules downloaded; last: go: downloading github.com/pkg/pkg59 v1.59.0)"
    ));
}

// go: internal/tokensaver/tokensaver_test.go::TestCompressMessages_BuildGoDisabledKeepsBody
#[test]
fn build_go_disabled_keeps_body() {
    assert_off(
        "go mod download",
        &super::build_go_filter::download_flood(60),
        &cfg_with("build-go", false),
    );
}

// go: internal/tokensaver/tokensaver_test.go::TestCompressMessages_BuildCppWarningSignaturesFolded
#[test]
fn build_cpp_warning_signatures_folded() {
    let (_, out, changed) = run(
        "gcc -O2 -c src/net/conn.c",
        &super::build_cpp_filter::warning_flood(20),
        &RTKConfig::default(),
    );
    assert!(changed, "expected the build-cpp lane to compress the body");
    let want = format!(
        "... (warning ×19: {})",
        super::build_cpp_filter::SIGN_COMPARE
    );
    assert!(tool_content(&decode(&out)).contains(&want));
}

// go: internal/tokensaver/tokensaver_test.go::TestCompressMessages_BuildCppDisabledKeepsBody
#[test]
fn build_cpp_disabled_keeps_body() {
    assert_off(
        "gcc -O2 -c src/net/conn.c",
        &super::build_cpp_filter::warning_flood(20),
        &cfg_with("build-cpp", false),
    );
}

// go: internal/tokensaver/tokensaver_test.go::TestCompressMessages_BuildNinjaProgressCollapsed
#[test]
fn build_ninja_progress_collapsed() {
    let (_, out, changed) = run(
        "ninja -C build",
        &super::build_ninja_filter::progress_run(1, 30, 4821),
        &RTKConfig::default(),
    );
    assert!(
        changed,
        "expected the build-ninja lane to compress the body"
    );
    assert!(tool_content(&decode(&out)).contains("... (progress: 1 → 30 of 4821 steps)"));
}

// go: internal/tokensaver/tokensaver_test.go::TestCompressMessages_BuildNinjaDisabledKeepsBody
#[test]
fn build_ninja_disabled_keeps_body() {
    assert_off(
        "ninja -C build",
        &super::build_ninja_filter::progress_run(1, 30, 4821),
        &cfg_with("build-ninja", false),
    );
}

/// Package-level equivalent of rtkEnabled=false: dedup off, every category and filter off.
fn rtk_disabled_config() -> RTKConfig {
    let mut cfg = RTKConfig {
        deduplicate: false,
        ..RTKConfig::default()
    };
    for c in ["git", "build", "test", "package", "docker", "system"] {
        cfg.categories.insert(c.into(), false);
    }
    for f in crate::filters() {
        cfg.filters.insert(f.id.clone(), false);
    }
    cfg.filters.insert("base64-blob".into(), false);
    cfg.filters.insert("git-diff-lockfile".into(), false);
    cfg
}

// go: internal/tokensaver/tokensaver_test.go::TestCompressMessages_Base64BlobToolResult
#[test]
fn base64_blob_tool_result() {
    let blob = super::base64_blob_filter::blob(40000);
    let content = format!(r#"{{"ok":true,"thumbnail":"data:image/png;base64,{blob}"}}"#);
    let got = tool_result("curl -s https://example.com/thumb", &content);
    assert!(
        got.contains("data:image/png;base64,… (40000 base64 chars elided)"),
        "{}",
        truncate_for_message(&got)
    );
    assert!(!got.contains(&blob[..64]));
    assert_off(
        "curl -s https://example.com/thumb",
        &content,
        &rtk_disabled_config(),
    );
}

// go: internal/tokensaver/tokensaver_test.go::TestCompressMessages_GitDiffLockfileToolResult
#[test]
fn git_diff_lockfile_tool_result() {
    let fixture = super::git_diff_lockfile_filter::fixture();
    let got = tool_result("git diff", &fixture);
    assert!(
        got.contains("lockfile: +100 −100 lines elided"),
        "{}",
        truncate_for_message(&got)
    );
    assert!(!got.contains("\"version\": \"1.2."));
    assert!(got.contains("+import { newClient } from \"./client\""));
    assert_off("git diff", &fixture, &rtk_disabled_config());
}

// go: internal/tokensaver/tokensaver_test.go::TestCompressMessages_DevserverRequestsToolResult
#[test]
fn devserver_requests_tool_result() {
    let fixture = super::devserver_requests_filter::next_dev_fixture();
    let got = tool_result("npm run dev", &fixture);
    assert!(
        got.contains("... (400 more requests; last: GET / 200 9ms)"),
        "{}",
        truncate_for_message(&got)
    );
    assert!(got.contains("GET /api/broken 500 22ms"));
    assert!(got.contains("    at handler (app/api/items/route.ts:12:5)"));
    assert_off("npm run dev", &fixture, &rtk_disabled_config());
}

// go: internal/tokensaver/tokensaver_test.go::TestCompressMessages_NpmLsToolResult
#[test]
fn npm_ls_tool_result() {
    let fixture = super::npm_ls_filter::fixture();
    let got = tool_result("npm ls --all", &fixture);
    assert!(
        got.contains("... (100 deeper levels elided under dep0-0@2.0.0)"),
        "{}",
        truncate_for_message(&got)
    );
    assert!(!got.contains("deep0-0-0@3.0.0"));
    assert!(got.contains("npm ERR! code ELSPROBLEMS"));
    assert_off("npm ls --all", &fixture, &rtk_disabled_config());
}
