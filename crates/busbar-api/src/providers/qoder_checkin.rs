use std::time::Duration;

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    routing::post,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::checkin_ledger::{CheckinLedger, CheckinResult};
use crate::ApiState;

const QODER: &str = "https://openapi.qoder.sh/sash/api/v1/me/campaigns";
const QODER_CN: &str = "https://openapi.qoder.com.cn/sash/api/v1/me/campaigns";

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Campaign {
    #[serde(default)]
    campaign_id: String,
    #[serde(default)]
    action_type: String,
    #[serde(default)]
    claim_status: String,
    #[serde(default)]
    start_at: f64,
    #[serde(default)]
    end_at: f64,
    #[serde(default)]
    benefit: Benefit,
}
#[derive(Clone, Default, Deserialize, Serialize)]
struct Benefit {
    #[serde(default)]
    amount: f64,
}

pub(super) fn routes() -> Router<ApiState> {
    Router::new().route("/api/qoder/checkins/{connectionId}", post(claim))
}

/// Campaign list URL per Qoder site. Qoder CN and Qoder Teams share the CN host but never share
/// credentials; an unknown provider has no URL and is never sent to another site's host.
pub(super) fn campaign_url(provider: &str) -> Option<&'static str> {
    match provider {
        "qoder" => Some(QODER),
        "qoder-cn" | "qoder-team" => Some(QODER_CN),
        _ => None,
    }
}

/// The bearer token the campaign endpoints accept: the device (access) token, else the job token
/// of a PAT account.
pub(super) fn token(data: &Value) -> &str {
    ["accessToken", "deviceToken", "jobToken", "apiKey"]
        .into_iter()
        .filter_map(|key| data.get(key).and_then(Value::as_str))
        .map(str::trim)
        .find(|value| !value.is_empty())
        .unwrap_or("")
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
    if campaign_url(&connection.provider).is_none() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"not a Qoder connection"})),
        )
            .into_response();
    }
    let data: Value = serde_json::from_str(&connection.data).unwrap_or(Value::Null);
    let account = connection
        .name
        .clone()
        .or(connection.email.clone())
        .unwrap_or_else(|| id.clone());
    if token(&data).is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"missing token or account id"})),
        )
            .into_response();
    }
    let result = check(&state, &connection.provider, &id, &account, token(&data)).await;
    (StatusCode::OK, Json(result)).into_response()
}

/// Claims the account's daily Qoder credits and records the outcome in `qoder-checkin.json`.
pub(super) async fn check(
    state: &ApiState,
    provider: &str,
    id: &str,
    account: &str,
    token: &str,
) -> CheckinResult {
    let ledger = CheckinLedger::open(state.config.data_dir.join("qoder-checkin.json"));
    check_at(&state.http, &ledger, campaign_url(provider), provider, id, account, token).await
}

/// `base` is the campaign list URL (`None`: unknown site). A failed ledger write must not flip an
/// otherwise successful claim; the next pass re-reads the account state.
async fn check_at(
    client: &reqwest::Client,
    ledger: &CheckinLedger,
    base: Option<&str>,
    provider: &str,
    id: &str,
    account: &str,
    token: &str,
) -> CheckinResult {
    let result = match run(client, base, provider, id, account, token).await {
        Ok(result) => result,
        Err(message) => CheckinResult::failed(provider, account, id, message),
    };
    let _ = ledger.record(result.clone());
    result
}

async fn run(
    client: &reqwest::Client,
    base: Option<&str>,
    provider: &str,
    id: &str,
    account: &str,
    token: &str,
) -> Result<CheckinResult, String> {
    let token = token.trim();
    let base = base
        .filter(|_| !token.is_empty() && !id.trim().is_empty())
        .ok_or("missing token or account id")?;
    let list = call(client, false, base, token).await?;
    let campaigns: Vec<Campaign> = match list.get("campaigns").filter(|value| !value.is_null()) {
        Some(value) => serde_json::from_value(value.clone()).map_err(|error| error.to_string())?,
        None => Vec::new(),
    };
    let now = Utc::now();
    let active = |item: &Campaign| now >= unix_time(item.start_at) && now < unix_time(item.end_at);
    let daily: Vec<&Campaign> = campaigns
        .iter()
        .filter(|item| item.action_type == "CLAIM_BENEFIT")
        .collect();
    let (mut credit, mut claimed, mut failed) = (0.0, 0, 0);
    let mut why = String::new();
    let mut until: Option<DateTime<Utc>> = None;
    for item in &daily {
        if active(item) {
            let end = unix_time(item.end_at);
            until = Some(until.map_or(end, |old| old.min(end)));
        }
        if item.claim_status != "CLAIMABLE" || item.campaign_id.is_empty() {
            continue;
        }
        match claim_one(client, base, &item.campaign_id, token).await {
            Ok(amount) => {
                claimed += 1;
                credit += if amount > 0.0 { amount } else { item.benefit.amount };
            }
            Err(message) => {
                failed += 1;
                why = message;
            }
        }
    }
    let mut result = CheckinResult::failed(provider, account, id, "");
    result.message = None;
    if failed > 0 {
        result.message = Some(why);
    } else if claimed > 0 {
        result.outcome = "claimed".into();
        result.credit = credit;
        result.valid_until = until;
    } else if daily.is_empty() {
        result.outcome = "inactive".into();
    } else if let Some(item) = daily
        .iter()
        .find(|item| item.claim_status == "CLAIMED" && active(item))
    {
        result.outcome = "done".into();
        result.credit = item.benefit.amount;
        result.valid_until = until;
    } else {
        result.message = Some("today's credits aren't offered yet".into());
    }
    Ok(result)
}

/// POSTs one campaign claim; returns the credited amount the answer reports (0 when absent).
async fn claim_one(
    client: &reqwest::Client,
    base: &str,
    campaign_id: &str,
    token: &str,
) -> Result<f64, String> {
    let mut url = url::Url::parse(base).map_err(|error| error.to_string())?;
    url.path_segments_mut()
        .map_err(|()| "unusable campaign URL".to_string())?
        .push(campaign_id)
        .push("claim");
    let payload = call(client, true, url.as_str(), token).await?;
    let got = payload.get("data").filter(|value| !value.is_null()).unwrap_or(&payload);
    let status = got.get("status").and_then(Value::as_str).unwrap_or("");
    if status != "CLAIMED" {
        return Err(format!("the claim answered {status:?}"));
    }
    Ok(got.pointer("/benefit/amount").and_then(Value::as_f64).unwrap_or(0.0))
}

/// One bearer-authenticated campaign request with a JSON answer.
async fn call(
    client: &reqwest::Client,
    post: bool,
    url: &str,
    token: &str,
) -> Result<Value, String> {
    let request = if post {
        client.post(url).json(&json!({}))
    } else {
        client.get(url)
    };
    let response = request
        .bearer_auth(token)
        .header("Accept", "application/json")
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|error| error.to_string())?;
    let status = response.status();
    let body = response.bytes().await.unwrap_or_default();
    if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
        return Err("qoder sign-in has expired — sign in again".into());
    }
    if !status.is_success() {
        let reply: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        let detail = [reply.pointer("/error/message"), reply.get("message")]
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::trim)
            .find(|message| !message.is_empty());
        return Err(match detail {
            Some(message) => format!("HTTP {}: {message}", status.as_u16()),
            None => format!("HTTP {}", status.as_u16()),
        });
    }
    serde_json::from_slice(&body).map_err(|error| error.to_string())
}

fn unix_time(timestamp: f64) -> DateTime<Utc> {
    let millis = if timestamp > 1e12 {
        timestamp as i64
    } else {
        (timestamp * 1000.0) as i64
    };
    DateTime::from_timestamp_millis(millis).unwrap_or(DateTime::<Utc>::UNIX_EPOCH)
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use axum::{extract::Request, http::Method};

    use super::*;

    const PATH: &str = "/sash/api/v1/me/campaigns";

    async fn serve(app: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}{PATH}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        base
    }

    fn campaigns(status: &str, amount: i64) -> String {
        let now = Utc::now().timestamp();
        format!(
            r#"{{"campaigns":[{{"campaignId":"c1","actionType":"CLAIM_BENEFIT","claimStatus":"{status}","startAt":{},"endAt":{},"benefit":{{"amount":{amount}}}}}]}}"#,
            now - 3600,
            now + 3600
        )
    }

    #[tokio::test]
    // go: internal/qodercheckin/checkin_test.go::TestQoderCheckinSiteIsolation
    async fn each_qoder_site_is_checked_in_and_stored_separately() {
        let claims = Arc::new(AtomicUsize::new(0));
        let counter = claims.clone();
        let list = campaigns("CLAIMABLE", 50);
        let base = serve(Router::new().fallback(move |request: Request| {
            let (counter, list) = (counter.clone(), list.clone());
            async move {
                if request.method() == Method::POST {
                    counter.fetch_add(1, Ordering::SeqCst);
                    return r#"{"status":"CLAIMED","benefit":{"amount":50}}"#.to_owned();
                }
                list
            }
        }))
        .await;
        let dir = tempfile::tempdir().unwrap();
        let ledger = CheckinLedger::open(dir.path().join("qoder-checkin.json"));
        let client = reqwest::Client::new();
        assert_ne!(campaign_url("qoder"), campaign_url("qoder-cn"));
        for provider in ["qoder", "qoder-cn"] {
            let result = check_at(
                &client,
                &ledger,
                Some(base.as_str()),
                provider,
                &format!("id-{provider}"),
                "",
                &format!("dt-{provider}"),
            )
            .await;
            assert_eq!(result.outcome, "claimed", "{provider}: {:?}", result.message);
        }
        assert_eq!(ledger.results().len(), 2, "one result per site");
        assert_eq!(claims.load(Ordering::SeqCst), 2, "one claim per site");
    }

    #[tokio::test]
    // go: internal/qodercheckin/checkin_test.go::TestQoderCheckinExpiredSignIn
    async fn expired_qoder_sign_in_is_reported_as_failed() {
        let base = serve(Router::new().fallback(|| async {
            (StatusCode::UNAUTHORIZED, r#"{"error":{"message":"expired"}}"#)
        }))
        .await;
        let dir = tempfile::tempdir().unwrap();
        let ledger = CheckinLedger::open(dir.path().join("qoder-checkin.json"));
        let result = check_at(&reqwest::Client::new(), &ledger, Some(base.as_str()), "qoder", "x", "", "dead").await;
        assert_eq!(result.outcome, "failed");
        assert!(result.message.unwrap().contains("sign-in has expired"));
    }

    #[tokio::test]
    // go: internal/qodercheckin/checkin_test.go::TestQoderCheckinLedgerSurvivesRestart
    async fn qoder_ledger_survives_restart_and_skips_claimed_campaign() {
        let claims = Arc::new(AtomicUsize::new(0));
        let counter = claims.clone();
        let list = campaigns("CLAIMED", 100);
        let base = serve(Router::new().fallback(move |request: Request| {
            let (counter, list) = (counter.clone(), list.clone());
            async move {
                if request.method() == Method::POST {
                    counter.fetch_add(1, Ordering::SeqCst);
                }
                list
            }
        }))
        .await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("qoder-checkin.json");
        let client = reqwest::Client::new();
        check_at(&client, &CheckinLedger::open(&path), Some(base.as_str()), "qoder", "x", "acct", "token").await;
        assert_eq!(claims.load(Ordering::SeqCst), 0, "claim must not be sent for an already-claimed campaign");
        let reopened = CheckinLedger::open(&path).results();
        assert_eq!(reopened.len(), 1);
        assert_eq!(reopened["x"].outcome, "done");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert!(mode == 0o600 || mode == 0o644, "ledger mode = {mode:o}");
        }
    }

    #[test]
    // go: internal/qodercheckin/checkin_test.go::TestQoderTeamCampaignURL
    fn qoder_team_checks_in_against_the_cn_host() {
        assert_eq!(
            campaign_url("qoder-team"),
            Some("https://openapi.qoder.com.cn/sash/api/v1/me/campaigns"),
            "qoder-team needs its own campaign URL or its accounts are skipped"
        );
        assert_ne!(campaign_url("qoder-team"), campaign_url("qoder"));
    }

    #[tokio::test]
    // go: internal/qodercheckin/checkin_test.go::TestQoderCheckinRejectsUnknownProvider
    async fn unknown_qoder_provider_is_rejected_without_a_request() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = CheckinLedger::open(dir.path().join("qoder-checkin.json"));
        assert_eq!(campaign_url("qoder-unknown"), None);
        let result = check_at(
            &reqwest::Client::new(),
            &ledger,
            campaign_url("qoder-unknown"),
            "qoder-unknown",
            "x",
            "",
            "t",
        )
        .await;
        assert_eq!(result.outcome, "failed");
        assert_eq!(result.message.as_deref(), Some("missing token or account id"));
    }
}
