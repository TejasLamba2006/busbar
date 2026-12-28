use regex::Regex;
use std::collections::HashSet;
use std::sync::LazyLock;

static DEV_REQUEST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r####"(?i)\b(GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS)\s+"?(/[^"\s]*|\S+?)"?(?:\s+HTTP/[\d.]+)?"?[^\d"]*(\d{3})\b"####).expect("constant regex")
});
static RAILS_STARTED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r####"^Started (GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS) "([^"]*)""####)
        .expect("constant regex")
});
static RAILS_COMPLETED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^Completed (\d{3})").expect("constant regex"));
static NPM_PROBLEM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)unmet dependency|\binvalid\b|\bextraneous\b|\bmissing\b|\bdeduped\b")
        .expect("constant regex")
});
static LOCK_DIFF: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^diff --git a/(.+?) b/(.+)$").expect("constant regex"));
static HUNK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^@@").expect("constant regex"));

pub(super) fn devserver(text: &str) -> Option<String> {
    let lines = text.split('\n').collect::<Vec<_>>();
    if lines.len() < 100 {
        return None;
    }
    let mut seen = HashSet::<(String, String)>::new();
    let mut out = Vec::new();
    let mut run = Vec::<String>::new();
    let mut changed = false;
    let (mut rails_method, mut rails_path) = (String::new(), String::new());
    for line in &lines {
        if let Some(c) = RAILS_STARTED.captures(line) {
            rails_method = c.get(1)?.as_str().into();
            rails_path = c.get(2)?.as_str().into();
            out.push((*line).to_owned());
            continue;
        }
        let (method, path, status) = if let Some(c) = RAILS_COMPLETED.captures(line) {
            if rails_method.is_empty() {
                flush_requests(&mut out, &mut run, &mut changed);
                out.push((*line).to_owned());
                continue;
            }
            let v = (
                rails_method.clone(),
                rails_path.clone(),
                c.get(1)?.as_str().to_owned(),
            );
            rails_method.clear();
            rails_path.clear();
            v
        } else if let Some(c) = DEV_REQUEST.captures(line) {
            rails_method.clear();
            rails_path.clear();
            (
                c.get(1)?.as_str().to_ascii_uppercase(),
                c.get(2)?.as_str().to_owned(),
                c.get(3)?.as_str().to_owned(),
            )
        } else {
            flush_requests(&mut out, &mut run, &mut changed);
            out.push((*line).to_owned());
            continue;
        };
        if status
            .as_bytes()
            .first()
            .is_none_or(|b| !(b'2'..=b'3').contains(b))
        {
            flush_requests(&mut out, &mut run, &mut changed);
            out.push((*line).to_owned());
            continue;
        }
        if seen.insert((method, path)) {
            flush_requests(&mut out, &mut run, &mut changed);
            out.push((*line).to_owned());
        } else {
            run.push((*line).to_owned());
        }
    }
    flush_requests(&mut out, &mut run, &mut changed);
    if !changed {
        return None;
    }
    let result = out.join("\n");
    (result.len() < text.len()).then_some(result)
}
fn flush_requests(out: &mut Vec<String>, run: &mut Vec<String>, changed: &mut bool) {
    if run.len() > 50 {
        out.push(format!(
            "... ({} more requests; last: {})",
            run.len(),
            run.last().map(String::as_str).unwrap_or("")
        ));
        *changed = true
    } else {
        out.append(run)
    }
    run.clear();
}

pub(super) fn npm_ls(text: &str) -> Option<String> {
    let lines = text.split('\n').collect::<Vec<_>>();
    if lines.len() < 200 {
        return None;
    }
    let mut out = Vec::with_capacity(lines.len());
    let (mut ancestor, mut pending) = (String::new(), 0usize);
    let mut changed = false;
    for line in lines {
        let (depth, name) = tree_depth(line);
        if depth <= 2 {
            flush_subtree(&mut out, &mut pending, &ancestor, &mut changed);
            out.push(line.to_owned());
            if depth > 0 && !name.is_empty() {
                ancestor = name;
            }
            continue;
        }
        if npm_problem(&name) {
            flush_subtree(&mut out, &mut pending, &ancestor, &mut changed);
            out.push(line.to_owned());
        } else {
            pending += 1;
        }
    }
    flush_subtree(&mut out, &mut pending, &ancestor, &mut changed);
    if !changed {
        return None;
    }
    let result = out.join("\n");
    (result.len() < text.len()).then_some(result)
}
fn tree_depth(line: &str) -> (usize, String) {
    let mut depth = 0;
    for (i, c) in line.char_indices() {
        match c {
            '│' | '├' | '└' => depth += 1,
            '─' | '┬' | '┆' | '┝' | '━' | ' ' | '\t' => {}
            _ => return (depth, line[i..].trim().to_owned()),
        }
    }
    (depth, String::new())
}
fn npm_problem(name: &str) -> bool {
    name.contains("npm ERR!")
        || name.contains("ERR_")
        || name.starts_with("error ")
        || NPM_PROBLEM.is_match(name)
}
fn flush_subtree(out: &mut Vec<String>, pending: &mut usize, ancestor: &str, changed: &mut bool) {
    if *pending > 0 {
        out.push(format!(
            "... ({} deeper levels elided under {})",
            *pending,
            if ancestor.is_empty() {
                "the tree"
            } else {
                ancestor
            }
        ));
        *pending = 0;
        *changed = true;
    }
}

pub(super) fn git_lockfiles(text: &str) -> Option<String> {
    if !text.contains("diff --git ") {
        return None;
    }
    let lines = text.split('\n').collect::<Vec<_>>();
    let mut out = Vec::with_capacity(lines.len());
    let mut lock = false;
    let mut hunk = HunkStats::default();
    let mut changed = false;
    let lock_names = [
        "package-lock.json",
        "npm-shrinkwrap.json",
        "cargo.lock",
        "go.sum",
        "yarn.lock",
        "pnpm-lock.yaml",
        "gemfile.lock",
        "poetry.lock",
        "composer.lock",
        "uv.lock",
    ];
    for (i, line) in lines.iter().enumerate() {
        if line.starts_with("diff --git ") {
            flush_hunk(&lines, &mut out, lock, &mut hunk, i, &mut changed);
            if let Some(c) = LOCK_DIFF.captures(line) {
                let path = c.get(2)?.as_str();
                let base = path.rsplit('/').next().unwrap_or(path);
                lock = lock_names
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(base));
            }
            out.push((*line).to_owned());
        } else if HUNK.is_match(line) {
            flush_hunk(&lines, &mut out, lock, &mut hunk, i, &mut changed);
            hunk.active = true;
            hunk.start = i;
            hunk.added = 0;
            hunk.removed = 0;
            hunk.body = 0;
        } else if hunk.active && line.starts_with('\\') {
        } else if hunk.active
            && (line.is_empty() || matches!(line.as_bytes().first(), Some(b'+' | b'-' | b' ')))
        {
            hunk.body += 1;
            if line.starts_with('+') {
                hunk.added += 1;
            } else if line.starts_with('-') {
                hunk.removed += 1;
            }
        } else {
            flush_hunk(&lines, &mut out, lock, &mut hunk, i, &mut changed);
            out.push((*line).to_owned());
        }
    }
    flush_hunk(&lines, &mut out, lock, &mut hunk, lines.len(), &mut changed);
    if !changed {
        return None;
    }
    let result = out.join("\n");
    (result.len() < text.len()).then_some(result)
}
#[derive(Default)]
struct HunkStats {
    active: bool,
    start: usize,
    added: usize,
    removed: usize,
    body: usize,
}
fn flush_hunk(
    lines: &[&str],
    out: &mut Vec<String>,
    lock: bool,
    hunk: &mut HunkStats,
    end: usize,
    changed: &mut bool,
) {
    if !hunk.active {
        return;
    }
    if lock && hunk.body > 20 {
        out.push(lines[hunk.start].to_owned());
        out.push(format!(
            "... (lockfile: +{} −{} lines elided)",
            hunk.added, hunk.removed
        ));
        *changed = true;
    } else {
        out.extend(lines[hunk.start..end].iter().map(|s| (*s).to_owned()));
    }
    hunk.active = false;
}
