//! API-key model allowlist policy shared by dispatch and model listing.
/// Typed denial returned when requested model is outside key allowlist.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelNotAllowed {
    pub model: String,
}

impl std::fmt::Display for ModelNotAllowed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "model not permitted for this API key: {}",
            self.model
        )
    }
}

impl std::error::Error for ModelNotAllowed {}

/// Exact client-facing model access denial message.
pub fn denial_message(model: &str) -> String {
    format!("This API key is not allowed to use model \"{model}\"")
}

/// Match model candidates against a key's allow and deny patterns.
/// Empty policy allows all; deny rules override every matching allow.
pub fn model_allowed(patterns: &[String], candidates: &[String]) -> bool {
    let mut allow = Vec::with_capacity(patterns.len());
    let mut deny = Vec::with_capacity(patterns.len());
    for pattern in patterns {
        let pattern = pattern.trim();
        if pattern.is_empty() {
            continue;
        }
        if let Some(term) = busbar_providers::caps::deny_entry(pattern) {
            deny.push(term);
        } else {
            allow.push(pattern);
        }
    }
    if allow.is_empty() && deny.is_empty() {
        return true;
    }
    if deny.iter().any(|term| {
        candidates
            .iter()
            .any(|candidate| busbar_providers::caps::matches_deny_entry(term, candidate))
    }) {
        return false;
    }
    allow.is_empty()
        || allow.iter().any(|pattern| {
            candidates
                .iter()
                .any(|candidate| busbar_providers::caps::match_allow_pattern(pattern, candidate))
        })
}

/// Return both requested and provider-qualified forms for allowlist matching.
pub fn candidates(model: &str, provider: Option<&str>) -> Vec<String> {
    let bare = strip_thinking_suffix(model);
    let mut candidates = vec![bare.to_owned()];
    if let Some(provider) = provider.filter(|provider| !provider.is_empty()) {
        let qualified = format!("{provider}/{bare}");
        if qualified != bare {
            candidates.push(qualified);
        }
    }
    candidates
}

fn strip_thinking_suffix(model: &str) -> &str {
    let trimmed = model.trim_end_matches([' ', '\t']);
    if !trimmed.ends_with(')') {
        return model;
    }
    let Some(open) = trimmed.rfind('(') else {
        return model;
    };
    let inner = &trimmed[open + 1..trimmed.len() - 1];
    if inner.is_empty() || inner.contains(['(', ')']) {
        return model;
    }
    let clean = trimmed[..open].trim_end();
    if clean.is_empty() { model } else { clean }
}
