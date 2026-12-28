use crate::ApiState;
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use busbar_chat::combo::smart::{self, Candidate, Rule};
use busbar_db::repo::ComboRule;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/combos/auto-free", post(auto_free))
        .route("/api/combos/auto-family", post(auto_family))
        .route("/api/combos/reconcile", post(reconcile))
        .route("/api/combos/{id}/smart/preview", post(smart_preview))
        .route("/api/combos/{id}/smart/load", post(smart_load))
}

fn error(status: StatusCode, message: impl Into<String>) -> Response {
    crate::media::error_json::json_error(status, message)
}

async fn auto_free(State(state): State<ApiState>) -> Response {
    let active = match state.repo.provider_active_status() {
        Ok(v) => v,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let mut models = BTreeSet::new();
    for (provider, connected) in active {
        if !connected {
            continue;
        }
        if let Some(ids) = busbar_providers::models::provider_models_for(&provider) {
            let alias = busbar_providers::registry::provider_alias(&provider);
            for id in ids {
                if busbar_providers::models::is_free_tier_model(id)
                    && busbar_providers::models::provider_model_kind(&provider, id).is_none()
                    && !id.to_ascii_lowercase().contains("embedding")
                {
                    models.insert(format!("{alias}/{id}"));
                }
            }
        }
    }
    if models.is_empty() {
        return error(
            StatusCode::CONFLICT,
            "no free-tier models found among providers with connections",
        );
    }
    let models = Vec::from_iter(models);
    let encoded = match serde_json::to_string(&models) {
        Ok(v) => v,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    match state.repo.save_combo(
        "auto-free-tier",
        "Auto Free Tier",
        Some("auto-free"),
        &encoded,
        "",
    ) {
        Ok(()) => (
            StatusCode::OK,
            Json(json!({"status":"ok","id":"auto-free-tier","models":models})),
        )
            .into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn auto_family(State(state): State<ApiState>) -> Response {
    match super::combos_family::auto_family(state).await {
        Ok(created) => (
            StatusCode::OK,
            Json(json!({"status":"ok","count":created.len(),"created":created})),
        )
            .into_response(),
        Err(error_) => error(StatusCode::INTERNAL_SERVER_ERROR, error_.to_string()),
    }
}
/// Go `writeSmartRuleError`.
pub(super) fn rule_error(code: &str, detail: impl Into<String>) -> Response {
    let detail = detail.into();
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"error":detail,"code":code,"details":detail})),
    )
        .into_response()
}

/// Go `decodeComboRules`: `Ok(None)` when the field is absent or null, so an
/// update leaves the stored list alone; otherwise the validated, encoded list.
pub(super) fn decode_combo_rules(value: Option<&Value>) -> Result<Option<String>, Response> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let rules =
        smart::decode_rules(value).map_err(|e| rule_error("INVALID_RULE", e.to_string()))?;
    smart::validate_all(&rules).map_err(|e| rule_error(e.code, e.message))?;
    smart::encode_rules(&rules)
        .map(Some)
        .map_err(|e| rule_error("INVALID_RULE", e.to_string()))
}

/// The busbar-db rule row and the smart rule share one JSON shape.
fn convert<A: serde::Serialize, B: serde::de::DeserializeOwned>(
    rules: &[A],
) -> Result<Vec<B>, busbar_db::Error> {
    Ok(serde_json::from_value(serde_json::to_value(rules)?)?)
}

fn plain_members(raw: &str) -> Result<Vec<String>, serde_json::Error> {
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    serde_json::from_str(raw)
}

fn string_diff(before: &[String], after: &[String]) -> (Vec<String>, Vec<String>) {
    let mut added = after
        .iter()
        .filter(|id| !before.contains(id))
        .cloned()
        .collect::<Vec<_>>();
    let mut removed = before
        .iter()
        .filter(|id| !after.contains(id))
        .cloned()
        .collect::<Vec<_>>();
    added.sort();
    removed.sort();
    (added, removed)
}

pub(super) fn disabled_models(state: &ApiState) -> Result<HashMap<String, HashSet<String>>, busbar_db::Error> {
    Ok(state
        .repo
        .get_kv_scope("disabledModels")?
        .into_iter()
        .map(|(alias, raw)| {
            let set = match serde_json::from_str::<Vec<String>>(&raw) {
                Ok(list) => list.into_iter().collect(),
                // Some rows store a bare scalar; treat as a single entry.
                Err(_) => HashSet::from([raw]),
            };
            (alias, set)
        })
        .collect())
}

/// Go `smartComboCandidates`: the model set the rules may consider.
fn smart_candidates(state: &ApiState) -> Result<Vec<Candidate>, busbar_db::Error> {
    let active = state
        .repo
        .get_provider_connections("", true)?
        .into_iter()
        .map(|c| c.provider)
        .collect::<BTreeSet<_>>();
    let disabled = disabled_models(state)?;
    let node_prefixes = state.repo.get_provider_node_prefix_map()?;
    let mut prefix_to_node = HashMap::new();
    let mut node_to_prefix = HashMap::new();
    let mut known_alias = HashSet::new();
    for (node, prefix) in &node_prefixes {
        if prefix.is_empty() {
            continue;
        }
        prefix_to_node.insert(prefix.as_str(), node.as_str());
        node_to_prefix.insert(node.as_str(), prefix.as_str());
        known_alias.insert(prefix.as_str());
    }
    for (provider, _) in busbar_providers::registry::iter() {
        known_alias.insert(provider);
        known_alias.insert(busbar_providers::registry::provider_alias(provider));
    }

    let mut out = Vec::with_capacity(256);
    for provider in &active {
        let alias = busbar_providers::registry::provider_alias(provider);
        let off = disabled.get(alias);
        for model in busbar_providers::models::provider_models_for(provider).unwrap_or_default() {
            let live = !off.is_some_and(|set| set.contains(model));
            let kind = busbar_providers::models::provider_model_kind(provider, model)
                .unwrap_or(if model.to_ascii_lowercase().contains("embedding") {
                    "embedding"
                } else {
                    smart::KIND_LLM
                });
            out.push(Candidate {
                id: format!("{alias}/{model}"),
                bare: model.clone(),
                alt_id: format!("{provider}/{model}"),
                kind: kind.into(),
                addable: live,
                live,
            });
        }
    }

    for (key, raw) in state.repo.get_kv_scope("customModels")? {
        let parts = key.split('|').collect::<Vec<_>>();
        let (mut alias, mut model, mtype) = match parts.as_slice() {
            [alias, model, mtype] => ((*alias).to_owned(), (*model).to_owned(), *mtype),
            [alias, model] => ((*alias).to_owned(), (*model).to_owned(), "llm"),
            _ => (String::new(), key.clone(), "llm"),
        };
        if model.is_empty() {
            continue;
        }
        if let Ok(entry) = serde_json::from_str::<Value>(&raw) {
            if let Some(id) = entry["id"].as_str().filter(|id| !id.is_empty()) {
                model = id.to_owned();
            }
            if let Some(a) = entry["providerAlias"].as_str().filter(|a| !a.is_empty()) {
                alias = a.to_owned();
            }
        }
        if alias.is_empty() {
            continue;
        }
        // A node's rows are keyed by its id; the addressable spelling is its prefix.
        let node_id = alias.clone();
        if let Some(prefix) = node_to_prefix.get(alias.as_str()) {
            alias = (*prefix).to_owned();
        } else if !known_alias.contains(alias.as_str()) {
            // The node was deleted and its rows were left behind: not routable.
            continue;
        }
        let off = |scope: &str| disabled.get(scope).is_some_and(|set| set.contains(&model));
        let live = !off(&alias) && !off(&node_id);
        let reachable = if let Some(node) = prefix_to_node.get(alias.as_str()) {
            active.contains(*node)
        } else {
            let canonical = busbar_providers::registry::resolve_alias(&alias);
            active.contains(canonical)
        };
        let kind = match mtype.trim().to_ascii_lowercase().as_str() {
            "" | "llm" | "chat" => smart::KIND_LLM.to_owned(),
            other => other.to_owned(),
        };
        out.push(Candidate {
            id: format!("{alias}/{model}"),
            bare: model.clone(),
            alt_id: if node_id != alias {
                format!("{node_id}/{model}")
            } else {
                String::new()
            },
            kind,
            addable: live && reachable,
            live,
        });
    }
    Ok(out)
}

#[derive(Default)]
pub(super) struct ReconcileSummary {
    pub reconciled: usize,
    pub added: Vec<String>,
    pub removed: Vec<String>,
}

/// Go `reconcileSmartCombos`: applies the rules of every combo that has any
/// (or only `only`), against one shared candidate snapshot.
pub(super) fn reconcile_all(state: &ApiState, only: &str) -> Result<ReconcileSummary, String> {
    let mut summary = ReconcileSummary::default();
    let ids = state.repo.combo_ids_with_rules().map_err(|e| e.to_string())?;
    if ids.is_empty() || (!only.is_empty() && !ids.iter().any(|id| id == only)) {
        return Ok(summary);
    }
    let candidates = smart_candidates(state).map_err(|e| e.to_string())?;
    for id in ids.iter().filter(|id| only.is_empty() || *id == only) {
        let mut diff = None;
        let changed = state
            .repo
            .reconcile_combo(id, |members, rules| {
                let smart_rules = convert::<ComboRule, Rule>(rules)?;
                let (next, next_rules, dirty) = smart::reconcile(members, &smart_rules, &candidates)
                    .map_err(|e| busbar_db::Error::BadRequest(e.to_string()))?;
                if dirty {
                    diff = Some(string_diff(members, &next));
                }
                Ok((next, convert::<Rule, ComboRule>(&next_rules)?, dirty))
            })
            .map_err(|e| format!("combo {id}: {e}"))?;
        if let Some((added, removed)) = diff {
            summary.added.extend(added);
            summary.removed.extend(removed);
        }
        if changed {
            summary.reconciled += 1;
        }
    }
    Ok(summary)
}

/// Go `reconcileSmartCombosBestEffort`: runs after a model write that has
/// already succeeded, so a failure is logged and never reaches the caller.
pub(crate) fn reconcile_best_effort(state: &ApiState, reason: &str) {
    super::default_combos::refresh_best_effort(state);
    match reconcile_all(state, "") {
        Err(error) => tracing::warn!(%error, reason, "smart-combo reconcile failed"),
        Ok(summary) if summary.reconciled > 0 => tracing::info!(
            reason,
            combos = summary.reconciled,
            added = summary.added.len(),
            removed = summary.removed.len(),
            "smart-combo membership updated"
        ),
        Ok(_) => {}
    }
}

/// What smart preview and load share: the combo, the rule list being edited
/// (the body's `matchRules`, else the stored one) and the plan it yields.
struct SmartPlan {
    combo: busbar_db::repo::Combo,
    rules: Vec<Rule>,
    candidates: usize,
    plan: smart::PreviewResult,
}

async fn smart_plan(
    state: &ApiState,
    id: &str,
    request: axum::extract::Request,
) -> Result<SmartPlan, Response> {
    let internal = |e: String| error(StatusCode::INTERNAL_SERVER_ERROR, e);
    let combo = match state.repo.get_combo_by_id(id) {
        Ok(Some(v)) => v,
        Ok(None) => return Err(error(StatusCode::NOT_FOUND, "combo not found")),
        Err(e) => return Err(internal(e.to_string())),
    };
    let bytes = to_bytes(request.into_body(), 128 * 1024)
        .await
        .map_err(|_| error(StatusCode::BAD_REQUEST, "failed to read body"))?;
    let body = if bytes.iter().all(u8::is_ascii_whitespace) {
        serde_json::Map::new()
    } else {
        serde_json::from_slice(&bytes)
            .map_err(|_| error(StatusCode::BAD_REQUEST, "failed to read body"))?
    };
    let rules = match body.get("matchRules") {
        Some(value) => smart::decode_rules(value),
        None => smart::parse_rules(&combo.match_rules),
    }
    .map_err(|e| rule_error("INVALID_RULE", e.to_string()))?;
    smart::validate_all(&rules).map_err(|e| rule_error(e.code, e.message))?;
    let members = plain_members(&combo.models).map_err(|e| internal(e.to_string()))?;
    let candidates = smart_candidates(state).map_err(|e| internal(e.to_string()))?;
    let plan = smart::preview(&members, &rules, &candidates)
        .map_err(|e| rule_error("INVALID_RULE", e.to_string()))?;
    Ok(SmartPlan {
        combo,
        rules,
        candidates: candidates.len(),
        plan,
    })
}

async fn smart_preview(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    request: axum::extract::Request,
) -> Response {
    let SmartPlan {
        combo,
        candidates,
        plan,
        ..
    } = match smart_plan(&state, &id, request).await {
        Ok(v) => v,
        Err(response) => return response,
    };
    let rules = plan
        .rules
        .iter()
        .map(|r| json!({"id":r.id,"matched":r.matched,"applied":r.applied,"capped":r.capped}))
        .collect::<Vec<_>>();
    (
        StatusCode::OK,
        Json(json!({
            "combo":combo.name,"candidates":candidates,"models":plan.models,
            "added":plan.added,"removed":plan.removed,"rules":rules,
        })),
    )
        .into_response()
}

async fn smart_load(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    request: axum::extract::Request,
) -> Response {
    let SmartPlan {
        combo, rules, plan, ..
    } = match smart_plan(&state, &id, request).await {
        Ok(v) => v,
        Err(response) => return response,
    };
    let unchanged = |models: &[String]| {
        (
            StatusCode::OK,
            Json(json!({"combo":combo.name,"added":[],"removed":[],"models":models,"changed":false})),
        )
            .into_response()
    };
    // Nothing to do is not an error: the rules already describe the membership.
    if plan.added.is_empty() && plan.removed.is_empty() {
        return unchanged(&plan.models);
    }
    // Membership and rule snapshots land in one transaction, like the automatic half.
    let written = state.repo.reconcile_combo(&id, |_, _| {
        Ok((plan.models.clone(), convert::<Rule, ComboRule>(&rules)?, true))
    });
    match written {
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        // The row vanished between the read and the write.
        Ok(false) => unchanged(&plan.models),
        Ok(true) => (
            StatusCode::OK,
            Json(json!({
                "combo":combo.name,"added":plan.added,"removed":plan.removed,
                "models":plan.models,"changed":true,
            })),
        )
            .into_response(),
    }
}

async fn reconcile(
    State(state): State<ApiState>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let only = query.get("id").map_or("", |id| id.trim());
    match reconcile_all(&state, only) {
        Ok(s) => (
            StatusCode::OK,
            Json(json!({"status":"ok","reconciled":s.reconciled,"added":s.added,"removed":s.removed})),
        )
            .into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}
