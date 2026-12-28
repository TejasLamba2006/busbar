//! Go's content-shape helpers (`isGitDiff`, `compressGrep`, `smartTruncate`, ...). Go keeps them
//! compiled but disabled in the pipeline (upstream DISABLED_FILTERS); they are ported here so the
//! behaviour their tests pin stays reproducible.

use super::*;
use regex::Regex;
use std::{collections::HashMap, sync::LazyLock};

const GIT_DIFF_MAX_LINES: usize = 100;
const GIT_LOG_MAX_LINES: usize = 200;
const GREP_PER_FILE_MAX: usize = 10;
const TREE_MAX_LINES: usize = 200;

fn is_git_diff(s: &str) -> bool {
    s.starts_with("diff --git") || s.starts_with("--- a/")
}

fn is_git_log(s: &str) -> bool {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^([a-f0-9]{7,40}\s|commit\s[a-f0-9]{7,})").expect("regex"));
    RE.is_match(s.split('\n').next().unwrap_or(""))
}

fn is_tree_output(s: &str) -> bool {
    s.contains("├──") || s.contains("└──")
}

fn compress_git_diff(s: &str) -> String {
    let lines: Vec<&str> = s.split('\n').collect();
    if lines.len() <= GIT_DIFF_MAX_LINES {
        return s.to_owned();
    }
    format!(
        "{}\n... ({} more lines)",
        lines[..GIT_DIFF_MAX_LINES].join("\n"),
        lines.len() - GIT_DIFF_MAX_LINES
    )
}

fn compress_git_log(s: &str) -> String {
    let lines: Vec<&str> = s.split('\n').collect();
    if lines.len() <= GIT_LOG_MAX_LINES {
        return s.to_owned();
    }
    format!(
        "{}\n... ({} more commits)",
        lines[..GIT_LOG_MAX_LINES].join("\n"),
        lines.len() - GIT_LOG_MAX_LINES
    )
}

fn compress_grep(s: &str) -> String {
    let lines: Vec<&str> = s.split('\n').collect();
    if lines.len() <= GREP_PER_FILE_MAX * 20 {
        return s.to_owned();
    }
    let mut per_file: HashMap<&str, usize> = HashMap::new();
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    for line in &lines {
        let file = line.split(':').next().unwrap_or("");
        let n = per_file.entry(file).or_default();
        if *n >= GREP_PER_FILE_MAX {
            continue;
        }
        *n += 1;
        out.push((*line).to_owned());
    }
    if out.len() < lines.len() {
        out.push(format!(
            "... ({} matches filtered)",
            lines.len() - out.len()
        ));
    }
    out.join("\n")
}

fn compress_tree(s: &str) -> String {
    let lines: Vec<&str> = s.split('\n').collect();
    if lines.len() <= TREE_MAX_LINES {
        return s.to_owned();
    }
    format!(
        "{}\n... ({} more entries)",
        lines[..TREE_MAX_LINES].join("\n"),
        lines.len() - TREE_MAX_LINES
    )
}

/// head 120 + marker + tail 60 for payloads of at least 250 lines (upstream's `<` comparison).
pub(super) fn smart_truncate(s: &str) -> String {
    let lines: Vec<&str> = s.split('\n').collect();
    if lines.len() < crate::SMART_TRUNC_MIN {
        return s.to_owned();
    }
    let (head, tail) = (crate::SMART_TRUNC_HEAD, crate::SMART_TRUNC_TAIL);
    let mut out: Vec<String> = lines[..head].iter().map(|l| (*l).to_owned()).collect();
    out.push(format!(
        "... ({} lines truncated)",
        lines.len() - head - tail
    ));
    out.extend(lines[lines.len() - tail..].iter().map(|l| (*l).to_owned()));
    out.join("\n")
}

fn dedup_trimmed(s: &str) -> String {
    crate::deduplicate_lines(s.trim()).0
}

// go: internal/tokensaver/tokensaver_test.go::TestCompressText_GitDiff
#[test]
fn compress_text_git_diff() {
    let input = long_git_diff();
    assert_eq!(
        compress_text_legacy(&input).trim(),
        dedup_trimmed(&input).trim(),
        "git-diff must only be deduped/trimmed"
    );
}

// go: internal/tokensaver/tokensaver_test.go::TestCompressText_GitLog
#[test]
fn compress_text_git_log() {
    let input = long_git_log();
    assert_eq!(
        compress_text_legacy(&input).trim(),
        dedup_trimmed(&input).trim()
    );
}

// go: internal/tokensaver/tokensaver_test.go::TestCompressText_GrepOutput
#[test]
fn compress_text_grep_output() {
    let input = long_grep_output();
    assert_eq!(
        compress_text_legacy(&input).trim(),
        dedup_trimmed(&input).trim()
    );
}

// go: internal/tokensaver/tokensaver_test.go::TestCompressText_TreeOutput
#[test]
fn compress_text_tree_output() {
    let input = long_tree_output();
    assert_eq!(
        compress_text_legacy(&input).trim(),
        dedup_trimmed(&input).trim()
    );
}

// go: internal/tokensaver/tokensaver_test.go::TestCompressText_SmartTruncate
#[test]
fn compress_text_smart_truncate() {
    let input = long_generic_text();
    assert_eq!(
        compress_text_legacy(&input).trim(),
        dedup_trimmed(&input).trim(),
        "smart-truncate fallthrough must not truncate"
    );
}

// go: internal/tokensaver/tokensaver_test.go::TestCompressText_TrimWhitespace
#[test]
fn compress_text_trim_whitespace() {
    let text = long_generic_text();
    let input = format!("  \n  {text}  \n  ");
    let out = compress_text_legacy(&input);
    assert_ne!(out, input, "expected output to differ from untrimmed input");
    assert_eq!(
        out.trim(),
        dedup_trimmed(&text).trim(),
        "expected only dedup+trim, no truncation"
    );
}

// go: internal/tokensaver/tokensaver_test.go::TestIsGitDiff_Match
#[test]
fn is_git_diff_match() {
    for input in [
        "diff --git a/file.go b/file.go",
        "diff --git a/src/main.go b/src/main.go\n+func new() {}",
        "--- a/file.go",
        "--- a/src/main.go\n+++ b/src/main.go",
    ] {
        assert!(is_git_diff(input), "{input:?}");
    }
}

// go: internal/tokensaver/tokensaver_test.go::TestIsGitDiff_NoMatch
#[test]
fn is_git_diff_no_match() {
    for input in [
        "hello world",
        "",
        "diff --notgit a/file",
        "--- b/file.go",
        "--- c/file",
    ] {
        assert!(!is_git_diff(input), "{input:?}");
    }
}

// go: internal/tokensaver/tokensaver_test.go::TestIsGitLog_Match
#[test]
fn is_git_log_match() {
    for input in [
        "abc1234 commit message",
        "abcdef0123456789abcdef0123456789abcdef01 message",
        "commit abcdef1234567890",
        "commit abc1234",
    ] {
        assert!(is_git_log(input), "{input:?}");
    }
}

// go: internal/tokensaver/tokensaver_test.go::TestIsGitLog_NoMatch
#[test]
fn is_git_log_no_match() {
    for input in [
        "hello world",
        "",
        "abc123 no space suffix",
        "abcdefg_no_space",
        "commit ",
        "abc1234-message",
        "prefix commit abcdef",
    ] {
        assert!(!is_git_log(input), "{input:?}");
    }
}

// go: internal/tokensaver/tokensaver_test.go::TestIsGrepOutput_TooFewLines
#[test]
fn is_grep_output_too_few_lines() {
    assert!(!crate::pipeline::is_grep_output(
        "single line without colon"
    ));
}

// go: internal/tokensaver/tokensaver_test.go::TestIsGrepOutput_NoMatch
#[test]
fn is_grep_output_no_match() {
    assert!(!crate::pipeline::is_grep_output(
        "line one\nline two\nline three"
    ));
}

// go: internal/tokensaver/tokensaver_test.go::TestIsGrepOutput_Match
#[test]
fn is_grep_output_match() {
    assert!(crate::pipeline::is_grep_output(
        "file.go:1: content\nfile.go:2: content\nfile.go:3: content"
    ));
}

// go: internal/tokensaver/tokensaver_test.go::TestIsTreeOutput_MatchBoxDraw
#[test]
fn is_tree_output_match_box_draw() {
    assert!(is_tree_output("├── src"));
}

// go: internal/tokensaver/tokensaver_test.go::TestIsTreeOutput_MatchCornerDraw
#[test]
fn is_tree_output_match_corner_draw() {
    assert!(is_tree_output("└── src"));
}

// go: internal/tokensaver/tokensaver_test.go::TestIsTreeOutput_NoMatch
#[test]
fn is_tree_output_no_match() {
    assert!(!is_tree_output("plain directory listing"));
}

// go: internal/tokensaver/tokensaver_test.go::TestCompressGitDiff_UnderLimit
#[test]
fn compress_git_diff_under_limit() {
    let input = "diff --git a/f b/f\n+line1\n+line2";
    assert_eq!(compress_git_diff(input), input);
}

// go: internal/tokensaver/tokensaver_test.go::TestCompressGitDiff_OverLimit
#[test]
fn compress_git_diff_over_limit() {
    let input = long_git_diff();
    let out = compress_git_diff(&input);
    assert!(out.contains("... (") && out.contains("more lines"));
    assert!(out.len() < input.len());
}

// go: internal/tokensaver/tokensaver_test.go::TestCompressGitLog_UnderLimit
#[test]
fn compress_git_log_under_limit() {
    assert_eq!(compress_git_log("abc1234 message"), "abc1234 message");
}

// go: internal/tokensaver/tokensaver_test.go::TestCompressGitLog_OverLimit
#[test]
fn compress_git_log_over_limit() {
    let input = long_git_log();
    let out = compress_git_log(&input);
    assert!(out.contains("... (") && out.contains("more commits"));
    assert!(out.len() < input.len());
}

// go: internal/tokensaver/tokensaver_test.go::TestCompressGrep_UnderLimit
#[test]
fn compress_grep_under_limit() {
    let input = "file.go:1: content\nfile.go:2: content";
    assert_eq!(compress_grep(input), input);
}

// go: internal/tokensaver/tokensaver_test.go::TestCompressGrep_OverLimit
#[test]
fn compress_grep_over_limit() {
    let input = long_grep_output();
    let out = compress_grep(&input);
    assert!(out.contains("... (") && out.contains("matches filtered"));
    assert!(out.len() < input.len());
}

// go: internal/tokensaver/tokensaver_test.go::TestCompressGrep_PerFileLimit
#[test]
fn compress_grep_per_file_limit() {
    let input: String = (0..GREP_PER_FILE_MAX * 20 + 5)
        .map(|i| format!("samefile.go:{i}: content\n"))
        .collect();
    let out = compress_grep(&input);
    assert!(
        out.split('\n').count() <= GREP_PER_FILE_MAX + 2,
        "got {} lines",
        out.split('\n').count()
    );
}

// go: internal/tokensaver/tokensaver_test.go::TestCompressGrep_NoFilteringNeeded
#[test]
fn compress_grep_no_filtering_needed() {
    let input: String = (0..5)
        .flat_map(|f| (0..GREP_PER_FILE_MAX).map(move |i| format!("file{f}.go:{i}: content\n")))
        .collect();
    assert_eq!(compress_grep(&input), input);
}

// go: internal/tokensaver/tokensaver_test.go::TestCompressTree_UnderLimit
#[test]
fn compress_tree_under_limit() {
    let input = "├── file1\n└── file2";
    assert_eq!(compress_tree(input), input);
}

// go: internal/tokensaver/tokensaver_test.go::TestCompressTree_OverLimit
#[test]
fn compress_tree_over_limit() {
    let input = long_tree_output();
    let out = compress_tree(&input);
    assert!(out.contains("... (") && out.contains("more entries"));
    assert!(out.len() < input.len());
}

// go: internal/tokensaver/tokensaver_test.go::TestSmartTruncate_UnderMin
#[test]
fn smart_truncate_under_min() {
    assert_eq!(smart_truncate("line1\nline2\nline3"), "line1\nline2\nline3");
}

// go: internal/tokensaver/tokensaver_test.go::TestSmartTruncate_OverMin
#[test]
fn smart_truncate_over_min() {
    let input = long_generic_text();
    let out = smart_truncate(&input);
    assert!(out.contains("... (") && out.contains("lines truncated"));
    assert!(out.len() < input.len());
}

// go: internal/tokensaver/tokensaver_test.go::TestSmartTruncate_HeadTailStructure
#[test]
fn smart_truncate_head_tail_structure() {
    let input = long_generic_text();
    let out = smart_truncate(&input);
    assert_eq!(out.split('\n').count(), 120 + 1 + 60);
    let truncated = input.split('\n').count() - 120 - 60;
    assert!(out.contains(&format!("... ({truncated} lines truncated)")));
}
