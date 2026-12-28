use regex::Regex;
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::LazyLock;

static PYTEST_BANNER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"=+\s+test session starts\s+=+").expect("constant regex"));
static FAILURES_HEADER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^=+\s+(?:FAILURES|ERRORS)\s+=+\s*$").expect("constant regex")
});
static GO_FAIL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^--- FAIL:|^FAIL\t|^panic:").expect("constant regex"));
static GO_JSON: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r####""Action"\s*:\s*"(?:output|fail|pass|skip)""####).expect("constant regex")
});
static OSC: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)").expect("constant regex"));
static ANSI: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\x1b\[[0-9;]*[a-zA-Z]").expect("constant regex"));

pub(super) fn compress(text: &str) -> Option<String> {
    if PYTEST_BANNER.is_match(text) || FAILURES_HEADER.is_match(text) {
        let clean = ANSI
            .replace_all(OSC.replace_all(text, "").as_ref(), "")
            .into_owned();
        if let Some(m) = FAILURES_HEADER.find(&clean) {
            return Some(clean[m.start()..].into());
        }
        return PYTEST_BANNER.is_match(text).then_some(clean);
    }
    if GO_JSON.is_match(text) || GO_FAIL.is_match(text) {
        return go(text);
    }
    None
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct GoEvent {
    #[serde(rename = "Action")]
    action: String,
    #[serde(rename = "Test")]
    test: String,
    #[serde(rename = "Package")]
    package: String,
    #[serde(rename = "Output")]
    output: String,
}
fn go(text: &str) -> Option<String> {
    if !GO_JSON.is_match(text) {
        if !GO_FAIL.is_match(text) {
            return None;
        }
        return Some(super::category::tests(text, text.split('\n').count()));
    }
    let mut order = Vec::<String>::new();
    let mut buffers = HashMap::<String, Vec<String>>::new();
    let mut failed_names = HashMap::<String, bool>::new();
    let mut summaries = Vec::new();
    let mut packages = HashMap::<String, bool>::new();
    let (mut passed, mut failed, mut skipped) = (0, 0, 0);
    for line in text.split('\n') {
        let Ok(event) = serde_json::from_str::<GoEvent>(line) else {
            continue;
        };
        if event.action.is_empty() {
            continue;
        }
        packages.insert(event.package.clone(), true);
        let key = format!("{}/{}", event.package, event.test);
        match event.action.as_str() {
            "output" => {
                if !event.test.is_empty() {
                    if !buffers.contains_key(&key) {
                        order.push(key.clone());
                    }
                    buffers
                        .entry(key)
                        .or_default()
                        .push(event.output.trim_end_matches('\n').to_owned());
                } else if !event.output.trim().is_empty() {
                    summaries.push(event.output.trim_end_matches('\n').to_owned());
                }
            }
            "pass" => {
                if !event.test.is_empty() {
                    passed += 1
                }
            }
            "skip" => {
                if !event.test.is_empty() {
                    skipped += 1
                }
            }
            "fail" if !event.test.is_empty() => {
                failed += 1;
                failed_names.insert(key.clone(), true);
                if let Some(buffer) = buffers.get_mut(&key) {
                    buffer.push(format!("--- FAIL: {}", event.test));
                }
            }
            _ => {}
        }
    }
    if failed == 0 {
        return None;
    }
    let mut header = format!(
        "Go test: {passed} passed, {failed} failed in {} packages",
        packages.len()
    );
    if skipped > 0 {
        header.push_str(&format!(", {skipped} skipped"));
    }
    let mut out = vec![header];
    for name in order {
        if failed_names.contains_key(&name)
            && let Some(lines) = buffers.get(&name)
        {
            out.extend(lines.iter().cloned());
        }
    }
    out.extend(summaries.into_iter().filter(|line| {
        line.starts_with("FAIL") || line.starts_with("ok ") || line.starts_with("---")
    }));
    Some(out.join("\n"))
}
