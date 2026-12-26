use regex::Regex;
use std::sync::LazyLock;

static STATUS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:On branch |Your branch |Changes |Untracked files:|nothing to commit|\s*[MADRCU?!]{1,2}\s+\S)").expect("constant regex")
});
static PROGRESS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:Compiling|Downloading|Fetching|Collecting|Using cached|Requirement already satisfied)\b").expect("constant regex")
});
static DEPRECATED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("npm warn deprecated").expect("constant regex"));
static NPM_WARN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("npm warn").expect("constant regex"));
static PIP_REQ: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^Requirement already satisfied:.*$").expect("constant regex")
});
static CARGO_COMPILE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^\s*Compiling\s+[\w-]+.*$").expect("constant regex"));

pub(super) fn git_status(text: &str) -> String {
    let mut parsed = false;
    let mut out = Vec::new();
    for line in text.split('\n') {
        let t = line.trim();
        if [
            "(use \"git add",
            "(use \"git restore",
            "(use \"git push",
            "(commit or discard",
        ]
        .iter()
        .any(|p| t.starts_with(p))
        {
            parsed = true;
            continue;
        }
        if STATUS.is_match(line) {
            parsed = true;
        }
        out.push(line);
    }
    if parsed {
        out.join("\n")
    } else {
        text.to_owned()
    }
}

pub(super) fn build(text: &str) -> String {
    let mut out = Vec::<String>::new();
    let mut progress = Vec::<&str>::new();
    let mut deprecated = Vec::<&str>::new();
    let mut warnings = Vec::<&str>::new();
    let mut blanks = 0usize;
    let mut label = "";
    let flush = |out: &mut Vec<String>,
                 progress: &mut Vec<&str>,
                 deprecated: &mut Vec<&str>,
                 warnings: &mut Vec<&str>,
                 blanks: &mut usize,
                 label: &str| {
        if progress.len() > 1 {
            out.push(format!("… {} more {} lines", progress.len() - 1, label));
        } else if let Some(line) = progress.first() {
            out.push((*line).to_owned());
        }
        progress.clear();
        if deprecated.len() > 3 {
            out.push(format!(
                "… {} more npm warn deprecated lines",
                deprecated.len() - 3
            ));
        }
        for line in deprecated.iter().take(3) {
            out.push((*line).to_owned());
        }
        deprecated.clear();
        if warnings.len() > 5 {
            out.push(format!("… {} more npm warn lines", warnings.len() - 5));
        }
        for line in warnings.iter().take(5) {
            out.push((*line).to_owned());
        }
        warnings.clear();
        if *blanks > 0 {
            out.push(String::new());
        }
        *blanks = 0;
    };
    for line in text.split('\n') {
        if line.is_empty() {
            if !progress.is_empty() || !deprecated.is_empty() || !warnings.is_empty() {
                flush(
                    &mut out,
                    &mut progress,
                    &mut deprecated,
                    &mut warnings,
                    &mut blanks,
                    label,
                );
            }
            blanks += 1;
            continue;
        }
        if PROGRESS.is_match(line) {
            if !deprecated.is_empty() || !warnings.is_empty() {
                flush(
                    &mut out,
                    &mut progress,
                    &mut deprecated,
                    &mut warnings,
                    &mut blanks,
                    label,
                );
            }
            let next = line.split_once(' ').map_or(line, |(x, _)| x);
            if !progress.is_empty() && next != label {
                flush(
                    &mut out,
                    &mut progress,
                    &mut deprecated,
                    &mut warnings,
                    &mut blanks,
                    label,
                );
            }
            label = next;
            progress.push(line);
            continue;
        }
        if !progress.is_empty() {
            flush(
                &mut out,
                &mut progress,
                &mut deprecated,
                &mut warnings,
                &mut blanks,
                label,
            );
        }
        if DEPRECATED.is_match(line) {
            if !warnings.is_empty() {
                flush(
                    &mut out,
                    &mut progress,
                    &mut deprecated,
                    &mut warnings,
                    &mut blanks,
                    label,
                );
            }
            deprecated.push(line);
            continue;
        }
        if !deprecated.is_empty() {
            flush(
                &mut out,
                &mut progress,
                &mut deprecated,
                &mut warnings,
                &mut blanks,
                label,
            );
        }
        if NPM_WARN.is_match(line) {
            warnings.push(line);
            continue;
        }
        if !warnings.is_empty() {
            flush(
                &mut out,
                &mut progress,
                &mut deprecated,
                &mut warnings,
                &mut blanks,
                label,
            );
        }
        out.push(line.to_owned());
    }
    flush(
        &mut out,
        &mut progress,
        &mut deprecated,
        &mut warnings,
        &mut blanks,
        label,
    );
    out.join("\n")
}

pub(super) fn tests(text: &str, max_lines: usize) -> String {
    let lines = text.split('\n').collect::<Vec<_>>();
    let failures = text.contains("FAIL") || text.contains("failed");
    if !failures && lines.len() > max_lines {
        let summary = lines
            .iter()
            .filter(|l| {
                l.contains("passed")
                    || l.contains("PASS")
                    || l.contains("Tests:")
                    || l.contains("test result:")
            })
            .copied()
            .collect::<Vec<_>>();
        if !summary.is_empty() {
            return format!(
                "{}\n... (all tests passed; {} verbose lines omitted)",
                summary.join("\n"),
                lines.len() - summary.len()
            );
        }
    }
    if failures {
        return lines
            .iter()
            .filter(|l| !l.trim().starts_with("PASS ") && !l.trim().starts_with("--- PASS:"))
            .copied()
            .collect::<Vec<_>>()
            .join("\n");
    }
    truncate(text, max_lines, None)
}
pub(super) fn package(text: &str, max_lines: usize) -> String {
    let mut s = text.to_owned();
    if PIP_REQ.is_match(&s) {
        let mut rest = Vec::new();
        let mut count = 0;
        for line in s.split('\n') {
            if line.trim().starts_with("Requirement already satisfied:") {
                count += 1;
            } else {
                rest.push(line);
            }
        }
        if count > 2 {
            s = format!(
                "... ({count} packages already satisfied)\n{}",
                rest.join("\n")
            );
        }
    }
    if CARGO_COMPILE.is_match(&s) {
        let mut rest = Vec::new();
        let mut count = 0;
        for line in s.split('\n') {
            if line.trim().starts_with("Compiling ") {
                count += 1;
            } else {
                rest.push(line);
            }
        }
        if count > 3 {
            s = format!("... ({count} crates compiled)\n{}", rest.join("\n"));
        }
    }
    let kept = s
        .split('\n')
        .filter(|line| {
            let t = line.trim();
            !t.contains("packages are looking for funding") && !t.contains("run `npm fund`")
        })
        .collect::<Vec<_>>();
    if kept.len() > max_lines {
        truncate(&kept.join("\n"), max_lines, None)
    } else {
        kept.join("\n")
    }
}
pub(super) fn container(text: &str, max_lines: usize) -> String {
    let lines = text.split('\n').collect::<Vec<_>>();
    if lines.len() <= max_lines {
        return text.into();
    }
    let rows = &lines[1..];
    if rows.len() > max_lines {
        let keep = max_lines.saturating_sub(2).max(5);
        let mut out = vec![lines[0].to_owned()];
        out.extend(rows.iter().take(keep).map(|s| (*s).to_owned()));
        out.push(format!(
            "... ({} table entries truncated)",
            rows.len() - keep
        ));
        out.join("\n")
    } else {
        truncate(text, max_lines, None)
    }
}
fn truncate(text: &str, limit: usize, _diagnostics: Option<&Regex>) -> String {
    let lines = text.split('\n').map(str::to_owned).collect::<Vec<_>>();
    if lines.len() <= limit {
        return text.into();
    }
    let mut head = limit * 6 / 10;
    let mut tail = limit - head;
    if head < 1 {
        head = 1
    }
    if tail < 1 {
        tail = 1
    }
    if head + tail >= lines.len() {
        head = lines.len() / 2;
        tail = lines.len() - head;
    }
    let (head, preserved, tail, dropped) = super::split_for_truncation(&lines, head, tail, None);
    let mut out = head.to_vec();
    out.push(format!("... ({dropped} lines truncated)"));
    out.extend(preserved.into_iter().cloned());
    out.extend_from_slice(tail);
    out.join("\n")
}
