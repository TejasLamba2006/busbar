use std::collections::HashMap;

/// Merges comma-separated Anthropic beta flags in first-seen order without duplicates.
pub fn merge_anthropic_beta<'a>(values: impl IntoIterator<Item = &'a str>) -> String {
    let mut flags = Vec::new();
    for flag in values
        .into_iter()
        .flat_map(|value| value.split(','))
        .map(str::trim)
    {
        if !flag.is_empty() && !flags.contains(&flag) {
            flags.push(flag);
        }
    }
    flags.join(",")
}

/// Anthropic's signature-only thinking beta (Go `AnthropicBetaRedactThinking`); it blanks the
/// summaries a body asks for with `thinking.display: "summarized"`.
pub const ANTHROPIC_BETA_REDACT_THINKING: &str = "redact-thinking-2026-02-12";

/// Returns a copy of `headers` with one `Anthropic-Beta` flag removed. The registry's header map is
/// shared by every request, so a request-scoped edit copies instead of mutating. A map without the
/// header is returned unchanged.
pub fn without_beta_flag(headers: &HashMap<String, String>, flag: &str) -> HashMap<String, String> {
    let Some(current) = headers.get("Anthropic-Beta") else {
        return headers.clone();
    };
    let kept: Vec<&str> = current
        .split(',')
        .map(str::trim)
        .filter(|existing| !existing.is_empty() && *existing != flag)
        .collect();
    let mut copy = headers.clone();
    copy.insert("Anthropic-Beta".to_owned(), kept.join(","));
    copy
}

/// Returns a header-map copy with one entry set.
pub fn with_header(
    headers: &HashMap<String, String>,
    key: &str,
    value: &str,
) -> HashMap<String, String> {
    let mut copy = headers.clone();
    copy.insert(key.to_owned(), value.to_owned());
    copy
}
