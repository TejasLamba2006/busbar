use crate::ApiState;
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, put},
};
use busbar_db::repo::{Team, TeamUpdate};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use uuid::Uuid;

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/teams", get(teams).post(create_team))
        .route(
            "/api/teams/{id}",
            get(team).patch(update_team).delete(archive_team),
        )
        .route(
            "/api/teams/{id}/members",
            get(members).put(assign).delete(unassign),
        )
        .route("/api/teams/{id}/budget", get(team_budget))
        .route("/api/keys/{id}/billing-history", get(billing_history))
        .route("/api/model-groups", get(groups))
        .route(
            "/api/model-groups/{name}",
            put(set_group).delete(delete_group),
        )
}
fn error(s: StatusCode, m: impl Into<String>) -> Response {
    crate::media::error_json::json_error(s, m)
}

/// Maps a repository error onto Go's team status vocabulary.
fn team_error(err: busbar_db::Error, action: &str) -> Response {
    match err {
        busbar_db::Error::BadRequest(message) => error(StatusCode::BAD_REQUEST, message),
        busbar_db::Error::NotFound(message) => error(StatusCode::NOT_FOUND, message),
        busbar_db::Error::Conflict(message) => error(StatusCode::CONFLICT, message),
        _ => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to {action}"),
        ),
    }
}

fn decode_team_body(bytes: &[u8]) -> Result<Value, Response> {
    serde_json::from_slice(bytes)
        .map_err(|_| error(StatusCode::BAD_REQUEST, "invalid request body"))
}

async fn body_bytes(req: axum::extract::Request) -> Result<axum::body::Bytes, Response> {
    to_bytes(req.into_body(), 1024 * 1024)
        .await
        .map_err(|_| error(StatusCode::BAD_REQUEST, "invalid request body"))
}

async fn teams(State(s): State<ApiState>, Query(q): Query<HashMap<String, String>>) -> Response {
    let include = q.get("includeArchived").is_some_and(|v| v == "true");
    let rows = match s.repo.list_teams(include) {
        Ok(rows) => rows,
        Err(_) => return error(StatusCode::INTERNAL_SERVER_ERROR, "failed to list teams"),
    };
    let mut value = json!({"teams": rows});
    if q.get("includeKeyOptions").is_some_and(|v| v == "true") {
        match s.repo.list_team_key_options() {
            Ok(options) => value["keyOptions"] = json!(options),
            Err(_) => return error(StatusCode::INTERNAL_SERVER_ERROR, "failed to list teams"),
        }
    }
    (StatusCode::OK, Json(value)).into_response()
}

async fn create_team(State(s): State<ApiState>, req: axum::extract::Request) -> Response {
    let bytes = match body_bytes(req).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let raw = match decode_team_body(&bytes) {
        Ok(v) => v,
        Err(r) => return r,
    };
    #[derive(Deserialize, Default)]
    #[serde(rename_all = "camelCase", default)]
    struct TeamInput {
        name: Option<String>,
        description: Option<String>,
        max_budget_usd: Option<f64>,
        budget_duration: Option<String>,
    }
    let Ok(r) = serde_json::from_value::<TeamInput>(raw) else {
        return error(StatusCode::BAD_REQUEST, "invalid request body");
    };
    let mut t = Team {
        id: Uuid::new_v4().to_string(),
        name: r.name.unwrap_or_default(),
        description: r.description.unwrap_or_default(),
        status: "active".into(),
        max_budget_usd: r.max_budget_usd,
        budget_duration: r.budget_duration,
        budget_reset_at: None,
        created_at: String::new(),
        updated_at: String::new(),
        archived_at: None,
        extra: Default::default(),
    };
    match s.repo.create_team(&mut t) {
        Ok(()) => (StatusCode::CREATED, Json(json!({"team": t}))).into_response(),
        Err(e) => team_error(e, "create team"),
    }
}

struct DbLedger<'a>(&'a busbar_db::repo::Repo);

impl busbar_policy::budget::teams::TeamReader for DbLedger<'_> {
    fn spend_for_team_since(
        &self,
        team_id: &str,
        since: &str,
        until: &str,
    ) -> Result<busbar_policy::budget::Spend, String> {
        self.0
            .spend_for_team_since(team_id, since, until)
            .map_err(|e| e.to_string())
    }
}

/// The shared-budget read, or `None` when no budget is armed or assessable.
fn team_budget_status(repo: &busbar_db::repo::Repo, team: &Team) -> Option<Value> {
    use busbar_policy::budget::{Status, teams as team_budget};
    let (amount, duration, reset) = (
        team.max_budget_usd?,
        team.budget_duration.as_deref()?,
        team.budget_reset_at.as_deref()?,
    );
    let window = team_budget::resolve_team_window(duration, reset, chrono::Utc::now())?;
    let limits = team_budget::TeamLimits {
        limit_micros: team_budget::usd_to_micros(amount),
    };
    let assessment = team_budget::assess_team(&DbLedger(repo), &team.id, limits, &window).ok()?;
    let status = match assessment.status {
        Status::Ok => "ok",
        Status::Approaching => "approaching",
        Status::Exhausted => "exhausted",
    };
    Some(json!({
        "teamId": team.id,
        "teamName": team.name,
        "armed": true,
        "status": status,
        "exceeded": assessment.exceeded,
        "windowStart": assessment.window_start,
        "resetAt": assessment.reset_at,
        "maxBudgetUsd": team.max_budget_usd,
        "budgetDuration": team.budget_duration,
        "limitMicros": limits.limit_micros,
        "spentMicros": assessment.spend.micros,
        "spentTokens": assessment.spend.tokens,
        "remainingMicros": assessment.remaining_micros,
    }))
}

async fn team(State(s): State<ApiState>, Path(id): Path<String>) -> Response {
    if id.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing team id");
    }
    let team = match s.repo.get_team(&id) {
        Ok(Some(t)) => t,
        Ok(None) => return error(StatusCode::NOT_FOUND, "team not found"),
        Err(_) => return error(StatusCode::INTERNAL_SERVER_ERROR, "failed to read team"),
    };
    let members = match s.repo.list_team_members(&id) {
        Ok(m) => m,
        Err(_) => return error(StatusCode::INTERNAL_SERVER_ERROR, "failed to read team"),
    };
    let mut body = json!({"team": team, "members": members});
    if let Some(status) = team_budget_status(&s.repo, &team) {
        body["budgetStatus"] = status;
    }
    (StatusCode::OK, Json(body)).into_response()
}

async fn update_team(
    State(s): State<ApiState>,
    Path(id): Path<String>,
    req: axum::extract::Request,
) -> Response {
    if id.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing team id");
    }
    let bytes = match body_bytes(req).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let raw = match decode_team_body(&bytes) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(raw) = raw.as_object() else {
        return error(StatusCode::BAD_REQUEST, "invalid request body");
    };
    let mut u = TeamUpdate::default();
    if let Some(v) = raw.get("name") {
        match serde_json::from_value::<Option<String>>(v.clone()) {
            Ok(v) => u.name = v,
            Err(_) => return error(StatusCode::BAD_REQUEST, "invalid name"),
        }
    }
    if let Some(v) = raw.get("description") {
        match serde_json::from_value::<Option<String>>(v.clone()) {
            Ok(v) => u.description = v,
            Err(_) => return error(StatusCode::BAD_REQUEST, "invalid description"),
        }
    }
    if let Some(v) = raw.get("maxBudgetUsd") {
        u.max_budget_usd_present = true;
        match serde_json::from_value::<Option<f64>>(v.clone()) {
            Ok(v) => u.max_budget_usd = v,
            Err(_) => return error(StatusCode::BAD_REQUEST, "invalid maxBudgetUsd"),
        }
    }
    if let Some(v) = raw.get("budgetDuration") {
        u.budget_duration_present = true;
        match serde_json::from_value::<Option<String>>(v.clone()) {
            Ok(v) => u.budget_duration = v,
            Err(_) => return error(StatusCode::BAD_REQUEST, "invalid budgetDuration"),
        }
    }
    match s.repo.update_team(&id, &u) {
        Ok(t) => (StatusCode::OK, Json(json!({"team": t}))).into_response(),
        Err(e) => team_error(e, "update team"),
    }
}

async fn archive_team(State(s): State<ApiState>, Path(id): Path<String>) -> Response {
    if id.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing team id");
    }
    if let Err(e) = s.repo.archive_team(&id) {
        return team_error(e, "archive team");
    }
    match s.repo.get_team(&id) {
        Ok(Some(t)) => (StatusCode::OK, Json(json!({"team": t}))).into_response(),
        _ => error(StatusCode::INTERNAL_SERVER_ERROR, "failed to archive team"),
    }
}

async fn members(State(s): State<ApiState>, Path(id): Path<String>) -> Response {
    match s.repo.get_team(&id) {
        Ok(Some(_)) => {}
        Ok(None) => return error(StatusCode::NOT_FOUND, "team not found"),
        Err(_) => return error(StatusCode::INTERNAL_SERVER_ERROR, "failed to read team"),
    }
    match s.repo.list_team_members(&id) {
        Ok(v) => (StatusCode::OK, Json(json!({"members": v}))).into_response(),
        Err(_) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to list team members",
        ),
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Assign {
    api_key_id: String,
    expected_team_id: Option<String>,
}

async fn assign(
    State(s): State<ApiState>,
    Path(id): Path<String>,
    req: axum::extract::Request,
) -> Response {
    if id.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing team id");
    }
    let bytes = match body_bytes(req).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let Ok(a) = serde_json::from_slice::<Assign>(&bytes) else {
        return error(StatusCode::BAD_REQUEST, "invalid request body");
    };
    if a.api_key_id.trim().is_empty() {
        return error(StatusCode::BAD_REQUEST, "apiKeyId is required");
    }
    match s.repo.get_team(&id) {
        Ok(Some(_)) => {}
        Ok(None) => return error(StatusCode::NOT_FOUND, "team not found"),
        Err(_) => return error(StatusCode::INTERNAL_SERVER_ERROR, "failed to read team"),
    }
    match s.repo.assign_api_key_billing_team_expected(
        &a.api_key_id,
        &id,
        a.expected_team_id.as_deref(),
    ) {
        Ok(assignment) => (StatusCode::OK, Json(json!({"assignment": assignment}))).into_response(),
        Err(e) => team_error(e, "assign api key to team"),
    }
}

async fn unassign(
    State(s): State<ApiState>,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if id.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing team id");
    }
    let key = q.get("apiKeyId").map(String::as_str).unwrap_or_default();
    if key.trim().is_empty() {
        return error(StatusCode::BAD_REQUEST, "apiKeyId is required");
    }
    match s.repo.get_team(&id) {
        Ok(Some(_)) => {}
        Ok(None) => return error(StatusCode::NOT_FOUND, "team not found"),
        Err(_) => return error(StatusCode::INTERNAL_SERVER_ERROR, "failed to read team"),
    }
    match s.repo.unassign_api_key_billing_team(key, &id) {
        Ok(true) => (StatusCode::OK, Json(json!({"success": true}))).into_response(),
        Ok(false) => error(StatusCode::NOT_FOUND, "active team assignment not found"),
        Err(_) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to unassign api key",
        ),
    }
}

async fn billing_history(State(s): State<ApiState>, Path(id): Path<String>) -> Response {
    if id.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing apiKey id");
    }
    match s.repo.list_api_key_billing_history(&id) {
        Ok(v) => (StatusCode::OK, Json(json!({"history": v}))).into_response(),
        Err(_) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to read billing history",
        ),
    }
}

async fn team_budget(State(s): State<ApiState>, Path(id): Path<String>) -> Response {
    if id.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing team id");
    }
    let team = match s.repo.get_team(&id) {
        Ok(Some(t)) => t,
        Ok(None) => return error(StatusCode::NOT_FOUND, "team not found"),
        Err(_) => return error(StatusCode::INTERNAL_SERVER_ERROR, "failed to read team"),
    };
    let team = match s.repo.advance_team_budget_window(&team, chrono::Utc::now()) {
        Ok(t) => t,
        Err(_) => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to read team budget",
            );
        }
    };
    if let Some(status) = team_budget_status(&s.repo, &team) {
        return (StatusCode::OK, Json(status)).into_response();
    }
    (
        StatusCode::OK,
        Json(json!({
            "teamId": team.id, "teamName": team.name, "armed": false,
            "status": "ok", "exceeded": false,
            "windowStart": "", "resetAt": "",
            "maxBudgetUsd": null, "budgetDuration": team.budget_duration,
            "limitMicros": 0, "spentMicros": 0, "remainingMicros": 0,
        })),
    )
        .into_response()
}
async fn groups(State(s): State<ApiState>) -> Response {
    match s.repo.get_model_access_groups() {
        Ok(v) => {
            let groups: Vec<serde_json::Value> = v
                .iter()
                .map(|g| json!({"name": g.name, "models": g.models}))
                .collect();
            (StatusCode::OK, Json(json!({"groups": groups}))).into_response()
        }
        Err(_) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to read model access groups",
        ),
    }
}

fn group_name(raw: &str) -> Result<String, Response> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "model group name must not be empty",
        ));
    }
    if name.contains(',') {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "model group name must not contain a comma",
        ));
    }
    Ok(name.to_owned())
}

async fn set_group(
    State(s): State<ApiState>,
    Path(name): Path<String>,
    req: axum::extract::Request,
) -> Response {
    let name = match group_name(&name) {
        Ok(name) => name,
        Err(response) => return response,
    };
    let Ok(bytes) = to_bytes(req.into_body(), 1024 * 1024).await else {
        return error(StatusCode::BAD_REQUEST, "failed to read request body");
    };
    let models = match super::keys_support::parse_model_allowlist(&bytes) {
        Ok(models) => models,
        Err(message) => return error(StatusCode::BAD_REQUEST, message),
    };
    if let Some(member) = models.iter().find(|m| m.contains(',')) {
        return error(
            StatusCode::BAD_REQUEST,
            format!("model group member {member:?} must not contain a comma"),
        );
    }
    match s.repo.set_model_access_group(&name, &models) {
        Ok(()) => (
            StatusCode::OK,
            Json(json!({"status":"ok","name":name,"models":models})),
        )
            .into_response(),
        Err(_) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to save model access group",
        ),
    }
}

async fn delete_group(State(s): State<ApiState>, Path(name): Path<String>) -> Response {
    let name = match group_name(&name) {
        Ok(name) => name,
        Err(response) => return response,
    };
    match s.repo.delete_model_access_group(&name) {
        Ok(()) => (StatusCode::OK, Json(json!({"status":"ok"}))).into_response(),
        Err(_) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to delete model access group",
        ),
    }
}
