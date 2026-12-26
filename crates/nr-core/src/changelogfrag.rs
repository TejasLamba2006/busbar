//! Assembles the changelog the dashboard renders from a released `CHANGELOG.md` plus the per-PR
//! fragments in `.changes/` (Go `internal/changelogfrag`).
//!
//! A fragment per PR is a new unique file, so two concurrent PRs never share a line and cannot
//! conflict the way edits to the top of `## [Unreleased]` did.

use crate::{Error, Result};
use chrono::{DateTime, Utc};
use std::{
    cmp::Ordering,
    fs,
    path::{Path, PathBuf},
};

/// Fragment directory, relative to the repository root.
pub const DIR: &str = ".changes";
/// The released changelog, relative to the repository root.
pub const MAIN_FILE: &str = "CHANGELOG.md";
/// What a fragment's name must end in to be rendered.
pub const FILE_SUFFIX: &str = ".md";
const UNRELEASED_HEADING: &str = "## [Unreleased]";

/// The assembled changelog plus the fragments that went into it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assembled {
    /// `CHANGELOG.md` with the fragments spliced into the `[Unreleased]` section.
    pub markdown: String,
    /// Fragment file names, in the order they were spliced (newest first).
    pub fragments: Vec<String>,
}

struct Fragment {
    name: String,
    body: String,
}

/// Reads the released changelog and the pending fragments under `root` and returns whatever it
/// could read. A missing `CHANGELOG.md` with fragments present is valid, and so is a changelog
/// with no fragments; only "nothing at all" is an error, so a caller can fall back to the remote copy.
pub fn assemble(root: &Path) -> Result<Assembled> {
    let (names, bodies): (Vec<String>, Vec<String>) = read_fragments(root)
        .into_iter()
        .map(|f| (f.name, f.body))
        .unzip();
    let main = fs::read_to_string(root.join(MAIN_FILE)).unwrap_or_default();
    if !main.trim().is_empty() {
        Ok(Assembled {
            markdown: splice(&main, &bodies),
            fragments: names,
        })
    } else if !bodies.is_empty() {
        Ok(Assembled {
            markdown: splice("", &bodies),
            fragments: names,
        })
    } else {
        Err(Error::internal(
            "changelogfrag: no changelog or fragments found",
        ))
    }
}

/// Loads every fragment, newest first.
///
/// Sorted on names, not timestamps: fragments are `<pr-number>-<slug>.md`, and a PR number orders
/// them the way they were merged, while mtimes would reorder the list on any fresh clone. An
/// unreadable or empty fragment is skipped rather than fatal.
fn read_fragments(root: &Path) -> Vec<Fragment> {
    let Ok(entries) = fs::read_dir(root.join(DIR)) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    paths.sort();
    let mut collected: Vec<Fragment> = paths
        .into_iter()
        .filter(|path| is_fragment(path))
        .filter_map(|path| {
            let name = path.file_name()?.to_str()?.to_owned();
            let body = fs::read_to_string(&path).ok()?.trim().to_owned();
            (!body.is_empty()).then_some(Fragment { name, body })
        })
        .collect();
    // Descending: a higher PR number was written later and the changelog reads newest-first.
    collected.sort_by(|a, b| natural_cmp(&b.name, &a.name));
    collected
}

/// A changelog entry rather than documentation about the entries: `.changes/README.md` explains
/// the workflow and must not render above the release notes.
fn is_fragment(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let Some(stem) = name.strip_suffix(FILE_SUFFIX) else {
        return false;
    };
    path.is_file() && !stem.eq_ignore_ascii_case("README")
}

fn natural_cmp(a: &str, b: &str) -> Ordering {
    if natural_less(a, b) {
        Ordering::Less
    } else if natural_less(b, a) {
        Ordering::Greater
    } else {
        Ordering::Equal
    }
}

/// Compares by digit runs as numbers, so `219-a.md` sorts after `88-b.md`; a lexicographic sort
/// would put `1000-` before `88-` and quietly reorder shipped work.
fn natural_less(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let (mut ai, mut bi) = (0, 0);
    while ai < a.len() && bi < b.len() {
        if a[ai].is_ascii_digit() && b[bi].is_ascii_digit() {
            let (a_start, b_start) = (ai, bi);
            while ai < a.len() && a[ai].is_ascii_digit() {
                ai += 1;
            }
            while bi < b.len() && b[bi].is_ascii_digit() {
                bi += 1;
            }
            let a_num = trim_zeros(&a[a_start..ai]);
            let b_num = trim_zeros(&b[b_start..bi]);
            if a_num.len() != b_num.len() {
                return a_num.len() < b_num.len();
            }
            if a_num != b_num {
                return a_num < b_num;
            }
            continue;
        }
        if a[ai] != b[bi] {
            return a[ai] < b[bi];
        }
        ai += 1;
        bi += 1;
    }
    a.len() - ai < b.len() - bi
}

fn trim_zeros(digits: &[u8]) -> &[u8] {
    let start = digits
        .iter()
        .position(|d| *d != b'0')
        .unwrap_or(digits.len());
    &digits[start..]
}

/// Inserts the fragments directly beneath the `[Unreleased]` heading, leaving every released
/// section untouched. A changelog with no `[Unreleased]` section gets them prepended: dropping
/// them would silently hide shipped work.
fn splice(changelog: &str, frags: &[String]) -> String {
    if frags.is_empty() {
        return changelog.to_owned();
    }
    // Blank-line separated: without the blank line a heading after a list item renders as a
    // lazy continuation of the previous bullet.
    let joined = frags.join("\n\n");
    let Some(at) = changelog.find(UNRELEASED_HEADING) else {
        return format!(
            "{UNRELEASED_HEADING}\n\n{joined}\n\n{}",
            changelog.trim_start_matches('\n')
        );
    };
    let insert = at + UNRELEASED_HEADING.len();
    let rest = &changelog[insert..];
    let newline = if rest.starts_with('\n') { "" } else { "\n" };
    format!("{}\n\n{joined}\n{newline}{rest}", &changelog[..insert])
}

/// Returns `CHANGELOG.md` with every pending fragment filed under a new `## [<tag>] - <date>`
/// heading, above the current topmost release and below the file title. Does not touch the
/// filesystem. The `[Unreleased]` section is folded in rather than duplicated.
pub fn merge(root: &Path, tag: &str, now: DateTime<Utc>) -> Result<String> {
    if tag.trim().is_empty() {
        return Err(Error::bad_request("changelogfrag: tag is required"));
    }
    // release.yml extracts the notes with awk on `## \[<tag>\]`; a bracket would break that match.
    if tag.contains(['[', ']']) {
        return Err(Error::bad_request(format!(
            "changelogfrag: tag {tag:?} contains a bracket"
        )));
    }
    let frags = read_fragments(root);
    if frags.is_empty() {
        return Err(Error::bad_request("changelogfrag: no fragments to merge"));
    }
    let current = fs::read_to_string(root.join(MAIN_FILE));

    // Fragments first (newer work); the pre-split `[Unreleased]` body is older and lands beneath.
    let mut bodies: Vec<String> = frags.into_iter().map(|f| f.body).collect();
    if let Some(unreleased) = current.as_deref().ok().and_then(unreleased_body) {
        bodies.push(unreleased);
    }
    let release = format!(
        "## [{tag}] - {}\n\n{}",
        now.format("%Y-%m-%d"),
        bodies.join("\n\n")
    );
    match current {
        // A first release has no CHANGELOG.md yet; the fragments become it.
        Err(_) => Ok(format!("# Changelog\n\n{release}\n")),
        Ok(current) => Ok(insert_release(&current, &release)),
    }
}

/// Places a version section above the topmost existing one so versions stay descending. After the
/// first merge no `[Unreleased]` heading is left, so the title-preserving branch matters.
fn insert_release(changelog: &str, release: &str) -> String {
    let Some(at) = unreleased_heading_index(changelog) else {
        return match title_end(changelog) {
            Some(end) => format!(
                "{}\n\n{release}\n\n{}",
                changelog[..end].trim_end_matches('\n'),
                changelog[end..].trim_start_matches('\n')
            ),
            None => format!("{release}\n\n{}", changelog.trim_start_matches('\n')),
        };
    };
    let rest = &changelog[at..];
    match rest[UNRELEASED_HEADING.len()..].find("\n## ") {
        // Only `[Unreleased]` was present: the whole remainder is that section.
        None => format!("{}\n\n{release}\n", changelog[..at].trim_end_matches('\n')),
        Some(next) => {
            let boundary = at + UNRELEASED_HEADING.len() + next + 1;
            format!(
                "{}{release}\n\n{}",
                &changelog[..at],
                &changelog[boundary..]
            )
        }
    }
}

/// Text under `[Unreleased]` up to the next `## ` heading; `None` when absent or empty.
fn unreleased_body(changelog: &str) -> Option<String> {
    let at = unreleased_heading_index(changelog)?;
    let mut rest = &changelog[at + UNRELEASED_HEADING.len()..];
    if let Some(next) = rest.find("\n## ") {
        rest = &rest[..next];
    }
    let body = rest.trim();
    (!body.is_empty()).then(|| body.to_owned())
}

/// Offset of the `## [Unreleased]` heading *line*. Line-anchored on purpose: entries quote the
/// marker when describing the old workflow, and a substring search mistook that for the section.
fn unreleased_heading_index(changelog: &str) -> Option<usize> {
    let mut offset = 0;
    for line in changelog.split_inclusive('\n') {
        if line.trim_end_matches(['\r', '\n', ' ', '\t']) == UNRELEASED_HEADING {
            return Some(offset);
        }
        offset += line.len();
    }
    None
}

/// Offset just past the changelog's H1 title; `None` when it opens without one (malformed but
/// still servable, so the caller prepends instead of failing the release).
fn title_end(changelog: &str) -> Option<usize> {
    let rest = changelog.trim_start_matches('\n');
    let (line, offset) = match rest.find('\n') {
        Some(at) => (&rest[..at], changelog.len() - rest.len() + at + 1),
        None => (rest, 0),
    };
    line.starts_with("# ").then_some(offset)
}

#[cfg(test)]
mod tests;
