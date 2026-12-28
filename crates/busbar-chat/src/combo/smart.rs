use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fmt;

pub const MODE_GLOB: &str = "glob";
pub const MODE_KEYWORD: &str = "keyword";
pub const MODE_REGEX: &str = "regex";
pub const EFFECT_INCLUDE: &str = "include";
pub const EFFECT_EXCLUDE: &str = "exclude";
pub const REGEX_PREFIX: &str = "re:";
pub const DEFAULT_MAX_MEMBERS: i64 = 20;
pub const KIND_LLM: &str = "llm";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub pattern: String,
    #[serde(default = "default_mode")]
    pub mode: String,
    #[serde(default = "default_effect")]
    pub effect: String,
    #[serde(default = "enabled")]
    pub enabled: bool,
    #[serde(default = "default_max_members")]
    pub max_members: i64,
    #[serde(default)]
    pub all_kinds: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resolved: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluded: Vec<String>,
}

fn default_mode() -> String {
    MODE_GLOB.into()
}
fn default_effect() -> String {
    EFFECT_INCLUDE.into()
}
fn enabled() -> bool {
    true
}
fn default_max_members() -> i64 {
    DEFAULT_MAX_MEMBERS
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Candidate {
    pub id: String,
    pub bare: String,
    pub alt_id: String,
    pub kind: String,
    pub addable: bool,
    pub live: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RulePreview {
    pub id: String,
    pub matched: usize,
    pub applied: usize,
    pub capped: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PreviewResult {
    pub models: Vec<String>,
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub rules: Vec<RulePreview>,
}

#[derive(Debug)]
pub struct RuleError {
    pub code: &'static str,
    pub message: String,
}

impl fmt::Display for RuleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for RuleError {}

fn error(code: &'static str, message: impl Into<String>) -> RuleError {
    RuleError {
        code,
        message: message.into(),
    }
}

pub fn validate(rule: &Rule) -> Result<(), RuleError> {
    let pattern = rule.pattern.trim();
    if pattern.is_empty() {
        return Err(error("EMPTY_PATTERN", "a rule needs a pattern"));
    }
    if pattern.starts_with('!') || pattern.starts_with('-') {
        return Err(error(
            "INVALID_RULE_PATTERN",
            "a pattern may not start with ! or -; set effect to exclude instead",
        ));
    }
    if rule.mode == MODE_GLOB && pattern.split('*').any(|segment| segment == "!") {
        return Err(error(
            "INVALID_RULE_PATTERN",
            "a ! must be followed by the segment it excludes",
        ));
    }
    match rule.mode.as_str() {
        MODE_GLOB | MODE_KEYWORD => {}
        MODE_REGEX => {
            let Some(expression) = pattern.strip_prefix(REGEX_PREFIX) else {
                return Err(error(
                    "INVALID_REGEX",
                    "a regex pattern must start with re:",
                ));
            };
            Regex::new(expression)
                .map_err(|e| error("INVALID_REGEX", format!("regex does not compile: {e}")))?;
        }
        _ => {
            return Err(error(
                "INVALID_RULE_MODE",
                "mode must be glob, keyword, or regex",
            ));
        }
    }
    if rule.effect != EFFECT_INCLUDE && rule.effect != EFFECT_EXCLUDE {
        return Err(error(
            "INVALID_RULE_EFFECT",
            "effect must be include or exclude",
        ));
    }
    if rule.max_members < 0 {
        return Err(error(
            "INVALID_RULE_LIMIT",
            "maxMembers may not be negative (0 means unlimited)",
        ));
    }
    Ok(())
}

pub fn validate_all(rules: &[Rule]) -> Result<(), RuleError> {
    rules.iter().try_for_each(validate)
}

pub fn parse_rules(raw: &str) -> Result<Vec<Rule>, serde_json::Error> {
    if matches!(raw.trim(), "" | "[]" | "null") {
        return Ok(Vec::new());
    }
    let mut value: serde_json::Value = match serde_json::from_str(raw.trim()) {
        Ok(value) => value,
        Err(error) => {
            if let Ok(inner) = serde_json::from_str::<String>(raw.trim()) {
                return parse_rules_depth(&inner, 1).map_err(|nested| {
                    serde_json::Error::io(std::io::Error::other(format!(
                        "smart: stored rules unreadable: {nested}"
                    )))
                });
            }
            return Err(serde_json::Error::io(std::io::Error::other(format!(
                "smart: stored rules unreadable: {error}"
            ))));
        }
    };
    for depth in 0..3 {
        if let Some(inner) = value.as_str() {
            let inner_trimmed = inner.trim();
            if inner_trimmed.is_empty() || matches!(inner_trimmed, "[]" | "null") {
                return Ok(Vec::new());
            }
            value = serde_json::from_str(inner_trimmed).map_err(|nested| {
                serde_json::Error::io(std::io::Error::other(format!(
                    "smart: stored rules unreadable: {nested}"
                )))
            })?;
        } else {
            let mut rules: Vec<Rule> = serde_json::from_value(value).map_err(|nested| {
                serde_json::Error::io(std::io::Error::other(format!(
                    "smart: stored rules unreadable: {nested}"
                )))
            })?;
            normalize_rules(&mut rules);
            return Ok(rules);
        }
        if depth == 2 && value.is_string() {
            return Err(serde_json::Error::io(std::io::Error::other(
                "smart: stored rules exceed encoding depth",
            )));
        }
    }
    unreachable!()
}

fn parse_rules_depth(raw: &str, depth: usize) -> Result<Vec<Rule>, serde_json::Error> {
    if depth > 3 {
        return Err(serde_json::Error::io(std::io::Error::other(
            "smart: stored rules exceed encoding depth",
        )));
    }
    match serde_json::from_str::<Vec<Rule>>(raw) {
        Ok(mut rules) => {
            normalize_rules(&mut rules);
            Ok(rules)
        }
        Err(error) => match serde_json::from_str::<String>(raw) {
            Ok(inner) => parse_rules_depth(&inner, depth + 1),
            Err(_) => Err(error),
        },
    }
}

/// Reads a rule list from a request body: an array of rule objects, the raw
/// JSON string the column holds, or null for no rules. Ids are assigned to
/// rules that arrive without one (Go `DecodeRules`).
pub fn decode_rules(value: &serde_json::Value) -> Result<Vec<Rule>, serde_json::Error> {
    match value {
        serde_json::Value::Null => Ok(Vec::new()),
        serde_json::Value::String(raw) => parse_rules(raw),
        other => {
            let mut rules: Vec<Rule> = serde_json::from_value(other.clone()).map_err(|e| {
                serde_json::Error::io(std::io::Error::other(format!(
                    "smart: rules must be an array of rule objects: {e}"
                )))
            })?;
            normalize_rules(&mut rules);
            Ok(rules)
        }
    }
}

pub fn encode_rules(rules: &[Rule]) -> Result<String, serde_json::Error> {
    if rules.is_empty() {
        return Ok("[]".into());
    }
    serde_json::to_string(rules)
}

pub fn auto_members(rules: &[Rule]) -> Vec<String> {
    let mut ids = rules
        .iter()
        .filter(|r| r.enabled && r.effect == EFFECT_INCLUDE)
        .flat_map(|r| r.resolved.iter().cloned())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    ids.sort();
    ids
}

pub fn reconcile(
    models: &[String],
    rules: &[Rule],
    candidates: &[Candidate],
) -> Result<(Vec<String>, Vec<Rule>, bool), RuleError> {
    let (preview, next_rules, dirty) = build_plan(models, rules, candidates)?;
    Ok((preview.models, next_rules, dirty))
}

pub fn preview(
    models: &[String],
    rules: &[Rule],
    candidates: &[Candidate],
) -> Result<PreviewResult, RuleError> {
    build_plan(models, rules, candidates).map(|(result, _, _)| result)
}

fn build_plan(
    models: &[String],
    rules: &[Rule],
    candidates: &[Candidate],
) -> Result<(PreviewResult, Vec<Rule>, bool), RuleError> {
    validate_all(rules)?;
    let mut rules = rules.to_vec();
    normalize_rules(&mut rules);
    validate_all(&rules)?;
    let mut dirty = false;
    let mut output = clean_ids(models);
    dirty |= output.len() != models.len();

    let denied = rules
        .iter()
        .filter(|r| r.enabled && r.effect == EFFECT_EXCLUDE)
        .flat_map(|r| {
            candidates
                .iter()
                .filter(move |c| matches(r, c))
                .map(|c| c.id.clone())
        })
        .collect::<HashSet<_>>();
    // Liveness is keyed by every spelling a stored member may use, so a member
    // is never pruned for being written the other way round.
    let mut live: HashMap<&str, &Candidate> = HashMap::new();
    for candidate in candidates.iter().filter(|c| c.live) {
        live.insert(candidate.id.as_str(), candidate);
        if !candidate.bare.is_empty() {
            live.insert(candidate.bare.as_str(), candidate);
        }
        if !candidate.alt_id.is_empty() {
            live.insert(candidate.alt_id.as_str(), candidate);
        }
    }
    // Live models already occupying a combo slot, by the candidate's own id.
    let mut present: HashSet<String> = output
        .iter()
        .filter_map(|member| live.get(member.as_str()).map(|c| c.id.clone()))
        .collect();
    let mut result = PreviewResult {
        models: output.clone(),
        ..PreviewResult::default()
    };

    for rule in &mut rules {
        if !rule.enabled || rule.effect != EFFECT_INCLUDE {
            result.rules.push(RulePreview {
                id: rule.id.clone(),
                matched: rule.resolved.len(),
                applied: rule.resolved.len(),
                capped: false,
            });
            continue;
        }
        // A member the operator pulled out by hand is recorded first, so the
        // pass that notices the removal also stops offering it back.
        let user_removed = rule
            .resolved
            .iter()
            .filter(|id| !output.contains(id))
            .cloned()
            .collect::<Vec<_>>();
        if !user_removed.is_empty() {
            rule.excluded = clean_ids(
                &rule
                    .excluded
                    .iter()
                    .chain(user_removed.iter())
                    .cloned()
                    .collect::<Vec<_>>(),
            );
            dirty = true;
        }
        let excluded = rule
            .excluded
            .iter()
            .map(String::as_str)
            .collect::<HashSet<_>>();
        let mut desired = Vec::new();
        let mut matched_count = 0;
        for candidate in candidates {
            if !candidate.addable
                || !candidate.live
                || denied.contains(&candidate.id)
                || (!rule.all_kinds && candidate.kind != KIND_LLM)
                || excluded.contains(candidate.id.as_str())
                || excluded.contains(candidate.bare.as_str())
                || (!candidate.alt_id.is_empty() && excluded.contains(candidate.alt_id.as_str()))
                || !matches(rule, candidate)
            {
                continue;
            }
            matched_count += 1;
            desired.push(candidate.id.clone());
        }
        desired.sort();
        // The cap keeps models already in the combo first, then fills the rest
        // in the order the gateway would try them.
        let mut capped = false;
        if rule.max_members > 0 && desired.len() > rule.max_members as usize {
            let limit = rule.max_members as usize;
            let mut kept = desired
                .iter()
                .filter(|id| present.contains(*id))
                .cloned()
                .collect::<Vec<_>>();
            for id in &desired {
                if kept.len() >= limit {
                    break;
                }
                if !present.contains(id) {
                    kept.push(id.clone());
                }
            }
            desired = kept;
            capped = true;
        }
        let mut remove = Vec::new();
        for id in &rule.resolved {
            if desired.contains(id) {
                continue;
            }
            match live.get(id.as_str()) {
                // Gone: the row was deleted, the node removed or turned off.
                None => remove.push(id.clone()),
                // Alive but unreachable: not evidence of death, so it stays.
                Some(candidate) if !candidate.addable => {}
                // Same model, still selected under its own spelling.
                Some(candidate) if desired.contains(&candidate.id) => {}
                Some(_) => remove.push(id.clone()),
            }
        }
        // One slot per model across spellings: skip anything already claimed
        // or present under any spelling.
        let add = desired
            .iter()
            .filter(|id| !rule.resolved.contains(id) && !present.contains(*id))
            .cloned()
            .collect::<Vec<_>>();
        if !remove.is_empty() {
            output.retain(|id| !remove.contains(id));
            result.removed.extend(remove);
            dirty = true;
        }
        if !add.is_empty() {
            output.extend(add.iter().cloned());
            present.extend(add.iter().cloned());
            result.added.extend(add);
            dirty = true;
        }
        rule.resolved = desired;
        result.rules.push(RulePreview {
            id: rule.id.clone(),
            matched: matched_count,
            applied: rule.resolved.len(),
            capped,
        });
    }
    result.models = output;
    Ok((result, rules, dirty))
}

fn normalize_rules(rules: &mut [Rule]) {
    for (index, rule) in rules.iter_mut().enumerate() {
        rule.id = rule.id.trim().to_owned();
        if rule.id.is_empty() {
            rule.id = format!("r{}", index + 1);
        }
        rule.pattern = rule.pattern.trim().to_owned();
        if rule.mode.trim().is_empty() {
            rule.mode = MODE_GLOB.into();
        }
        if rule.effect.trim().is_empty() {
            rule.effect = EFFECT_INCLUDE.into();
        }
        rule.resolved = clean_ids(&rule.resolved);
        rule.excluded = clean_ids(&rule.excluded);
    }
}

fn clean_ids(ids: &[String]) -> Vec<String> {
    let mut seen = HashSet::with_capacity(ids.len());
    ids.iter()
        .map(|id| id.trim())
        .filter(|id| !id.is_empty() && seen.insert(*id))
        .map(str::to_owned)
        .collect()
}

fn matches(rule: &Rule, candidate: &Candidate) -> bool {
    [
        candidate.id.as_str(),
        candidate.bare.as_str(),
        candidate.alt_id.as_str(),
    ]
    .iter()
    .filter(|id| !id.is_empty())
    .any(|id| match rule.mode.as_str() {
        MODE_REGEX => rule
            .pattern
            .strip_prefix(REGEX_PREFIX)
            .and_then(|expression| Regex::new(&format!("^(?:{expression})$")).ok())
            .is_some_and(|regex| regex.is_match(id)),
        MODE_KEYWORD => id
            .to_lowercase()
            .contains(&rule.pattern.trim().to_lowercase()),
        _ => match_glob(&rule.pattern, id),
    })
}

pub fn match_glob(pattern: &str, model_id: &str) -> bool {
    let pattern = pattern.trim();
    let target = model_id.trim();
    if pattern.is_empty() || target.is_empty() {
        return false;
    }
    if !pattern.contains('*') {
        return pattern.eq_ignore_ascii_case(target);
    }
    if pattern == "*" {
        return true;
    }
    let lower = target.to_lowercase();
    let parts = pattern.split('*').collect::<Vec<_>>();
    if parts
        .iter()
        .map(|part| part.trim())
        .filter_map(|part| part.strip_prefix('!'))
        .map(str::trim)
        .filter(|term| !term.is_empty())
        .any(|term| lower.contains(&term.to_lowercase()))
    {
        return false;
    }
    let positives = parts
        .iter()
        .map(|part| part.trim())
        .filter(|part| !part.starts_with('!'))
        .collect::<Vec<_>>();
    let wildcard_with_exclusions = parts.first().is_some_and(|part| part.trim().is_empty())
        && parts.iter().any(|part| {
            part.trim()
                .strip_prefix('!')
                .is_some_and(|term| !term.trim().is_empty())
        });
    if positives.is_empty()
        || (positives.len() == 1 && positives[0].is_empty())
        || (positives.iter().all(|part| part.is_empty()) && !wildcard_with_exclusions)
    {
        return false;
    }
    let mut expression = String::from("(?i)^");
    for (index, segment) in positives.iter().enumerate() {
        if index > 0 {
            expression.push_str(".*");
        }
        expression.push_str(&regex::escape(segment));
    }
    expression.push('$');
    Regex::new(&expression).is_ok_and(|regex| regex.is_match(target))
}

#[cfg(test)]
#[path = "smart_tests.rs"]
mod tests;

#[cfg(test)]
mod existing_tests {
    use super::*;

    fn rule(pattern: &str) -> Rule {
        Rule {
            id: String::new(),
            pattern: pattern.into(),
            mode: MODE_GLOB.into(),
            effect: EFFECT_INCLUDE.into(),
            enabled: true,
            max_members: DEFAULT_MAX_MEMBERS,
            all_kinds: false,
            resolved: vec![],
            excluded: vec![],
        }
    }

    fn candidate(id: &str) -> Candidate {
        let (bare, _) = id
            .split_once('/')
            .map_or((id, ""), |(_, model)| (model, ""));
        Candidate {
            id: id.into(),
            bare: bare.into(),
            alt_id: String::new(),
            kind: KIND_LLM.into(),
            addable: true,
            live: true,
        }
    }

    #[test]
    fn glob_matches_anchored_case_insensitive_and_negated_segments() {
        assert!(match_glob("deep*chat", "DeepSeek/chat"));
        assert!(!match_glob("deep*chat", "chat-deepseek"));
        assert!(match_glob("* !deepseek*", "openai/gpt-4o"));
        assert!(!match_glob("* !deepseek*", "deepseek/chat"));
        assert!(match_glob("*!deepseek*", "openai/gpt-4o"));
        assert!(!match_glob("*!deepseek*", "deepseek/chat"));
        assert!(match_glob("ds/*!preview*", "ds/chat"));
        assert!(!match_glob("ds/*!preview*", "ds/chat-preview"));
        assert!(!match_glob("*!*", "anything"));
    }

    #[test]
    fn reconcile_preserves_manual_order_and_remembers_removals() {
        let candidates = vec![candidate("z/model"), candidate("a/model")];
        let mut include = rule("*");
        include.resolved = vec!["z/model".into()];
        let (models, next, dirty) =
            reconcile(&["z/model".into()], &[include], &candidates).unwrap();
        assert!(dirty);
        assert_eq!(models, ["z/model", "a/model"]);
        let (again, rules, dirty_again) = reconcile(&models, &next, &candidates).unwrap();
        assert_eq!(again, models);
        assert!(!dirty_again);
        assert_eq!(rules[0].resolved, ["a/model", "z/model"]);
    }

    #[test]
    fn excludes_win_and_caps_keep_existing_members() {
        let candidates = vec![
            candidate("a/model"),
            candidate("b/model"),
            candidate("c/model"),
        ];
        let mut exclude = rule("b/*");
        exclude.effect = EFFECT_EXCLUDE.into();
        let mut include = rule("*");
        include.max_members = 2;
        include.resolved = vec!["c/model".into()];
        let (models, _, _) =
            reconcile(&["c/model".into()], &[exclude, include], &candidates).unwrap();
        assert_eq!(models, ["c/model", "a/model"]);
    }

    #[test]
    fn parse_double_encoded_rules_and_defaults() {
        let encoded = serde_json::to_string(r#"[{"pattern":"openai/*"}]"#).unwrap();
        let parsed = parse_rules(&encoded).unwrap();
        assert_eq!(parsed[0].id, "r1");
        assert!(parsed[0].enabled);
        assert_eq!(parsed[0].max_members, DEFAULT_MAX_MEMBERS);
    }
}
