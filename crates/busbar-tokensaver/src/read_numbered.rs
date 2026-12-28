//! Read-numbered shape: a Cursor/Codex `read_file` result whose every line is prefixed with its
//! line number (`  1|content`). Thresholds are upstream's, shared with smart-truncate.

use crate::{SMART_TRUNC_HEAD, SMART_TRUNC_MIN, SMART_TRUNC_TAIL};
use regex::Regex;
use std::sync::LazyLock;

/// A dump with fewer lines than this is left alone (aliases the smart-truncate threshold).
pub const MIN_LINES: usize = SMART_TRUNC_MIN;
/// Share of sampled lines that must look like `  N|content`.
pub const MIN_HIT_RATIO: f64 = 0.7;
/// Leading lines the hit ratio is computed over.
pub const SAMPLE_LINES: usize = 100;
/// Smallest sample that can carry a meaningful ratio.
pub const MIN_NON_EMPTY_LINES: usize = 5;

static NUMBERED_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*\d+\|").expect("constant regex"));

/// Whether `s` has the shape of a line-numbered file dump.
pub fn is_line_numbered_dump(s: &str) -> bool {
    let lines: Vec<&str> = s.split('\n').collect();
    lines.len() >= MIN_LINES && is_line_numbered_sample(&lines)
}

fn is_line_numbered_sample(lines: &[&str]) -> bool {
    let (mut non_empty, mut hits) = (0usize, 0usize);
    for line in lines.iter().take(SAMPLE_LINES).filter(|l| !l.is_empty()) {
        non_empty += 1;
        if NUMBERED_LINE.is_match(line) {
            hits += 1;
        }
    }
    non_empty >= MIN_NON_EMPTY_LINES && hits as f64 / non_empty as f64 >= MIN_HIT_RATIO
}

/// Keeps the first 120 and last 60 lines of a long dump and marks the cut; shorter input is returned as is.
pub fn compress_read_numbered(s: &str) -> String {
    let lines: Vec<&str> = s.split('\n').collect();
    if lines.len() < MIN_LINES {
        return s.to_owned();
    }
    let cut = lines.len() - SMART_TRUNC_HEAD - SMART_TRUNC_TAIL;
    let mut out: Vec<String> = lines[..SMART_TRUNC_HEAD]
        .iter()
        .map(|l| (*l).to_owned())
        .collect();
    out.push(format!("... +{cut} lines truncated (file continues)"));
    out.extend(
        lines[lines.len() - SMART_TRUNC_TAIL..]
            .iter()
            .map(|l| (*l).to_owned()),
    );
    out.join("\n")
}

