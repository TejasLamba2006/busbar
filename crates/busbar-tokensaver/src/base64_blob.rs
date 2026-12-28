use regex::Regex;
use std::sync::LazyLock;

static DATA_URI: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"data:([a-zA-Z0-9.+-]+);base64,([A-Za-z0-9+/]{512,}={0,2})")
        .expect("constant regex")
});
static BASE64_RUN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[A-Za-z0-9+/]{512,}={0,2}").expect("constant regex"));
pub(super) fn collapse(text: &str) -> Option<String> {
    if !BASE64_RUN.is_match(text) {
        return None;
    }
    let data = DATA_URI.replace_all(text, |captures: &regex::Captures<'_>| {
        format!(
            "data:{};base64,… ({} base64 chars elided)",
            &captures[1],
            captures[2].len()
        )
    });
    let output = BASE64_RUN
        .replace_all(&data, |captures: &regex::Captures<'_>| {
            format!("… ({} base64 chars elided)", captures[0].len())
        })
        .into_owned();
    (output.len() < text.len()).then_some(output)
}
