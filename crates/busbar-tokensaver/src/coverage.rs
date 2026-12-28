use regex::Regex;
use std::sync::LazyLock;

static PYTEST_HEADER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*Name\s+Stmts\s+Miss\s+Cover\b").expect("constant regex"));
static JEST_HEADER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*File\s*\|.*% Stmts").expect("constant regex"));
static PCT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(\d{1,3}(?:\.\d+)?)%$").expect("constant regex"));
static SEP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\s|:-]+$").expect("constant regex"));

pub(super) fn compress(text: &str) -> Option<String> {
    let lines = text.split('\n').collect::<Vec<_>>();
    let mut out = Vec::with_capacity(lines.len());
    let mut changed = false;
    let mut i = 0;
    while i < lines.len() {
        let dialect = if PYTEST_HEADER.is_match(lines[i]) {
            1
        } else if JEST_HEADER.is_match(lines[i]) {
            2
        } else {
            0
        };
        if dialect == 0 {
            out.push(lines[i].to_owned());
            i += 1;
            continue;
        }
        let mut j = i + 1;
        if j < lines.len() && SEP.is_match(lines[j]) {
            j += 1;
        }
        let row_start = j;
        let mut rows = Vec::new();
        while j < lines.len() {
            let Some(pct) = row_percent(dialect, lines[j]) else {
                break;
            };
            if let Some(pct) = pct {
                rows.push((j, pct));
            }
            j += 1;
        }
        out.extend(lines[i..row_start].iter().map(|line| (*line).to_owned()));
        if rows.len() < 30 {
            out.extend(lines[row_start..j].iter().map(|line| (*line).to_owned()));
            i = j;
            continue;
        }
        let mut ri = 0;
        let mut k = row_start;
        while k < j {
            if ri < rows.len() && rows[ri].0 == k {
                out.push(lines[k].to_owned());
                if rows[ri].1 >= 90.0 {
                    let mut end = ri;
                    while end + 1 < rows.len() && rows[end + 1].1 >= 90.0 {
                        end += 1;
                    }
                    out.push(format!("... ({} files ≥ 90% elided)", end - ri + 1));
                    changed = true;
                    k = rows[end].0 + 1;
                    ri = end + 1;
                } else {
                    ri += 1;
                    k += 1;
                }
            } else {
                out.push(lines[k].to_owned());
                k += 1;
            }
        }
        i = j;
    }
    changed.then(|| out.join("\n"))
}
fn row_percent(dialect: u8, line: &str) -> Option<Option<f64>> {
    if dialect == 1 {
        let fields = line.split_whitespace().collect::<Vec<_>>();
        if fields.len() < 4 || fields[0] == "TOTAL" {
            return None;
        }
        return fields
            .iter()
            .find_map(|field| PCT.captures(field))
            .and_then(|c| c.get(1)?.as_str().parse::<f64>().ok())
            .map(Some);
    }
    // istanbul: a blank/separator/pipe-less line ends the table; the "All files" summary stays verbatim.
    if line.trim().is_empty() || SEP.is_match(line) || !line.contains('|') {
        return None;
    }
    let cells = line.split('|').collect::<Vec<_>>();
    if cells.len() < 5 {
        return None;
    }
    if cells[0].trim().starts_with("All files") {
        return Some(None);
    }
    cells[1]
        .trim()
        .trim_end_matches('%')
        .parse::<f64>()
        .ok()
        .map(Some)
}
