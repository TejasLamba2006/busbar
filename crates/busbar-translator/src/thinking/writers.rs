//! Effort-level clamping helpers shared by provider-family writers.
use super::levels::{EFFORT_LEVELS, known_effort, normalize_openai_level};
use busbar_providers::caps::CODEX_PERSISTENT;

/// Clamp requested level to target advertised levels.
pub fn level_for(level: &str, supported: &[String]) -> String {
    if level == "max" || level == "ultra" {
        return normalize_openai_level(level, supported);
    }
    if level == "auto" {
        return "auto".into();
    }
    if level == CODEX_PERSISTENT && supported.iter().any(|item| item == level) {
        return level.to_owned();
    }
    let wanted = if known_effort(level) {
        level.trim().to_ascii_lowercase()
    } else {
        "medium".into()
    };
    if supported.is_empty() || supported.iter().any(|candidate| candidate == &wanted) {
        return wanted;
    }
    if wanted == "minimal" && supported.iter().any(|candidate| candidate == "low") {
        return "low".into();
    }
    let rank = |candidate: &str| EFFORT_LEVELS.iter().position(|value| *value == candidate);
    let want_rank = rank(&wanted).unwrap_or(2);
    let mut best: Option<&String> = None;
    let mut lowest: Option<&String> = None;
    for candidate in supported
        .iter()
        .filter(|candidate| candidate.as_str() != "none")
    {
        let Some(current) = rank(candidate) else {
            continue;
        };
        if current <= want_rank && best.is_none_or(|old| rank(old).is_some_and(|n| current > n)) {
            best = Some(candidate);
        }
        if lowest.is_none_or(|old| rank(old).is_some_and(|n| current < n)) {
            lowest = Some(candidate);
        }
    }
    best.or(lowest).cloned().unwrap_or(wanted)
}

/// Resolve effort for the strict OpenAI dialect where auto is not accepted.
pub fn openai_level_for(level: &str, supported: &[String]) -> String {
    if level == "auto" {
        "high".into()
    } else {
        level_for(level, supported)
    }
}

/// Normalize display request to the Anthropic accepted values.
pub fn normalize_display(display: &str) -> &'static str {
    match display.trim().to_ascii_lowercase().as_str() {
        "summarized" => "summarized",
        "omitted" | "none" | "off" | "hidden" | "false" => "omitted",
        _ => "summarized",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clamps_and_resolves_auto() {
        assert_eq!(level_for("auto", &[]), "auto");
        assert_eq!(openai_level_for("auto", &[]), "high");
        assert_eq!(level_for("max", &[]), "xhigh");
        assert_eq!(level_for("minimal", &["low".into(), "high".into()]), "low");
        assert_eq!(normalize_display("off"), "omitted");
    }
}
