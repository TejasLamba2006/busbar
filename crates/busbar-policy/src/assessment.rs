use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Coding,
    Reasoning,
    ReasoningDeep,
    Chat,
    Fast,
    Vision,
    ToolCall,
    StructuredOutput,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    Premium,
    #[default]
    Balanced,
    Fast,
    Free,
}
/// Measured model traits used for categorization and ranking.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModelAssessment {
    pub model_id: String,
    pub latency_p50: Option<i64>,
    pub success_rate: f64,
    pub supports_vision: bool,
    pub supports_tool_call: bool,
    pub supports_structured_output: bool,
    pub categories: Vec<Category>,
    pub tier: Tier,
}
static PATTERNS: LazyLock<Vec<(Regex, Vec<Category>, Tier)>> = LazyLock::new(|| {
    let rows: [(&str, &[Category], Tier); 14] = [
        (
            r"(?i)opus|o[1-4]",
            &[
                Category::ReasoningDeep,
                Category::Coding,
                Category::Reasoning,
            ],
            Tier::Premium,
        ),
        (
            r"(?i)sonnet",
            &[Category::Coding, Category::Reasoning, Category::Chat],
            Tier::Premium,
        ),
        (
            r"(?i)haiku",
            &[Category::Fast, Category::Coding, Category::Chat],
            Tier::Fast,
        ),
        (
            r"(?i)gpt-4|gpt-5",
            &[Category::Coding, Category::Reasoning, Category::Chat],
            Tier::Premium,
        ),
        (
            r"(?i)gpt-3\.5|gpt-4o-mini",
            &[Category::Fast, Category::Chat],
            Tier::Fast,
        ),
        (
            r"(?i)deepseek.*pro|deepseek.*v[3-9]",
            &[Category::Coding, Category::Reasoning],
            Tier::Balanced,
        ),
        (
            r"(?i)cogito",
            &[Category::ReasoningDeep, Category::Reasoning],
            Tier::Balanced,
        ),
        (
            r"(?i)devstral|codestral",
            &[Category::Coding, Category::Fast],
            Tier::Balanced,
        ),
        (
            r"(?i)gemma.*(?:31|71)",
            &[Category::Coding, Category::Reasoning],
            Tier::Balanced,
        ),
        (
            r"(?i)gemma.*(?:4|12)",
            &[Category::Fast, Category::Chat],
            Tier::Fast,
        ),
        (
            r"(?i)gemma.*3",
            &[Category::Fast, Category::Chat],
            Tier::Fast,
        ),
        (
            r"(?i)glm",
            &[Category::Coding, Category::Chat],
            Tier::Balanced,
        ),
        (
            r"(?i)qwen.*72|qwen.*plus",
            &[Category::Reasoning, Category::Coding],
            Tier::Balanced,
        ),
        (
            r"(?i)mini|flash|nano",
            &[Category::Fast, Category::Chat],
            Tier::Fast,
        ),
    ];
    rows.into_iter()
        .map(|(p, c, t)| {
            (
                Regex::new(p)
                    .unwrap_or_else(|_| Regex::new(r"\b\B").unwrap_or_else(|_| unreachable!())),
                c.to_vec(),
                t,
            )
        })
        .collect()
});
/// Pure categorizer for model IDs and measured capability flags.
pub struct Categorizer;
impl Categorizer {
    /// Return capability categories, measured traits first, then first matching model family.
    pub fn categorize(a: &ModelAssessment) -> Vec<Category> {
        let mut out = Vec::new();
        let mut add = |c| {
            if !out.contains(&c) {
                out.push(c)
            }
        };
        if a.latency_p50.is_some_and(|v| v < 2000) {
            add(Category::Fast)
        }
        if a.supports_vision {
            add(Category::Vision)
        }
        if a.supports_tool_call {
            add(Category::ToolCall)
        }
        if a.supports_structured_output {
            add(Category::StructuredOutput)
        }
        if let Some((_, cats, _)) = PATTERNS.iter().find(|(re, _, _)| re.is_match(&a.model_id)) {
            for c in cats {
                add(*c)
            }
        }
        if out.is_empty() {
            out.push(Category::Chat)
        }
        out
    }
    /// Assign price-class tier from model family, balanced if unknown.
    pub fn assign_tier(model: &str) -> Tier {
        PATTERNS
            .iter()
            .find(|(re, _, _)| re.is_match(model))
            .map_or(Tier::Balanced, |(_, _, t)| *t)
    }
    /// Score one category on 0..1 using upstream category weights.
    pub fn fitness(a: &ModelAssessment, c: Category) -> f64 {
        let (tier, speed, success, cost) = match c {
            Category::Coding => (0.4, 0.3, 0.2, 0.1),
            Category::Reasoning => (0.5, 0.1, 0.3, 0.1),
            Category::ReasoningDeep => (0.7, 0.05, 0.2, 0.05),
            Category::Chat => (0.2, 0.3, 0.4, 0.1),
            Category::Fast => (0.1, 0.6, 0.3, 0.0),
            Category::Vision | Category::ToolCall | Category::StructuredOutput => {
                (0.3, 0.1, 0.5, 0.1)
            }
        };
        let tier_score = match a.tier {
            Tier::Premium => 1.0,
            Tier::Balanced => 0.67,
            Tier::Fast => 0.5,
            Tier::Free => 0.0,
        };
        let speed_score = a
            .latency_p50
            .map_or(0.5, |v| (1.0 - v as f64 / 15000.0).max(0.0));
        tier * tier_score + speed * speed_score + success * a.success_rate + cost * 0.5
    }
    /// Score model categories, rounded to two decimals.
    pub fn all_fitness(a: &ModelAssessment) -> std::collections::HashMap<Category, f64> {
        a.categories
            .iter()
            .map(|c| {
                (
                    *c,
                    (Self::fitness(a, *c) * 100.0 + 0.5) as i64 as f64 / 100.0,
                )
            })
            .collect()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scores_and_matches_family_order() {
        let a = ModelAssessment {
            model_id: "claude-haiku-4".into(),
            latency_p50: Some(1000),
            success_rate: 0.9,
            tier: Categorizer::assign_tier("claude-haiku-4"),
            ..ModelAssessment::default()
        };
        assert_eq!(
            Categorizer::categorize(&a),
            [Category::Fast, Category::Coding, Category::Chat]
        );
        assert_eq!(a.tier, Tier::Fast);
        assert!(Categorizer::fitness(&a, Category::Fast) > 0.5);
    }
}
