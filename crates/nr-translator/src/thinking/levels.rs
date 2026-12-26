//! Effort and token-budget conversions shared by provider writers.

/// Ordered discrete effort levels, from least to most reasoning.
pub const EFFORT_LEVELS: [&str; 6] = ["minimal", "low", "medium", "high", "xhigh", "max"];

/// Convert an effort value into its documented token budget.
pub fn effort_to_budget(level: &str) -> Option<i64> {
    match level.to_ascii_lowercase().as_str() {
        "none" => Some(0),
        "minimal" => Some(512),
        "low" => Some(1_024),
        "medium" => Some(8_192),
        "high" => Some(24_576),
        "xhigh" => Some(32_768),
        "max" => Some(128_000),
        _ => None,
    }
}

/// Return effort's budget, using medium for unknown values.
pub fn budget_for_level(level: &str) -> i64 {
    effort_to_budget(level)
        .filter(|budget| *budget > 0)
        .unwrap_or(8_192)
}

/// Map a budget to closest effort at the upstream midpoint boundaries.
pub fn budget_to_level(budget: i64) -> &'static str {
    match budget {
        i64::MIN..=0 => "",
        1..=768 => "minimal",
        769..=4_096 => "low",
        4_097..=16_384 => "medium",
        16_385..=28_672 => "high",
        28_673..=80_384 => "xhigh",
        _ => "max",
    }
}

/// Map a Gemini budget to an OpenAI effort level.
pub fn budget_to_effort(budget: i64) -> &'static str {
    match budget {
        i64::MIN..=0 => "",
        1..=2_048 => "low",
        2_049..=16_384 => "medium",
        _ => "high",
    }
}

/// Convert an effort to Gemini's `minimal|low|medium|high` enum.
pub fn effort_to_gemini_level(level: &str) -> &'static str {
    match level.trim().to_ascii_lowercase().as_str() {
        "none" | "off" | "minimal" => "minimal",
        "low" => "low",
        "medium" => "medium",
        _ => "high",
    }
}

/// Convert an intent to a level; a non-positive budget uses medium.
pub fn to_level(intent: Option<&super::Intent>) -> String {
    match intent {
        None | Some(super::Intent::None) => String::new(),
        Some(super::Intent::Auto) => "auto".into(),
        Some(super::Intent::Level(level)) => level.clone(),
        Some(super::Intent::Budget(budget)) => {
            let level = budget_to_level(*budget);
            if level.is_empty() {
                "medium".into()
            } else {
                level.into()
            }
        }
    }
}

/// Convert an intent to a token budget, optionally clamped to bounds.
pub fn to_budget(intent: Option<&super::Intent>, bounds: Option<(i64, i64)>) -> Option<i64> {
    let mut budget = match intent? {
        super::Intent::Budget(value) => *value,
        super::Intent::Level(level) => effort_to_budget(level)?,
        super::Intent::Auto => return Some(-1),
        super::Intent::None => return None,
    }
    .max(0);
    if let Some((min, max)) = bounds {
        if min > 0 {
            budget = budget.max(min);
        }
        if max > 0 {
            budget = budget.min(max);
        }
    }
    Some(budget)
}

/// Convert intent into the Gemini 3 thinking-level dialect.
pub fn to_gemini_thinking_level(intent: Option<&super::Intent>) -> &'static str {
    match intent {
        None | Some(super::Intent::Auto) => "high",
        Some(super::Intent::None) => "minimal",
        Some(other) => effort_to_gemini_level(&to_level(Some(other))),
    }
}

/// Convert intent into Kimi's reasoning-effort dialect.
pub fn to_kimi_reasoning_effort(intent: Option<&super::Intent>) -> &'static str {
    match to_level(intent).as_str() {
        "auto" => "high",
        "minimal" | "low" => "low",
        "medium" => "medium",
        "high" => "high",
        "xhigh" | "max" => "max",
        _ => "",
    }
}

/// Keep an effort within the level set a model advertises.
pub fn normalize_openai_level(level: &str, supported: &[String]) -> String {
    if level != "max" && level != "ultra" {
        return if known_effort(level) {
            level.trim().to_ascii_lowercase()
        } else {
            "medium".into()
        };
    }
    if supported.iter().any(|item| item == level) {
        return level.to_owned();
    }
    if level == "ultra" && supported.iter().any(|item| item == "max") {
        return "max".into();
    }
    "xhigh".into()
}

/// Report whether a level belongs to the standard effort vocabulary.
pub fn known_effort(level: &str) -> bool {
    let level = level.trim().to_ascii_lowercase();
    EFFORT_LEVELS.contains(&level.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_midpoints_and_vocabularies_match_upstream() {
        for (budget, level) in [
            (0, ""),
            (-5, ""),
            (1, "minimal"),
            (768, "minimal"),
            (769, "low"),
            (4096, "low"),
            (4097, "medium"),
            (16384, "medium"),
            (16385, "high"),
            (28672, "high"),
            (28673, "xhigh"),
            (80384, "xhigh"),
            (80385, "max"),
        ] {
            assert_eq!(budget_to_level(budget), level);
        }
        for (level, budget) in [
            ("none", 0),
            ("minimal", 512),
            ("low", 1024),
            ("medium", 8192),
            ("high", 24576),
            ("xhigh", 32768),
            ("max", 128000),
        ] {
            assert_eq!(effort_to_budget(level), Some(budget));
        }
    }

    #[test]
    fn request_budgets_clamp_and_auto_is_unbounded_sentinel() {
        assert_eq!(
            to_budget(Some(&super::super::Intent::Budget(99)), Some((1000, 5000))),
            Some(1000)
        );
        assert_eq!(
            to_budget(
                Some(&super::super::Intent::Budget(9000)),
                Some((1000, 5000))
            ),
            Some(5000)
        );
        assert_eq!(to_budget(Some(&super::super::Intent::Auto), None), Some(-1));
        assert_eq!(to_budget(Some(&super::super::Intent::None), None), None);
    }

    #[test]
    fn go_effort_mappings_match_case_insensitive_contract() {
        for (name, budget) in [
            ("none", 0),
            ("minimal", 512),
            ("low", 1024),
            ("medium", 8192),
            ("high", 24576),
            ("xhigh", 32768),
            ("max", 128000),
        ] {
            assert_eq!(effort_to_budget(name), Some(budget));
        }
        assert_eq!(effort_to_budget("HIGH"), Some(24576));
        assert_eq!(effort_to_budget("bogus"), None);
        for (name, want) in [
            ("none", "minimal"),
            ("off", "minimal"),
            ("minimal", "minimal"),
            ("low", "low"),
            ("medium", "medium"),
            ("xhigh", "high"),
            ("max", "high"),
            ("banana", "high"),
            ("", "high"),
        ] {
            assert_eq!(effort_to_gemini_level(name), want);
        }
        assert_eq!(normalize_openai_level("banana", &[]), "medium");
        assert_eq!(normalize_openai_level("max", &["max".into()]), "max");
        assert_eq!(normalize_openai_level("max", &["xhigh".into()]), "xhigh");
        assert_eq!(normalize_openai_level("ultra", &["max".into()]), "max");
        assert_eq!(normalize_openai_level("high", &[]), "high");
    }
}
