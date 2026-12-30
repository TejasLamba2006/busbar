use serde::Deserialize;
use unicode_normalization::UnicodeNormalization;

pub(super) const DEFAULT_MAX_RESULTS: u32 = 5;
pub(super) const MAX_SEARCH_RESULTS: u32 = 100;

#[derive(Deserialize)]
pub(super) struct SearchInput {
    pub query: Option<String>,
    pub prompt: Option<String>,
    pub max_results: Option<i64>,
    pub country: Option<String>,
    pub language: Option<String>,
    pub search_type: Option<String>,
    pub speed: Option<String>,
    pub domain_filter: Option<Vec<String>>,
    pub time_range: Option<String>,
    pub offset: Option<i64>,
}

pub(super) fn sanitize_query(query: &str) -> Option<String> {
    if query
        .chars()
        .any(|ch| (ch.is_control() && !matches!(ch, '\t' | '\n')) || ch == '\u{7f}')
    {
        return None;
    }
    let normalized = query.nfkc().collect::<String>();
    let query = normalized.split_whitespace().collect::<Vec<_>>().join(" ");
    (!query.is_empty()).then_some(query)
}

impl SearchInput {
    pub fn query(&self) -> Option<String> {
        self.query
            .as_deref()
            .and_then(sanitize_query)
            .or_else(|| self.prompt.as_deref().and_then(sanitize_query))
    }

    pub fn max_results(&self, maximum: u32) -> u32 {
        self.max_results
            .filter(|count| *count > 0)
            .and_then(|count| u32::try_from(count).ok())
            .unwrap_or(DEFAULT_MAX_RESULTS)
            .min(maximum)
    }
}

#[cfg(test)]
mod tests {
    use super::sanitize_query;

    #[test]
    fn sanitizes_whitespace_and_refuses_controls() {
        assert_eq!(
            sanitize_query("  Rust\t search\n  ").as_deref(),
            Some("Rust search")
        );
        assert_eq!(
            sanitize_query("ＡＢＣ　search").as_deref(),
            Some("ABC search")
        );
        assert_eq!(sanitize_query("bad\u{1b}query"), None);
        assert_eq!(sanitize_query(" \n "), None);
    }
}
