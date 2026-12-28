//! API-key model allowlist loading: one fail-closed loader shared by dispatch and listing, with
//! the per-request memo (Go `access.go`, `allowed_models_memo`, `request_resolution.go`).

use std::collections::HashMap;
use std::sync::Arc;

use busbar_db::repo::{MODEL_ACCESS_DENY_ALL, Repo};
use parking_lot::Mutex;

/// Typed policy failure: policy storage could not be read, so the request fails closed (503).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PolicyUnavailable;

impl std::fmt::Display for PolicyUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Policy service temporarily unavailable")
    }
}

impl std::error::Error for PolicyUnavailable {}

/// Why the model-access gate refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AccessError {
    Unavailable(PolicyUnavailable),
    NotAllowed(crate::lanes::access::ModelNotAllowed),
}

/// The key a request was authenticated with: id plus the plan id when the caller knows it
/// (`None` = unknown, fetched with one joined read; `Some("")` = no plan).
#[derive(Clone, Debug, Default)]
pub struct KeyRef {
    pub id: String,
    pub plan_id: Option<String>,
}

/// Union of two allowlists in stable order, dropping duplicates and blanks.
pub fn union_model_patterns(a: &[String], b: &[String]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    a.iter()
        .chain(b)
        .map(|pattern| pattern.trim())
        .filter(|pattern| !pattern.is_empty() && seen.insert(pattern.to_owned()))
        .map(str::to_owned)
        .collect()
}

/// Whether a failed plan read means the database predates the plans table (a key in it cannot
/// be on a plan) rather than a storage failure. The table probe is asked only after a read
/// failure, and a probe that fails too is an outage, not a planless database.
pub fn plan_read_is_planless(table_probe: impl FnOnce() -> busbar_core::Result<bool>) -> bool {
    matches!(table_probe(), Ok(false))
}

fn with_plan_patterns(
    repo: &Repo,
    key_id: &str,
    plan_id: Option<&str>,
    own: Vec<String>,
) -> Result<Vec<String>, PolicyUnavailable> {
    let plan_patterns = match plan_id.map(str::trim) {
        Some("") => return Ok(own),
        Some(plan_id) => match repo.get_plan(plan_id) {
            // A deleted plan grants nothing beyond the key's own rows.
            Ok(None) => return Ok(own),
            Ok(Some(plan)) => plan.allowed_models,
            Err(_) if plan_read_is_planless(|| repo.has_plans_table()) => return Ok(own),
            Err(_) => return Err(PolicyUnavailable),
        },
        None => match repo.get_plans_for_keys(&[key_id.to_owned()]) {
            Ok(mut plans) => plans
                .remove(key_id)
                .map(|plan| plan.allowed_models)
                .unwrap_or_default(),
            Err(_) if plan_read_is_planless(|| repo.has_plans_table()) => return Ok(own),
            Err(_) => return Err(PolicyUnavailable),
        },
    };
    if plan_patterns.is_empty() {
        return Ok(own);
    }
    Ok(union_model_patterns(&own, &plan_patterns))
}

/// The ONE loader a key's allowlist passes through: its own rows unioned with its plan's. Empty
/// means no allowlist (every model allowed); any storage failure fails closed.
pub fn effective_allowed_models(
    repo: &Repo,
    key: &KeyRef,
) -> Result<Vec<String>, PolicyUnavailable> {
    if key.id.is_empty() {
        return Ok(Vec::new());
    }
    let own = repo
        .get_allowed_models(&key.id)
        .map_err(|_| PolicyUnavailable)?;
    with_plan_patterns(repo, &key.id, key.plan_id.as_deref(), own)
}

/// Same loader for callers holding only a key id (the capacity-adapter pool filter): any failure
/// answers the deny-all sentinel instead of an empty list, which would read as no constraint.
pub fn allowed_model_patterns(repo: &Repo, key_id: &str) -> Vec<String> {
    if key_id.is_empty() {
        return Vec::new();
    }
    let key = KeyRef {
        id: key_id.to_owned(),
        plan_id: None,
    };
    effective_allowed_models(repo, &key).unwrap_or_else(|_| vec![MODEL_ACCESS_DENY_ALL.to_owned()])
}

type Entry = Result<Arc<Vec<String>>, PolicyUnavailable>;

/// Per-request allowlist memo: a request that falls back across models asks for the same key's
/// policy once per attempt, and the policy cannot change inside a request. A failed read is
/// memoized too, so a fail-closed read keeps failing for the rest of the request.
#[derive(Clone, Default)]
pub struct RequestAllowedModels(Arc<Mutex<HashMap<String, Entry>>>);

impl RequestAllowedModels {
    pub fn new() -> Self {
        Self::default()
    }

    /// Seat a recorded outcome for `key_id` (used to pin a memoized failure).
    pub fn seat(&self, key_id: &str, entry: Result<Vec<String>, PolicyUnavailable>) {
        self.0.lock().insert(key_id.to_owned(), entry.map(Arc::new));
    }

    pub fn len(&self) -> usize {
        self.0.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.lock().is_empty()
    }
}

/// Per-request memos installed once and shared by every ask in the request. Idempotent
/// installation is `Option::get_or_insert_with` over this struct.
#[derive(Clone, Default)]
pub struct RequestMemos {
    pub allowed_models: Option<RequestAllowedModels>,
}

impl RequestMemos {
    /// A request built by the shared installer gets the allowlist memo; installing twice keeps
    /// the holder already present.
    pub fn install(mut self) -> Self {
        self.allowed_models
            .get_or_insert_with(RequestAllowedModels::new);
        self
    }
}

/// The key's effective patterns, read at most once per request when a memo is installed; with
/// no memo (background callers) every ask reads fresh policy.
pub fn allowed_models_for_request(
    repo: &Repo,
    memos: &RequestMemos,
    key: Option<&KeyRef>,
) -> Result<Arc<Vec<String>>, PolicyUnavailable> {
    let Some(key) = key.filter(|key| !key.id.is_empty()) else {
        return Ok(Arc::new(Vec::new()));
    };
    let Some(holder) = &memos.allowed_models else {
        return effective_allowed_models(repo, key).map(Arc::new);
    };
    if let Some(cached) = holder.0.lock().get(&key.id) {
        return cached.clone();
    }
    let loaded = effective_allowed_models(repo, key).map(Arc::new);
    holder.0.lock().insert(key.id.clone(), loaded.clone());
    loaded
}

/// The dispatch gate: allowed when the key's policy admits any spelling of `model`.
pub fn check_model_access(
    repo: &Repo,
    memos: &RequestMemos,
    key: Option<&KeyRef>,
    model: &str,
    candidates: &[String],
) -> Result<(), AccessError> {
    let patterns =
        allowed_models_for_request(repo, memos, key).map_err(AccessError::Unavailable)?;
    if crate::lanes::access::model_allowed(&patterns, candidates) {
        return Ok(());
    }
    Err(AccessError::NotAllowed(
        crate::lanes::access::ModelNotAllowed {
            model: model.to_owned(),
        },
    ))
}

/// The client response for a refused gate (Go `writeModelAccessError`): 503 `policy_unavailable`
/// when storage failed closed, otherwise the upstream 403 envelope naming the requested model.
pub fn access_error_response(error: &AccessError) -> axum::response::Response {
    use axum::response::IntoResponse;
    match error {
        AccessError::Unavailable(unavailable) => (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            axum::Json(serde_json::json!({"error":{"message":unavailable.to_string(),"type":"api_error","code":"policy_unavailable"}})),
        )
            .into_response(),
        AccessError::NotAllowed(denied) => {
            crate::service::model_access_error(&crate::lanes::access::denial_message(&denied.model))
        }
    }
}
