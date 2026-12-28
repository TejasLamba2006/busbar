use std::{future::Future, time::Duration};

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    routing::post,
};
use chrono::Utc;
use serde_json::{Map, Value, json};

use super::checkin_ledger::{CheckinLedger, CheckinResult};
use crate::{
    ApiState,
    usage::{
        credentials::{Credentials, run_usage_refresh},
        live::minimax::{
            CHECKIN_QUERY, MmError, Site, account_call_query, identity_user_id, is_http_5xx, site_for,
        },
    },
};

const STATUS_PATH: &str = "/minimax-cloud/api/v1/signin/status";
const CLAIM_PATH: &str = "/minimax-cloud/api/v1/signin/claim";
const CHECKIN_MAX_ATTEMPTS: usize = 10;

pub(super) fn access_token(data: &Value) -> Option<&str> {
    data.get("accessToken")
        .and_then(Value::as_str)
        .filter(|token| !token.trim().is_empty())
}

pub(super) async fn perform(
    state: &ApiState,
    provider: &str,
    id: &str,
    account: &str,
    data: &Value,
) -> CheckinResult {
    let Some(site) = site_for(provider) else {
        return CheckinResult::failed(provider, account, id, "unknown MiniMax Code site");
    };
    perform_at(state, &site, checkin_backoff, provider, id, account, data).await
}

/// The wait before retry attempt `attempt` (0-based): 500 ms doubling to a 3 s cap.
fn checkin_backoff(attempt: usize) -> Duration {
    Duration::from_millis(500u64.saturating_mul(1 << attempt.min(3)).min(3_000))
}

/// Go `CheckMiniMaxCode` against an explicit site and retry pacing: reads the panel, claims today
/// when claimable, and renews the sign-in once when MiniMax answers 401.
async fn perform_at(
    state: &ApiState,
    site: &Site,
    backoff: fn(usize) -> Duration,
    provider: &str,
    id: &str,
    account: &str,
    data: &Value,
) -> CheckinResult {
    let Some(token) = access_token(data) else {
        return CheckinResult::failed(provider, account, id, "not signed in");
    };
    let user_id = data
        .pointer("/providerSpecificData/realUserID")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut outcome = attempt(state, site, backoff, token, user_id).await;
    // Only a 401 means the token aged out; a 403 or a business refusal must not spend the
    // single-use refresh token.
    if outcome.as_ref().is_err_and(|error| error.unauthorized) {
        outcome = match renewed(state, id).await {
            Ok(Some(token)) => attempt(state, site, backoff, &token, "").await,
            Ok(None) => outcome,
            Err(message) => Err(MmError::other(message)),
        };
    }
    match outcome {
        Ok((outcome, credit, streak)) => CheckinResult {
            outcome,
            message: None,
            credit,
            streak,
            valid_until: None,
            checked_at: Utc::now(),
            provider: provider.into(),
            account: account.into(),
            account_id: (!id.is_empty()).then(|| id.into()),
        },
        Err(error) => CheckinResult::failed(provider, account, id, error.message),
    }
}

/// `(outcome, credit, streak)` of one check-in pass.
type Pass = (String, f64, i64);

async fn attempt(
    state: &ApiState,
    site: &Site,
    backoff: fn(usize) -> Duration,
    access: &str,
    user_id: &str,
) -> Result<Pass, MmError> {
    let client = &state.http;
    // The account is asked as itself, so a sign-in that did not keep its user id looks it up.
    let user_id = if user_id.trim().is_empty() {
        identity_user_id(client, site, access).await?
    } else {
        user_id.to_owned()
    };
    let panel = retry_checkin_call(
        || account_call_query(client, site, STATUS_PATH, access, &user_id, None, &CHECKIN_QUERY, "check-in status"),
        backoff,
    )
    .await?;
    let (outcome, credit, streak, claimable) =
        evaluate_panel(&Value::Object(panel)).map_err(MmError::other)?;
    let Some(streak_before) = claimable else {
        return Ok((outcome, credit, streak));
    };
    let empty = Map::new();
    let claim = retry_checkin_call(
        || account_call_query(client, site, CLAIM_PATH, access, &user_id, Some(&empty), &CHECKIN_QUERY, "check-in claim"),
        backoff,
    )
    .await?;
    evaluate_claim(&Value::Object(claim), streak_before).map_err(MmError::other)
}

/// One guarded refresh of the stored connection: the new access token, or `None` when there was
/// nothing to refresh with (no refresh token, dead grant, no refresher).
async fn renewed(state: &ApiState, id: &str) -> Result<Option<String>, String> {
    let Some(connection) = state.repo.get_provider_connection_by_id(id).ok().flatten() else {
        return Ok(None);
    };
    let raw = serde_json::from_str(&connection.data).unwrap_or_default();
    let mut credentials = Credentials::new(&connection.provider, raw);
    let outcome = run_usage_refresh(state, &connection, &mut credentials).await;
    match outcome.error {
        Some(message) => Err(message),
        None if outcome.refreshed => Ok(Some(credentials.access_token().to_owned())),
        None => Ok(None),
    }
}

fn evaluate_panel(panel: &Value) -> Result<(String, f64, i64, Option<i64>), String> {
    let days = panel
        .pointer("/data/days")
        .and_then(Value::as_array)
        .ok_or_else(|| "check-in status: no panel in the reply".to_owned())?;
    if days.len() != 7 {
        return Err("check-in status: malformed panel".into());
    }
    let mut ordered: [Option<&Value>; 7] = [None; 7];
    for day in days {
        let index = day
            .get("day_no")
            .and_then(Value::as_i64)
            .filter(|number| (1..=7).contains(number))
            .ok_or_else(|| "check-in status: malformed panel".to_owned())? as usize - 1;
        if ordered[index].replace(day).is_some() {
            return Err("check-in status: malformed panel".into());
        }
    }
    let days: Vec<&Value> = ordered
        .into_iter()
        .map(|day| day.ok_or_else(|| "check-in status: malformed panel".to_owned()))
        .collect::<Result<_, _>>()?;
    let today_count = days.iter().filter(|day| day.get("is_today").and_then(Value::as_bool) == Some(true)).count();
    let claimable_count = days.iter().filter(|day| day.get("status").and_then(Value::as_i64) == Some(2)).count();
    if today_count > 1 || claimable_count > 1 {
        return Err("check-in status: malformed panel".into());
    }
    let Some(today) = days.iter().position(|day| day.get("is_today").and_then(Value::as_bool) == Some(true)) else {
        return Ok(("inactive".into(), 0.0, 0, None));
    };
    let streak_before = days[..today]
        .iter()
        .rev()
        .take_while(|day| day.get("status").and_then(Value::as_i64) == Some(3))
        .count() as i64;
    let day = days[today];
    match day.get("status").and_then(Value::as_i64).unwrap_or_default() {
        3 => Ok(("done".into(), day.get("points").and_then(Value::as_f64).filter(|points| *points > 0.0).unwrap_or_default(), streak_before + 1, None)),
        4 => Ok(("ineligible".into(), 0.0, 0, None)),
        2 => Ok((String::new(), 0.0, streak_before, Some(streak_before))),
        _ => Ok(("inactive".into(), 0.0, 0, None)),
    }
}

/// Runs one check-in call, re-asking it while MiniMax answers a 5xx, up to
/// [`CHECKIN_MAX_ATTEMPTS`] in total (the international site's signin endpoints 500
/// intermittently). Any other error returns at once; an already-claimed day answers
/// `claim_result` 2, so re-asking an ambiguous claim is safe.
async fn retry_checkin_call<F, Fut>(mut call: F, backoff: fn(usize) -> Duration) -> Result<Map<String, Value>, MmError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<Map<String, Value>, MmError>>,
{
    for attempt in 0..CHECKIN_MAX_ATTEMPTS {
        match call().await {
            Ok(value) => return Ok(value),
            Err(error) if is_http_5xx(&error) && attempt + 1 < CHECKIN_MAX_ATTEMPTS => {
                tokio::time::sleep(backoff(attempt)).await;
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!("retry loop returns on its final attempt")
}

fn evaluate_claim(claim: &Value, streak_before: i64) -> Result<(String, f64, i64), String> {
    let data = claim.get("data").unwrap_or(claim);
    let result = data.get("claim_result").and_then(Value::as_i64);
    let outcome = match result {
        Some(1) => "claimed",
        Some(2) => "done",
        _ => return Err(format!("check-in claim: unknown claim_result {:?}", data.get("claim_result"))),
    };
    let credit = data
        .get("points")
        .and_then(Value::as_f64)
        .filter(|points| *points > 0.0)
        .unwrap_or_default();
    Ok((outcome.into(), credit, streak_before + 1))
}

pub(super) fn routes() -> Router<ApiState> {
    Router::new().route("/api/minimax/checkins/{connectionId}", post(claim))
}

pub(super) async fn claim(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let connection = match state.repo.get_provider_connection_by_id(&id) {
        Ok(Some(row)) => row,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"error":"connection not found"})),
            )
                .into_response();
        }
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error":error.to_string()})),
            )
                .into_response();
        }
    };
    if !matches!(
        connection.provider.as_str(),
        "minimax-code" | "minimax-code-global" | "minimax" | "minimax-cn"
    ) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"not a MiniMax Code connection"})),
        )
            .into_response();
    }
    if connection.auth_type != "oauth" {
        return (StatusCode::BAD_REQUEST, Json(json!({"error":"check-in needs an OAuth sign-in; a desktop lease has no stored token"}))).into_response();
    }
    let data: Value = serde_json::from_str(&connection.data).unwrap_or(Value::Null);
    let token = data
        .get("accessToken")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let account = connection
        .name
        .clone()
        .or(connection.email.clone())
        .unwrap_or_else(|| id.clone());
    if token.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"not signed in"})),
        )
            .into_response();
    }
    let result = perform(&state, &connection.provider, &id, &account, &data).await;
    let ledger = CheckinLedger::open(state.config.data_dir.join("minimax-checkin.json"));
    let _ = ledger.record(result.clone());
    (StatusCode::OK, Json(result)).into_response()
}


#[cfg(test)]
mod tests {
    use super::*;

    fn panel(statuses: [i64; 7], today: Option<usize>, points: f64) -> Value {
        let days: Vec<Value> = statuses
            .iter()
            .enumerate()
            .map(|(index, status)| {
                let mut day = json!({"day_no": index + 1, "status": status, "points": points});
                if today == Some(index) {
                    day["is_today"] = Value::Bool(true);
                }
                day
            })
            .collect();
        json!({"data":{"days":days}})
    }

    #[test]
    // go: internal/handlers/dashboard/minimax_checkin_test.go::TestEvaluateMiniMaxCheckinPanel
    fn evaluates_minimax_checkin_panel_cases() {
        let cases = [
            ("claimed_today", panel([3, 3, 3, 1, 1, 1, 1], Some(2), 10.0), "done", 10.0, 3, false),
            ("claimable_today", panel([3, 3, 2, 1, 1, 1, 1], Some(2), 10.0), "", 0.0, 2, true),
            ("ineligible", panel([3, 3, 4, 1, 1, 1, 1], Some(2), 10.0), "ineligible", 0.0, 0, false),
            ("not_started", panel([3, 3, 1, 1, 1, 1, 1], Some(2), 10.0), "inactive", 0.0, 0, false),
            ("no_today", panel([3, 3, 3, 1, 1, 1, 1], None, 10.0), "inactive", 0.0, 0, false),
        ];
        for (name, input, outcome, credit, streak, claim) in cases {
            let result = evaluate_panel(&input);
            assert_eq!(
                result.map(|(outcome, credit, streak, need_claim)| (outcome, credit, streak, need_claim.is_some())),
                Ok((outcome.to_owned(), credit, streak, claim)),
                "{name}",
            );
        }
        for input in [json!({"data":{}}), json!({"data":{"days":[{"day_no":1,"status":3}]}})] {
            assert!(evaluate_panel(&input).is_err());
        }
    }

    #[test]
    // go: internal/handlers/dashboard/minimax_checkin_test.go::TestEvaluateMiniMaxCheckinPanel_Malformed
    fn rejects_malformed_minimax_checkin_panel_shapes() {
        let mut duplicate_today = panel([3, 3, 2, 1, 1, 1, 1], Some(2), 10.0);
        duplicate_today["data"]["days"][3]["is_today"] = Value::Bool(true);
        assert!(evaluate_panel(&duplicate_today).is_err());
        assert!(evaluate_panel(&panel([3, 2, 2, 1, 1, 1, 1], Some(1), 10.0)).is_err());
        let mut wrong_sequence = panel([3, 3, 2, 1, 1, 1, 1], Some(2), 10.0);
        wrong_sequence["data"]["days"][0]["day_no"] = json!(9);
        assert!(evaluate_panel(&wrong_sequence).is_err());
    }

    #[test]
    // go: internal/handlers/dashboard/minimax_checkin_test.go::TestEvaluateMiniMaxCheckinClaim
    fn evaluates_minimax_claim_results() {
        assert_eq!(evaluate_claim(&json!({"data":{"claim_result":1,"points":20}}), 2), Ok(("claimed".into(), 20.0, 3)));
        assert_eq!(evaluate_claim(&json!({"data":{"claim_result":2,"points":10}}), 0), Ok(("done".into(), 10.0, 1)));
        assert!(evaluate_claim(&json!({"data":{"claim_result":9,"points":0}}), 0).is_err());
    }

    struct MiniMaxTestRefresher {
        calls: std::sync::atomic::AtomicUsize,
    }

    #[async_trait::async_trait]
    impl busbar_auth::token_refresh::TokenRefresher for MiniMaxTestRefresher {
        async fn refresh(
            &self,
            _provider: &str,
            _connection: &serde_json::Map<String, Value>,
        ) -> Result<busbar_auth::token_refresh::RefreshedToken, busbar_core::Error> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(busbar_auth::token_refresh::RefreshedToken {
                access_token: "new".into(),
                refresh_token: Some("rotated".into()),
                expires_at: Some(Utc::now().timestamp() + 3600),
                extra: serde_json::Map::new(),
            })
        }

        async fn refresh_forced(
            &self,
            provider: &str,
            connection: &serde_json::Map<String, Value>,
        ) -> Result<busbar_auth::token_refresh::RefreshedToken, busbar_core::Error> {
            self.refresh(provider, connection).await
        }
    }

    fn add_minimax_refresh_connection(state: &ApiState, id: &str) {
        let mut data = busbar_db::repo::Obj::new();
        data.insert("accessToken".into(), json!("old"));
        data.insert("refreshToken".into(), json!(format!("rt-{id}")));
        data.insert("providerSpecificData".into(), json!({"realUserID":"42"}));
        state.repo.create_provider_connection(id, "minimax-code", "oauth", "acct", None, &data).unwrap();
    }

    fn minimax_test_panel() -> Value {
        json!({"data":{"days":[
            {"day_no":1,"status":3},
            {"day_no":2,"status":2,"is_today":true,"points":10},
            {"day_no":3,"status":1},{"day_no":4,"status":1},{"day_no":5,"status":1},
            {"day_no":6,"status":1},{"day_no":7,"status":1}
        ]}})
    }

    fn no_backoff(_: usize) -> Duration {
        Duration::ZERO
    }

    /// Serves `app` on loopback and returns the China-lane site pointed at it.
    async fn serve(app: Router) -> Site {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        Site { agent: origin.clone(), platform: origin, lang: "zh", agent_fallback: None }
    }

    fn token_data(token: &str) -> Value {
        json!({"accessToken":token,"providerSpecificData":{"realUserID":"42"}})
    }

    async fn run(state: &ApiState, site: &Site, id: &str, data: &Value) -> CheckinResult {
        perform_at(state, site, no_backoff, "minimax-code", id, "acct", data).await
    }

    fn header(request: &axum::extract::Request<axum::body::Body>, name: &str) -> String {
        request.headers().get(name).and_then(|value| value.to_str().ok()).unwrap_or_default().to_owned()
    }

    const SERVER_ERROR_BODY: &str = r#"{"base_resp":{"status_code":1406011050,"status_msg":"Something went wrong. Please try again later."}}"#;

    #[tokio::test]
    // go: internal/handlers/dashboard/minimax_checkin_test.go::TestCheckMiniMaxCode_ClaimsToday
    async fn minimax_checkin_claims_today_with_bearer_and_desktop_query() {
        use std::sync::{Arc, Mutex};

        let (_file, state) = crate::providers::tests::test_state();
        let claim = Arc::new(Mutex::new((String::new(), String::new(), String::new())));
        let seen = claim.clone();
        let site = serve(Router::new().fallback(move |request: axum::extract::Request<axum::body::Body>| {
            let seen = seen.clone();
            async move {
                if request.uri().path().ends_with("/signin/status") {
                    return Json(panel([3, 3, 2, 1, 1, 1, 1], Some(2), 10.0)).into_response();
                }
                if request.uri().path().ends_with("/signin/claim") {
                    *seen.lock().unwrap() = (header(&request, "authorization"), request.method().to_string(), request.uri().query().unwrap_or_default().to_owned());
                    return Json(json!({"data":{"claim_result":1,"points":20}})).into_response();
                }
                StatusCode::NOT_FOUND.into_response()
            }
        })).await;
        let result = run(&state, &site, "c1", &token_data("at")).await;
        assert_eq!((result.outcome.as_str(), result.credit, result.streak), ("claimed", 20.0, 3), "{result:?}");
        let (auth, method, query) = claim.lock().unwrap().clone();
        assert_eq!((auth.as_str(), method.as_str()), ("Bearer at", "POST"));
        assert!(query.contains("device_platform=web"), "claim query = {query}");
    }

    #[tokio::test]
    // go: internal/handlers/dashboard/minimax_checkin_test.go::TestCheckMiniMaxCode_DoneAndInactive
    async fn minimax_checkin_done_status_avoids_claim_call() {
        let (_file, state) = crate::providers::tests::test_state();
        let claims = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = claims.clone();
        let site = serve(Router::new().fallback(move |request: axum::extract::Request<axum::body::Body>| {
            let counted = counted.clone();
            async move {
                if request.uri().path().ends_with("/signin/status") {
                    return Json(panel([3, 3, 3, 1, 1, 1, 1], Some(2), 10.0)).into_response();
                }
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                StatusCode::NOT_FOUND.into_response()
            }
        })).await;
        let result = run(&state, &site, "c1", &token_data("at")).await;
        assert_eq!((result.outcome.as_str(), result.streak), ("done", 3), "{result:?}");
        assert_eq!(claims.load(std::sync::atomic::Ordering::SeqCst), 0, "a claimed day must not be claimed again");
    }

    #[tokio::test]
    // go: internal/handlers/dashboard/minimax_checkin_test.go::TestCheckMiniMaxCode_LeaseHasNoToken
    async fn lease_without_token_returns_not_signed_in() {
        let (_file, state) = crate::providers::tests::test_state();
        let site = Site { agent: "http://127.0.0.1:1".into(), platform: String::new(), lang: "zh", agent_fallback: None };
        let result = run(&state, &site, "c1", &json!({})).await;
        assert_eq!((result.outcome.as_str(), result.message.as_deref()), ("failed", Some("not signed in")));
    }

    #[tokio::test]
    // go: internal/handlers/dashboard/minimax_checkin_test.go::TestCheckMiniMaxCode_Persistent500SaysReply
    async fn persistent_minimax_500_says_which_call_failed_and_what_minimax_answered() {
        let (_file, state) = crate::providers::tests::test_state();
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = hits.clone();
        let site = serve(Router::new().fallback(move |request: axum::extract::Request<axum::body::Body>| {
            let counted = counted.clone();
            async move {
                if request.uri().path().ends_with("/signin/status") {
                    counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    return (StatusCode::INTERNAL_SERVER_ERROR, [("content-type", "application/json")], SERVER_ERROR_BODY).into_response();
                }
                StatusCode::NOT_FOUND.into_response()
            }
        })).await;
        let result = run(&state, &site, "c1", &token_data("at")).await;
        assert_eq!(result.outcome, "failed");
        assert_eq!(
            result.message.as_deref(),
            Some("check-in status: HTTP 500: Something went wrong. Please try again later.; code 1406011050")
        );
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), CHECKIN_MAX_ATTEMPTS, "the retry bound keeps the failure finite");
    }

    #[tokio::test]
    // go: internal/handlers/dashboard/minimax_checkin_test.go::TestCheckMiniMaxCode_RetriesTransient500
    async fn retries_transient_http_500_on_both_calls_until_claimed() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let (_file, state) = crate::providers::tests::test_state();
        let (status_hits, claim_hits) = (std::sync::Arc::new(AtomicUsize::new(0)), std::sync::Arc::new(AtomicUsize::new(0)));
        let (status, claim) = (status_hits.clone(), claim_hits.clone());
        let site = serve(Router::new().fallback(move |request: axum::extract::Request<axum::body::Body>| {
            let (status, claim) = (status.clone(), claim.clone());
            async move {
                let failure = (StatusCode::INTERNAL_SERVER_ERROR, [("content-type", "application/json")], SERVER_ERROR_BODY).into_response();
                if request.uri().path().ends_with("/signin/status") {
                    if status.fetch_add(1, Ordering::SeqCst) < 2 {
                        return failure;
                    }
                    return Json(panel([3, 3, 2, 1, 1, 1, 1], Some(2), 10.0)).into_response();
                }
                if request.uri().path().ends_with("/signin/claim") {
                    if claim.fetch_add(1, Ordering::SeqCst) == 0 {
                        return failure;
                    }
                    return Json(json!({"data":{"claim_result":1,"points":20}})).into_response();
                }
                StatusCode::NOT_FOUND.into_response()
            }
        })).await;
        let result = run(&state, &site, "c1", &token_data("at")).await;
        assert_eq!((result.outcome.as_str(), result.credit, result.streak), ("claimed", 20.0, 3), "{result:?}");
        assert_eq!((status_hits.load(Ordering::SeqCst), claim_hits.load(Ordering::SeqCst)), (3, 2));
    }

    /// Answers every status read with `answer` and records whether a refresh was spent.
    async fn refusal_run(answer: fn() -> axum::response::Response, label: &str) -> (CheckinResult, usize) {
        use std::sync::Arc;

        let (_file, mut state) = crate::providers::tests::test_state();
        let id = format!("minimax-{label}-{}", uuid::Uuid::new_v4());
        add_minimax_refresh_connection(&state, &id);
        let refresher = Arc::new(MiniMaxTestRefresher { calls: std::sync::atomic::AtomicUsize::new(0) });
        state.chat = state.chat.clone().with_token_refresher(refresher.clone());
        let site = serve(Router::new().fallback(move |request: axum::extract::Request<axum::body::Body>| async move {
            if request.uri().path().ends_with("/signin/status") { answer() } else { StatusCode::NOT_FOUND.into_response() }
        })).await;
        let result = run(&state, &site, &id, &token_data("old")).await;
        (result, refresher.calls.load(std::sync::atomic::Ordering::SeqCst))
    }

    #[tokio::test]
    // go: internal/handlers/dashboard/minimax_checkin_test.go::TestCheckMiniMaxCode_DoesNotRefreshOn403
    async fn minimax_checkin_does_not_refresh_after_403() {
        let (result, refreshes) =
            refusal_run(|| (StatusCode::FORBIDDEN, Json(json!({"error":"forbidden"}))).into_response(), "forbidden").await;
        assert_eq!(result.outcome, "failed", "{result:?}");
        assert!(result.message.as_deref().is_some_and(|message| message.contains("HTTP 403")), "{result:?}");
        assert_eq!(refreshes, 0, "a 403 must not spend the refresh token");
    }

    #[tokio::test]
    // go: internal/handlers/dashboard/minimax_checkin_test.go::TestCheckMiniMaxCode_DoesNotRefreshOnBusinessRefusal
    async fn minimax_checkin_does_not_refresh_on_a_business_refusal() {
        let (result, refreshes) = refusal_run(
            || Json(json!({"statusInfo":{"code":1000048,"msg":"sign-in expired"}})).into_response(),
            "business",
        )
        .await;
        assert_eq!(result.outcome, "failed", "{result:?}");
        assert_eq!(refreshes, 0, "a business refusal must not spend the refresh token");
    }

    #[tokio::test]
    // go: internal/handlers/dashboard/minimax_checkin_test.go::TestCheckMiniMaxCode_RefreshesOn401
    async fn minimax_checkin_refreshes_and_retries_after_401() {
        use std::sync::{Arc, Mutex};

        let (_file, mut state) = crate::providers::tests::test_state();
        let id = format!("minimax-refresh-{}", uuid::Uuid::new_v4());
        add_minimax_refresh_connection(&state, &id);
        let refresher = Arc::new(MiniMaxTestRefresher { calls: std::sync::atomic::AtomicUsize::new(0) });
        state.chat = state.chat.clone().with_token_refresher(refresher.clone());
        let status_auths = Arc::new(Mutex::new(Vec::new()));
        let captured = status_auths.clone();
        let site = serve(Router::new().fallback(move |request: axum::extract::Request<axum::body::Body>| {
            let captured = captured.clone();
            async move {
                let path = request.uri().path().to_owned();
                let auth = header(&request, "authorization");
                if path.ends_with("/v1/api/user/info") {
                    return Json(json!({"data":{"userInfo":{"realUserID":"42"}}})).into_response();
                }
                if path.ends_with("/signin/status") {
                    captured.lock().unwrap().push(auth.clone());
                    if auth == "Bearer old" {
                        return (StatusCode::UNAUTHORIZED, Json(json!({"error":"invalid access token"}))).into_response();
                    }
                    return Json(minimax_test_panel()).into_response();
                }
                if path.ends_with("/signin/claim") {
                    return Json(json!({"data":{"claim_result":1,"points":20}})).into_response();
                }
                StatusCode::NOT_FOUND.into_response()
            }
        })).await;

        let result = run(&state, &site, &id, &token_data("old")).await;
        assert_eq!((result.outcome.as_str(), result.credit, result.streak), ("claimed", 20.0, 2), "{result:?}");
        assert_eq!(status_auths.lock().unwrap().as_slice(), ["Bearer old", "Bearer new"], "status auths: old then new");
        assert_eq!(refresher.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        let saved = state.repo.get_provider_connection_by_id(&id).unwrap().unwrap();
        let saved: Value = serde_json::from_str(&saved.data).unwrap();
        assert_eq!((saved["accessToken"].as_str(), saved["refreshToken"].as_str()), (Some("new"), Some("rotated")));
    }
}
