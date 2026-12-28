//! Request-path budget gates (Go `tag_budget.go`, `model_budget.go`, `session_budget.go`,
//! `budget_reservation.go`): tag and per-session ceilings before any dispatch, the model ceiling
//! after resolution, and an in-flight hold of the request's estimated cost against every armed
//! dimension. The per-key ceiling itself is the `busbar-auth` rate-limit layer's; the hold re-reads it
//! for the room it leaves.

use std::pin::Pin;
use std::task::{Context, Poll};

use axum::body::Body;
use axum::response::Response;
use chrono::Local;
use futures::Stream;
use busbar_auth::middleware::ratelimit::{
    estimate_prompt_tokens_from_map, limits_for, reject_budget_exhausted,
    reject_model_budget_exhausted, reject_session_budget_exhausted, reject_session_id_required,
    reject_session_iterations_exhausted, reject_tag_budget_exhausted,
};
use busbar_db::repo::{ApiKey, Repo};
use busbar_policy::budget::{self, Limits, Spend, session};
use busbar_policy::policy::{Plan, PlanSource};
use serde_json::Value;

use crate::{ChatState, ModelTarget};

/// The authenticated caller's fields the gates read.
#[derive(Clone, Debug)]
pub(crate) struct Caller {
    key: ApiKey,
    max_budget_per_session: i64,
    max_iterations: i64,
    require_session_id: bool,
    default_tag: String,
}

impl Caller {
    /// `None` for an unauthenticated request or one without a raw key: every gate is inert.
    pub(crate) fn new(key: &ApiKey) -> Option<Self> {
        if key.key.is_empty() {
            return None;
        }
        let int = |name: &str| key.extra.get(name).and_then(Value::as_i64).unwrap_or(0);
        Some(Self {
            key: key.clone(),
            max_budget_per_session: int("maxBudgetPerSession"),
            max_iterations: int("maxIterations"),
            require_session_id: key.extra.get("requireSessionID").is_some_and(|value| {
                value
                    .as_bool()
                    .unwrap_or_else(|| value.as_i64().unwrap_or(0) != 0)
            }),
            default_tag: key
                .extra
                .get("defaultTag")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        })
    }

    fn raw(&self) -> &str {
        &self.key.key
    }

    /// A served turn's settled cost lands on the session counter the gate reads.
    pub(crate) fn charges_session(&self) -> bool {
        self.max_budget_per_session > 0
    }
}

/// The tag set one request is measured and booked under: `metadata.tags` plus the key's default
/// tag, one normalized set.
pub(crate) fn effective_tags(body: &Value, caller: Option<&Caller>) -> Vec<String> {
    let mut raw = crate::routing_tags::normalize_routing_tags(body.pointer("/metadata/tags"))
        .into_iter()
        .map(Value::String)
        .collect::<Vec<_>>();
    if let Some(caller) = caller.filter(|caller| !caller.default_tag.is_empty()) {
        raw.push(Value::String(caller.default_tag.clone()));
    }
    crate::routing_tags::normalize_routing_tags(Some(&Value::Array(raw)))
}

struct Ledger<'a>(&'a Repo);

impl budget::Reader for Ledger<'_> {
    fn spend_for_key_since(&self, raw_key: &str, since: &str) -> Result<Spend, String> {
        self.0
            .spend_for_key_since(raw_key, since)
            .map_err(|error| error.to_string())
    }
}

impl budget::TagReader for Ledger<'_> {
    fn spend_for_key_tag_since(
        &self,
        raw_key: &str,
        tag: &str,
        since: &str,
    ) -> Result<Spend, String> {
        self.0
            .spend_for_key_tag_since(raw_key, tag, since)
            .map_err(|error| error.to_string())
    }
}

impl budget::ModelReader for Ledger<'_> {
    fn spend_for_model_since(
        &self,
        raw_key: &str,
        models: &[String],
        since: &str,
    ) -> Result<Spend, String> {
        self.0
            .spend_for_model_since(raw_key, models, since)
            .map_err(|error| error.to_string())
    }
}

struct Plans<'a>(&'a Repo);

impl PlanSource for Plans<'_> {
    fn get_plan(&self, id: &str) -> Option<Plan> {
        let plan = self.0.get_plan(id).ok().flatten()?;
        Some(Plan {
            id: plan.id,
            rpm: plan.rpm_limit as i32,
            tpm: plan.tpm_limit as i32,
            rph: plan.rph_limit as i32,
            rpd: plan.rpd_limit as i32,
            concurrency: plan.concurrency_limit as i32,
            limit_micros: plan.limit_micros,
            limit_tokens: plan.limit_tokens,
            period: plan.period,
            alert_pct: plan.alert_pct as i32,
            hard_cutoff: plan.hard_cutoff != 0,
            allowed_models: plan.allowed_models,
        })
    }
}

fn tag_limits(config: &busbar_db::settings::TagBudgetConfig) -> Limits {
    Limits {
        limit_micros: config.limit_micros,
        period: config.period.clone(),
        hard_cutoff: true,
        ..Limits::default()
    }
}

/// Tag and per-session ceilings, run before any cache answer or dispatch. A refused request never
/// reaches an upstream; `Some` is the refusal to send.
pub(crate) fn enforce_tags_and_session_with_memo(
    state: &ChatState,
    caller: Option<&Caller>,
    tags: &[String],
    session_id: &str,
    memo: Option<&busbar_db::repo::RequestMemo>,
) -> Option<Response> {
    let caller = caller?;
    if !tags.is_empty()
        && let Some(settings) = request_settings(state, memo)
        && !settings.tag_budgets.is_empty()
    {
        for tag in tags {
            let Some(config) = settings.tag_budgets.get(tag).filter(|c| c.limit_micros > 0) else {
                continue;
            };
            let decision = budget::check_tag(
                Some(&Ledger(&state.repo)),
                caller.raw(),
                tag,
                tag_limits(config),
                Local::now(),
            );
            if decision.refuse {
                return Some(reject_tag_budget_exhausted(&decision, tag));
            }
        }
    }
    if caller.max_budget_per_session <= 0 && caller.max_iterations <= 0 && !caller.require_session_id
    {
        return None;
    }
    if caller.require_session_id && session_id.is_empty() {
        return Some(reject_session_id_required());
    }
    if session_id.is_empty() {
        return None;
    }
    if caller.max_budget_per_session > 0 {
        let used = session::session_usage_for(caller.raw(), session_id);
        let held = budget::held_micros(&session::session_dim(caller.raw(), session_id));
        if used.micros + held >= caller.max_budget_per_session {
            return Some(reject_session_budget_exhausted(
                session_id,
                used.micros,
                caller.max_budget_per_session,
            ));
        }
    }
    if caller.max_iterations > 0
        && !session::admit_session_iteration(caller.raw(), session_id, caller.max_iterations)
    {
        let used = session::session_usage_for(caller.raw(), session_id).iterations;
        return Some(reject_session_iterations_exhausted(
            session_id,
            used as i64,
            caller.max_iterations,
        ));
    }
    None
}

fn request_settings(
    state: &ChatState,
    memo: Option<&busbar_db::repo::RequestMemo>,
) -> Option<std::sync::Arc<busbar_db::settings::SettingsData>> {
    match memo {
        Some(memo) => state.repo.settings_for_request(memo),
        None => state.settings().ok().map(std::sync::Arc::new),
    }
}

/// The ledger spellings one resolved model is known by: the bare id and the provider-prefixed one.
fn ledger_spellings(target: &ModelTarget) -> Vec<String> {
    if target.model.is_empty() {
        return Vec::new();
    }
    let mut models = vec![target.model.clone()];
    if !target.provider.is_empty() {
        models.push(format!("{}/{}", target.provider, target.model));
    }
    models
}

/// The one entry that binds a request: an exact (case-insensitive) match on any spelling outranks
/// a glob.
fn model_budget_entry<'a>(
    entries: &'a std::collections::BTreeMap<String, busbar_db::settings::TagBudgetConfig>,
    requested: &str,
    target: &ModelTarget,
) -> Option<&'a busbar_db::settings::TagBudgetConfig> {
    let mut candidates = vec![requested.to_owned()];
    candidates.extend(ledger_spellings(target));
    candidates.retain(|candidate| !candidate.is_empty());
    let exact = entries.iter().find(|(pattern, _)| {
        !pattern.contains('*')
            && candidates
                .iter()
                .any(|candidate| pattern.eq_ignore_ascii_case(candidate))
    });
    exact
        .or_else(|| {
            entries.iter().find(|(pattern, _)| {
                candidates
                    .iter()
                    .any(|candidate| crate::combo::smart::match_glob(pattern, candidate))
            })
        })
        .map(|(_, config)| config)
}

/// Model ceiling, run after resolution. A combo is left alone: its member is chosen per attempt.
pub(crate) fn enforce_model_budget_with_memo(
    state: &ChatState,
    caller: Option<&Caller>,
    requested: &str,
    target: &ModelTarget,
    memo: Option<&busbar_db::repo::RequestMemo>,
) -> Option<Response> {
    let caller = caller?;
    let spellings = ledger_spellings(target);
    if spellings.is_empty() || !target.combo_models.is_empty() {
        return None;
    }
    let settings = request_settings(state, memo)?;
    let config = model_budget_entry(&settings.model_budgets, requested, target)
        .filter(|config| config.limit_micros > 0)?;
    let decision = budget::check_model(
        Some(&Ledger(&state.repo)),
        caller.raw(),
        &spellings,
        tag_limits(config),
        Local::now(),
    );
    decision
        .refuse
        .then(|| reject_model_budget_exhausted(&decision, &target.model))
}

/// An in-flight hold on the budget dimensions a request is measured under; released when dropped
/// (settling is idempotent).
#[derive(Debug)]
pub(crate) struct BudgetHold(i64);

impl Drop for BudgetHold {
    fn drop(&mut self) {
        budget::reservation::settle(self.0);
    }
}

struct Dimension {
    name: String,
    limit_micros: i64,
    spend: Spend,
    hard: bool,
    refuse: Box<dyn Fn() -> Response + Send>,
}

/// What a request asks to reserve budget for.
pub(crate) struct Reservation<'a> {
    pub body: &'a Value,
    pub requested: &'a str,
    pub target: &'a ModelTarget,
    pub tags: &'a [String],
    pub session_id: &'a str,
}

/// Holds the request's estimated cost against every armed dimension before dispatch, so a
/// concurrent request's check sees it before the ledger settles it. `Err` is the refusal.
pub(crate) fn reserve_with_memo(
    state: &ChatState,
    caller: Option<&Caller>,
    request: Reservation<'_>,
    memo: Option<&busbar_db::repo::RequestMemo>,
) -> Result<Option<BudgetHold>, Response> {
    let Reservation { body, requested, target, tags, session_id } = request;
    let Some(caller) = caller else {
        return Ok(None);
    };
    if !target.combo_models.is_empty() {
        return Ok(None);
    }
    let settings = request_settings(state, memo);
    if settings
        .as_ref()
        .is_some_and(|settings| settings.budget_reservation_disabled)
    {
        return Ok(None);
    }
    let ledger = Ledger(&state.repo);
    let now = Local::now();
    let mut dims: Vec<Dimension> = Vec::new();

    let key_limits = limits_for(&caller.key, None, Some(&Plans(&state.repo))).budget;
    if key_limits.limit_micros > 0 {
        let decision = budget::check(Some(&ledger), caller.raw(), key_limits.clone(), now);
        if decision.refuse {
            return Err(reject_budget_exhausted(&decision));
        }
        let hard = key_limits.hard_cutoff;
        dims.push(Dimension {
            name: budget::key_dim(caller.raw()),
            limit_micros: key_limits.limit_micros,
            spend: decision.spend,
            hard,
            refuse: Box::new(move || reject_budget_exhausted(&decision)),
        });
    }

    if let Some(settings) = &settings {
        for tag in tags {
            let Some(config) = settings.tag_budgets.get(tag).filter(|c| c.limit_micros > 0) else {
                continue;
            };
            let limits = tag_limits(config);
            let decision = budget::check_tag(Some(&ledger), caller.raw(), tag, limits, now);
            if decision.refuse {
                return Err(reject_tag_budget_exhausted(&decision, tag));
            }
            let tag = tag.clone();
            dims.push(Dimension {
                name: budget::tag_dim(caller.raw(), &tag),
                limit_micros: config.limit_micros,
                spend: decision.spend,
                hard: true,
                refuse: Box::new(move || reject_tag_budget_exhausted(&decision, &tag)),
            });
        }
        if let Some(config) = model_budget_entry(&settings.model_budgets, requested, target)
            .filter(|config| config.limit_micros > 0)
        {
            let spellings = ledger_spellings(target);
            let decision =
                budget::check_model(Some(&ledger), caller.raw(), &spellings, tag_limits(config), now);
            if decision.refuse {
                return Err(reject_model_budget_exhausted(&decision, &target.model));
            }
            let model = target.model.clone();
            dims.push(Dimension {
                name: budget::model_dim(caller.raw(), &spellings),
                limit_micros: config.limit_micros,
                spend: decision.spend,
                hard: true,
                refuse: Box::new(move || reject_model_budget_exhausted(&decision, &model)),
            });
        }
    }

    if caller.max_budget_per_session > 0 && !session_id.is_empty() {
        let limit = caller.max_budget_per_session;
        let used = session::session_usage_for(caller.raw(), session_id).micros;
        let name = session::session_dim(caller.raw(), session_id);
        let refuse_session = {
            let session_id = session_id.to_owned();
            move || reject_session_budget_exhausted(&session_id, used, limit)
        };
        if used + budget::held_micros(&name) >= limit {
            return Err(refuse_session());
        }
        dims.push(Dimension {
            name,
            limit_micros: limit,
            spend: Spend {
                micros: used,
                tokens: 0,
            },
            hard: true,
            refuse: Box::new(refuse_session),
        });
    }

    if dims.is_empty() {
        return Ok(None);
    }

    // Prompt tokens on the limiter's ruler; output only when the client states a cap, bounded by
    // the model's output window, so a capless request does not hold a whole window.
    let prompt_tokens = body
        .as_object()
        .map_or(0, estimate_prompt_tokens_from_map);
    let mut out_tokens = body
        .get("max_tokens")
        .and_then(Value::as_f64)
        .filter(|tokens| *tokens > 0.0)
        .map_or(0, |tokens| tokens as i64);
    let (_, max_output) =
        crate::context_limit::model_context_limits(&target.provider, &target.model);
    if max_output > 0 && out_tokens > max_output as i64 {
        out_tokens = max_output as i64;
    }
    if prompt_tokens <= 0 && out_tokens <= 0 {
        return Ok(None);
    }
    let Some((_, total)) = busbar_policy::pricing::estimate_cost_breakdown(
        &target.provider,
        &target.model,
        &busbar_policy::pricing::TokenCounts {
            prompt_tokens,
            completion_tokens: out_tokens,
            ..busbar_policy::pricing::TokenCounts::default()
        },
    ) else {
        return Ok(None);
    };
    let mut hold = (total * 1_000_000.0).round() as i64;
    if hold <= 0 {
        return Ok(None);
    }

    // Clamp to the room each hard dimension still has; held micros are re-read now, so the room
    // can only come out smaller than exact, and a vanished room refuses.
    for dim in dims.iter().filter(|dim| dim.hard && dim.limit_micros > 0) {
        let room = dim.limit_micros - dim.spend.micros - budget::held_micros(&dim.name);
        if room <= 0 {
            return Err((dim.refuse)());
        }
        hold = hold.min(room);
    }
    let names = dims.into_iter().map(|dim| dim.name).collect::<Vec<_>>();
    Ok(match budget::reserve(&names, hold) {
        0 => None,
        id => Some(BudgetHold(id)),
    })
}

struct HeldStream {
    inner: axum::body::BodyDataStream,
    _hold: BudgetHold,
}

impl Stream for HeldStream {
    type Item = Result<bytes::Bytes, axum::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.inner).poll_next(cx)
    }
}

/// Keeps the hold until the response body ends, errors, or the client drops it: a streamed turn
/// is in flight long after the handler returned.
pub(crate) fn hold_until_body_ends(response: Response, hold: BudgetHold) -> Response {
    let (parts, body) = response.into_parts();
    let stream = HeldStream {
        inner: body.into_data_stream(),
        _hold: hold,
    };
    Response::from_parts(parts, Body::from_stream(stream))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // go: internal/handlers/chat/tag_budget_test.go::TestEffectiveTagBudgetTagsMergesKeyDefault
    #[test]
    fn effective_tag_set_merges_request_and_key_default_once() {
        let key: ApiKey = serde_json::from_value(json!({
            "id":"pool-c10-tag-default-key", "key":"sk-pool-c10-tag-default", "isActive":1,
            "createdAt":"2026-01-01T00:00:00Z", "defaultTag":" Team-A "
        })).expect("API key");
        let caller = Caller::new(&key).expect("authenticated caller");
        let body = json!({"metadata":{"tags":["req-a","team-a"]}});
        assert_eq!(effective_tags(&body, Some(&caller)), ["req-a", "team-a"]);

        let no_default: ApiKey = serde_json::from_value(json!({
            "id":"pool-c10-no-default", "key":"sk-pool-c10-no-default", "isActive":1,
            "createdAt":"2026-01-01T00:00:00Z"
        })).expect("API key");
        let no_default = Caller::new(&no_default).expect("authenticated caller");
        assert_eq!(effective_tags(&json!({"metadata":{"tags":["req-a"]}}), Some(&no_default)), ["req-a"]);
        assert_eq!(effective_tags(&json!({"metadata":{"tags":[]}}), Some(&caller)), ["team-a"]);
        assert!(effective_tags(&json!({"metadata":{"tags":[]}}), Some(&no_default)).is_empty());
    }
}
