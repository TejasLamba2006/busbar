use std::collections::{BTreeMap, HashSet};

use axum::{Json, extract::State, http::StatusCode, response::IntoResponse};
use busbar_db::repo::Repo;
use busbar_resilience::modelhealth::{
    ACTION_DISABLED, ACTION_ENABLED, ACTOR_OPERATOR, AuditEntry, Candidate, Failures,
    MAX_AUDIT_ENTRIES, append_audit, clear_scheduler_mark,
};
use serde_json::{Value, json};

use crate::ApiState;

pub(crate) async fn get(State(state): State<ApiState>) -> axum::response::Response {
    let settings = match state.repo.get_settings_raw() {
        Ok(settings) => settings,
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": error.to_string()})),
            )
                .into_response();
        }
    };
    let audit = state
        .repo
        .get_kv_scope("modelHealth.audit")
        .ok()
        .and_then(|rows| rows.get("log").cloned())
        .and_then(|raw| serde_json::from_str::<Vec<AuditEntry>>(&raw).ok())
        .unwrap_or_default();
    let failures = state
        .repo
        .get_kv_scope("modelHealth.failures")
        .unwrap_or_default()
        .into_iter()
        .map(|(key, raw)| {
            let failure = serde_json::from_str::<Failures>(&raw).unwrap_or_default();
            (key, serde_json::to_value(failure).unwrap_or_default())
        })
        .collect::<BTreeMap<_, _>>();
    Json(json!({
        "config": busbar_resilience::modelhealth::merge_config(
            settings.get("modelHealth").unwrap_or(&Value::Null),
            &json!({}),
        )
        .unwrap_or_default(),
        "audit": audit,
        "failures": failures
    }))
    .into_response()
}

pub(crate) async fn save(
    State(state): State<ApiState>,
    body: axum::body::Bytes,
) -> axum::response::Response {
    let patch = match serde_json::from_slice::<Value>(&body) {
        Ok(Value::Object(patch)) => patch,
        Ok(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error":"modelHealth must be an object"})),
            )
                .into_response();
        }
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error":"invalid JSON"})),
            )
                .into_response();
        }
    };
    let settings = match state.repo.get_settings_raw() {
        Ok(settings) => settings,
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": error.to_string()})),
            )
                .into_response();
        }
    };
    let config = match busbar_resilience::modelhealth::merge_config(
        settings.get("modelHealth").unwrap_or(&Value::Null),
        &Value::Object(patch),
    ) {
        Ok(config) => config,
        Err(message) => {
            return (StatusCode::BAD_REQUEST, Json(json!({"error": message}))).into_response();
        }
    };
    let mut update = serde_json::Map::new();
    update.insert("modelHealth".into(), config.clone());
    match state.repo.update_settings_raw(&update) {
        Ok(()) => Json(json!({"status":"ok","config":config})).into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": error.to_string()})),
        )
            .into_response(),
    }
}

pub(crate) fn record_disabled_models(
    repo: &Repo,
    provider: &str,
    previous: &[String],
    next: &HashSet<String>,
) {
    if provider == "combos" {
        return;
    }
    let previous: HashSet<_> = previous.iter().map(String::as_str).collect();
    for model in next {
        if !previous.contains(model.as_str()) {
            append_operator_audit(
                repo,
                &Candidate {
                    provider: provider.to_owned(),
                    model: model.clone(),
                },
                ACTION_DISABLED,
                "operator disabled the model",
            );
        }
    }
    for model in previous {
        if !next.contains(model) {
            let candidate = Candidate {
                provider: provider.to_owned(),
                model: model.to_owned(),
            };
            clear_failure_mark(repo, &candidate);
            append_operator_audit(
                repo,
                &candidate,
                ACTION_ENABLED,
                "operator re-enabled the model",
            );
        }
    }
}

fn clear_failure_mark(repo: &Repo, candidate: &Candidate) {
    let key = format!(
        "{}/{}",
        candidate.provider.to_lowercase(),
        candidate.model.to_lowercase()
    );
    if let Ok(raw) = repo.get_kv("modelHealth.failures", &key) {
        let failures = serde_json::from_str::<Failures>(&raw).unwrap_or_default();
        if let Ok(value) = serde_json::to_string(&clear_scheduler_mark(failures)) {
            let _ = repo.set_kv("modelHealth.failures", &key, &value);
        }
    }
}

fn append_operator_audit(repo: &Repo, candidate: &Candidate, action: &str, reason: &str) {
    let stored = repo
        .get_kv("modelHealth.audit", "log")
        .ok()
        .and_then(|raw| serde_json::from_str::<Vec<AuditEntry>>(&raw).ok())
        .unwrap_or_default();
    let entry = AuditEntry {
        provider: candidate.provider.clone(),
        model: candidate.model.clone(),
        action: action.to_owned(),
        reason: reason.to_owned(),
        actor: ACTOR_OPERATOR.to_owned(),
        at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    };
    let entries = append_audit(stored, entry, MAX_AUDIT_ENTRIES);
    if let Ok(raw) = serde_json::to_string(&entries) {
        let _ = repo.set_kv("modelHealth.audit", "log", &raw);
    }
}
