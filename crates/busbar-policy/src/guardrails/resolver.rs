use super::engine::Engine;
use super::types::{Action, CustomPattern, Target};
use parking_lot::Mutex;
use serde::Deserialize;
use std::collections::HashMap;
use std::fmt;

/// The subset of a stored policy the resolver needs; keeps this crate
/// independent of the repository layer and lets tests use fakes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyRow {
    pub config: String,
}

/// One link of the scope chain: `(scope, scope_id)`.
pub type ScopeKey = (String, String);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyStoreError(pub String);

impl fmt::Display for PolicyStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PolicyStoreError {}

/// Why a policy could not be resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolveError {
    /// A caller asked for a policy with no store to read one from: an error
    /// rather than a panic so a missing dependency fails a request, not the gateway.
    NoPolicyStore,
    Store(PolicyStoreError),
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoPolicyStore => f.write_str("no guardrail policy store is configured"),
            Self::Store(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for ResolveError {}

/// The repository capability the resolver needs.
pub trait PolicyStore: Send + Sync {
    fn list_guardrail_policies(
        &self,
        scope: &str,
        scope_id: &str,
    ) -> Result<Vec<PolicyRow>, PolicyStoreError>;

    /// Optional bulk read of every enabled policy, grouped by scope. Resolving
    /// one target otherwise pays one round-trip per link of the chain. `None`
    /// means the store cannot answer in bulk and is resolved a scope at a time.
    fn list_all_guardrail_policies(
        &self,
    ) -> Option<Result<HashMap<ScopeKey, Vec<PolicyRow>>, PolicyStoreError>> {
        None
    }
}

/// JSON shape stored in `guardrail_policies.config`.
#[derive(Debug, Deserialize)]
struct PolicyConfig {
    #[serde(default)]
    detectors: Vec<String>,
    #[serde(default)]
    action: String,
    #[serde(default, rename = "customPatterns")]
    custom_patterns: Vec<CustomPattern>,
}

fn scope_chain(t: &Target) -> Vec<ScopeKey> {
    let mut chain = vec![("global".to_owned(), String::new())];
    if !t.provider.is_empty() {
        chain.push(("provider".to_owned(), t.provider.clone()));
    }
    if !t.model.is_empty() {
        chain.push(("model".to_owned(), t.model.clone()));
    }
    if !t.api_key_id.is_empty() {
        chain.push(("apikey".to_owned(), t.api_key_id.clone()));
    }
    chain
}

fn parse_policy_config(raw: &str) -> Option<PolicyConfig> {
    if raw.trim().is_empty() {
        return None;
    }
    // Betas up to 8 stored a policy from the dashboard as a JSON string holding the JSON.
    let inner = serde_json::from_str::<String>(raw);
    serde_json::from_str(inner.as_deref().unwrap_or(raw)).ok()
}

/// The engine that applies to this target, or `None` when no policy enables
/// anything. Last wins down the chain (global, provider, model, apikey): a more
/// specific policy replaces a broader one outright rather than merging into it.
pub fn resolve(
    store: Option<&dyn PolicyStore>,
    t: &Target,
) -> Result<Option<Engine>, ResolveError> {
    let store = store.ok_or(ResolveError::NoPolicyStore)?;
    let bulk = match store.list_all_guardrail_policies() {
        Some(r) => Some(r.map_err(ResolveError::Store)?),
        None => None,
    };
    let mut resolved: Option<PolicyConfig> = None;
    for key in scope_chain(t) {
        let policies = match &bulk {
            Some(all) => all.get(&key).cloned().unwrap_or_default(),
            None => store
                .list_guardrail_policies(&key.0, &key.1)
                .map_err(ResolveError::Store)?,
        };
        for p in policies {
            // A malformed row must not take the gateway's traffic down with it;
            // skip it and keep the last good resolution.
            let Some(cfg) = parse_policy_config(&p.config) else {
                continue;
            };
            if cfg.detectors.is_empty() && cfg.custom_patterns.is_empty() {
                continue;
            }
            resolved = Some(cfg);
        }
    }
    Ok(resolved.map(|cfg| {
        let names: Vec<&str> = cfg.detectors.iter().map(String::as_str).collect();
        Engine::with_custom(
            &names,
            Action::from_policy(&cfg.action),
            &cfg.custom_patterns,
        )
    }))
}

/// Resolved engines per target for one request. The outbound tap resolves once
/// per failover attempt and the target does not change between attempts, so one
/// entry per distinct target collapses those to one resolution. A fresh request
/// gets a fresh memo, so a policy written between requests is never served stale.
#[derive(Debug, Default)]
pub struct ResolveMemo {
    m: Mutex<HashMap<Target, Result<Option<Engine>, ResolveError>>>,
}

impl ResolveMemo {
    pub fn new() -> Self {
        Self::default()
    }
}

/// [`resolve`] with a per-request memo, including a `None` engine: an install
/// with no policies must not re-query on every failover attempt. Without a memo
/// it behaves exactly like [`resolve`].
pub fn resolve_for_request(
    memo: Option<&ResolveMemo>,
    store: Option<&dyn PolicyStore>,
    t: &Target,
) -> Result<Option<Engine>, ResolveError> {
    let Some(memo) = memo else {
        return resolve(store, t);
    };
    if let Some(hit) = memo.m.lock().get(t) {
        return hit.clone();
    }
    let res = resolve(store, t);
    memo.m.lock().insert(t.clone(), res.clone());
    res
}
