//! Markdown boundary hold-back for streamed text deltas.
//!
//! Upstream SSE chunks can split a Markdown token such as a fence opener
//! (```lang) or a bold marker (`**`). Emitting the partial token as its own
//! `response.output_text.delta` makes clients render broken Markdown until the
//! next delta, so a trailing incomplete opener is deferred to the next chunk.
//!
//! shortcut: opener-context only (no escaped-backtick state), column 0 fences (an
//! indented fence is never held) and no 4+ backtick fences; upgrade to a full
//! backtick-state scan if a provider needs them.

use std::sync::LazyLock;

use regex::Regex;

/// Cap on a held suffix: a longer fence-info run is emitted whole instead of buffered.
pub(super) const MAX_MARKDOWN_HOLD: usize = 32;

static FENCE_INFO_RUN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^```[^`\r\n]+$").expect("static fence regex"));

/// Splits `text` into an immediately emittable prefix and a held suffix that is an
/// incomplete Markdown opener. The caller prepends the hold to the next chunk.
pub(super) fn hold_boundary(text: &str) -> (String, String) {
    let split = |at: usize| (text[..at].to_owned(), text[at..].to_owned());
    if text.is_empty() {
        return (String::new(), String::new());
    }
    // Only the last line can end mid-opener: a chunk may carry a whole code block plus the
    // next block's partial opener, and an earlier complete fence line must not hide it.
    let line_start = text.rfind('\n').map_or(0, |i| i + 1);
    if let Some(found) = FENCE_INFO_RUN.find(&text[line_start..])
        && line_start + found.end() == text.len()
    {
        let at = line_start + found.start();
        return if text.len() - at <= MAX_MARKDOWN_HOLD {
            split(at)
        } else {
            (text.to_owned(), String::new())
        };
    }
    // 1-2 trailing backticks open inline code; a run of 3+ is a fence delimiter and is emitted.
    let ticks = trailing_run(text, '`');
    if (1..=2).contains(&ticks) && opener_context(text, text.len() - ticks) {
        return split(text.len() - ticks);
    }
    let stars = trailing_run(text, '*');
    if (1..=3).contains(&stars) && opener_context(text, text.len() - stars) {
        return split(text.len() - stars);
    }
    (text.to_owned(), String::new())
}

fn trailing_run(text: &str, ch: char) -> usize {
    text.chars().rev().take_while(|c| *c == ch).count()
}

/// A delimiter run is an opener unless an alphanumeric character precedes it (then it closes).
fn opener_context(text: &str, at: usize) -> bool {
    !text[..at]
        .chars()
        .next_back()
        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
}
