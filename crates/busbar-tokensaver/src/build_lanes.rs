use regex::Regex;
use std::collections::HashMap;
use std::sync::LazyLock;

pub(super) const MIN_SAVE_PCT: usize = 30;
static GO_COMMAND: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^go\s+(?:build|vet|install|generate|mod\s+(?:download|tidy|get|verify))\b")
        .expect("constant regex")
});
static GO_PROGRESS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^go: (?:downloading|finding module) ").expect("constant regex"));
static CPP_COMMAND: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:gcc|g\+\+|cc|c(?:89|99|11|17)|clang(?:\+\+)?)\b").expect("constant regex")
});
static CPP_WARNING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(.+?):\d+:\d+:\s+warning:\s+(.+)$").expect("constant regex"));
static NINJA_COMMAND: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(?:ninja|cmake\s+--build)\b").expect("constant regex"));
static NINJA_PROGRESS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\[\d+/\d+\]\s+\S").expect("constant regex"));
static NINJA_NUMBERS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\[(\d+)/(\d+)\]").expect("constant regex"));
static HEX_ROW: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([0-9a-fA-F]{4,16}):?[ \t]+(\S.*)$").expect("constant regex"));

/// Dispatches the command-known build lanes. `None`: no lane owns the command. `Some((None, id))`:
/// the lane claimed the body but changed nothing. `Some((Some(text), id))`: collapsed body.
pub(super) fn compress(
    text: &str,
    command: &str,
    cfg: &super::RTKConfig,
) -> Option<(Option<String>, &'static str)> {
    if GO_COMMAND.is_match(command) {
        return enabled(cfg, "build-go").then(|| (compress_go(text), "build-go"));
    }
    if CPP_COMMAND.is_match(command) {
        return enabled(cfg, "build-cpp").then(|| (compress_cpp(text), "build-cpp"));
    }
    if NINJA_COMMAND.is_match(command) {
        return enabled(cfg, "build-ninja").then(|| (compress_ninja(text), "build-ninja"));
    }
    None
}
fn enabled(cfg: &super::RTKConfig, id: &str) -> bool {
    cfg.filters
        .get(id)
        .copied()
        .or_else(|| cfg.categories.get("build").copied())
        .unwrap_or(true)
}
fn saves_30(before: &str, after: &str) -> bool {
    before.len().saturating_sub(after.len()) * 100 >= MIN_SAVE_PCT * before.len()
}
fn compress_go(text: &str) -> Option<String> {
    let lines = text.split('\n').collect::<Vec<_>>();
    let mut out = Vec::with_capacity(lines.len());
    let (mut changed, mut i) = (false, 0);
    while i < lines.len() {
        if !GO_PROGRESS.is_match(lines[i]) {
            out.push(lines[i].to_owned());
            i += 1;
            continue;
        }
        let start = i;
        while i < lines.len() && GO_PROGRESS.is_match(lines[i]) {
            i += 1
        }
        if i - start > 10 {
            out.push(format!(
                "... ({} modules downloaded; last: {})",
                i - start,
                lines[i - 1]
            ));
            changed = true
        } else {
            out.extend(lines[start..i].iter().map(|s| (*s).to_owned()))
        }
    }
    if !changed {
        return None;
    }
    let c = out.join("\n");
    saves_30(text, &c).then_some(c)
}
fn compress_cpp(text: &str) -> Option<String> {
    let lines = text.split('\n').collect::<Vec<_>>();
    if lines.iter().filter(|s| CPP_WARNING.is_match(s)).count() < 20 {
        return None;
    }
    let (mut out, mut counts, mut order, mut changed) = (
        Vec::with_capacity(lines.len()),
        HashMap::<String, usize>::new(),
        Vec::<String>::new(),
        false,
    );
    for line in lines {
        let Some(c) = CPP_WARNING.captures(line) else {
            out.push(line.to_owned());
            continue;
        };
        let sig = c.get(2)?.as_str();
        if let Some(n) = counts.get_mut(sig) {
            *n += 1;
            changed = true
        } else {
            counts.insert(sig.into(), 0);
            order.push(sig.to_owned());
            out.push(line.into())
        }
    }
    if !changed {
        return None;
    }
    for sig in order {
        let n = counts[&sig];
        if n > 0 {
            out.push(format!("... (warning ×{n}: {sig})"))
        }
    }
    let c = out.join("\n");
    saves_30(text, &c).then_some(c)
}
fn compress_ninja(text: &str) -> Option<String> {
    let lines = text.split('\n').collect::<Vec<_>>();
    let mut out = Vec::with_capacity(lines.len());
    let (mut changed, mut i) = (false, 0);
    while i < lines.len() {
        if !NINJA_PROGRESS.is_match(lines[i]) {
            out.push(lines[i].to_owned());
            i += 1;
            continue;
        }
        let start = i;
        while i < lines.len() && NINJA_PROGRESS.is_match(lines[i]) {
            i += 1
        }
        if i - start > 20 {
            let (first, last) = (lines[start], lines[i - 1]);
            out.push(first.into());
            if let (Some(f), Some(l)) =
                (NINJA_NUMBERS.captures(first), NINJA_NUMBERS.captures(last))
            {
                out.push(format!(
                    "... (progress: {} → {} of {} steps)",
                    f.get(1)?.as_str(),
                    l.get(1)?.as_str(),
                    l.get(2)?.as_str()
                ))
            }
            out.push(last.into());
            changed = true
        } else {
            out.extend(lines[start..i].iter().map(|s| (*s).to_owned()))
        }
    }
    changed.then(|| out.join("\n"))
}
pub(super) fn hexdump(text: &str) -> Option<String> {
    let lines = text.split('\n').collect::<Vec<_>>();
    let n = lines.len();
    if n < HEXDUMP_MIN_RUN {
        return None;
    }
    let exempt = |k: usize| k < HEXDUMP_EDGE_LINES || k + HEXDUMP_EDGE_LINES >= n;
    let hex_offset = |tok: &str| {
        let t = tok.trim_start_matches('0');
        if t.is_empty() {
            "0".to_owned()
        } else {
            t.to_owned()
        }
    };
    let mut out = Vec::with_capacity(n);
    let mut changed = false;
    let mut i = 0;
    while i < n {
        let Some(first) = HEX_ROW.captures(lines[i]).filter(|_| !exempt(i)) else {
            out.push(lines[i].to_owned());
            i += 1;
            continue;
        };
        let key = first.get(2)?.as_str();
        let mut j = i + 1;
        while j < n && !exempt(j) {
            match HEX_ROW.captures(lines[j]) {
                Some(row) if row.get(2)?.as_str() == key => j += 1,
                _ => break,
            }
        }
        out.push(lines[i].to_owned());
        if j - i >= HEXDUMP_MIN_RUN {
            let last = HEX_ROW
                .captures(lines[j - 1])
                .map_or("", |c| c.get(1).map_or("", |m| m.as_str()));
            out.push(format!(
                "... (rows 0x{}-0x{} identical to previous)",
                hex_offset(first.get(1)?.as_str()),
                hex_offset(last)
            ));
            changed = true;
        } else {
            out.extend(lines[i + 1..j].iter().map(|l| (*l).to_owned()));
        }
        i = j;
    }
    changed.then(|| out.join("\n"))
}
const HEXDUMP_MIN_RUN: usize = 10;
const HEXDUMP_EDGE_LINES: usize = 4;
