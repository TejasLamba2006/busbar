use std::time::Duration;

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    routing::post,
};
use chrono::Utc;
use md5::{Digest, Md5};
use serde::Deserialize;
use serde_json::{Value, json};

use super::checkin_ledger::{CheckinLedger, CheckinResult};
use crate::{
    ApiState,
    usage::credentials::{Credentials, run_usage_refresh},
};

const ORIGIN: &str = "https://autoglm-api.autoglm.ai";
const APP_ID: &str = "100003";
const APP_KEY: &str = "38d2391985e2369a5fb8227d8e6cd5e5";
const SOURCE_ID: &str = "autoclaw";

#[derive(Deserialize)]
struct CardEnvelope {
    #[serde(default)]
    code: i64,
    data: Option<Card>,
}
#[derive(Deserialize)]
struct Card {
    #[serde(default)]
    card_visible: bool,
    #[serde(default)]
    claim_status: String,
    #[serde(default)]
    total_claimable_amount: f64,
    #[serde(default)]
    claimed_amount: f64,
    daily: Option<Daily>,
}
#[derive(Deserialize)]
struct Daily {
    #[serde(default)]
    amount: f64,
}

pub(super) fn routes() -> Router<ApiState> {
    Router::new().route("/api/autoclaw/checkins/{connectionId}", post(claim))
}

struct Account {
    id: String,
    name: String,
    token: String,
    device_id: String,
    app_key: String,
}

fn account_from_connection(connection: &busbar_db::repo::ProviderConnection) -> Account {
    let data = serde_json::from_str(&connection.data).unwrap_or(Value::Null);
    account_from_data(&connection.id, &connection_name(connection), &data)
}

fn account_from_data(id: &str, name: &str, data: &Value) -> Account {
    let mut account = Account {
        id: id.to_owned(),
        name: name.to_owned(),
        token: String::new(),
        device_id: String::new(),
        app_key: String::new(),
    };
    account.token = data
        .get("accessToken")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned();
    let parts: Vec<_> = data
        .get("apiKey")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .splitn(3, '|')
        .collect();
    if let Some(device_id) = parts.get(1) {
        account.device_id = device_id.trim().to_owned();
    }
    if let Some(app_key) = parts.get(2) {
        account.app_key = app_key.trim().to_owned();
    }
    if let Some(device_id) = data
        .pointer("/providerSpecificData/deviceId")
        .or_else(|| data.pointer("/providerSpecificData/device_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        account.device_id = device_id.to_owned();
    }
    account
}

pub(super) async fn perform(
    state: &ApiState,
    id: &str,
    account_name: &str,
    data: &Value,
) -> CheckinResult {
    perform_at(state, ORIGIN, id, account_name, data).await
}

/// A failed pass and the HTTP status that decided it, so a 401/403 can spend one refresh.
struct Failure {
    status: u16,
    message: String,
}

fn failure(status: u16, message: impl Into<String>) -> Failure {
    Failure {
        status,
        message: message.into(),
    }
}

async fn perform_at(
    state: &ApiState,
    origin: &str,
    id: &str,
    account_name: &str,
    data: &Value,
) -> CheckinResult {
    let account = account_from_data(id, account_name, data);
    if account.token.is_empty() {
        return CheckinResult::failed("autoclaw", &account.name, &account.id, "not signed in");
    }
    let mut outcome = attempt(state, origin, &account, &account.token).await;
    if outcome
        .as_ref()
        .is_err_and(|failed| matches!(failed.status, 401 | 403))
    {
        match renewed(state, &account).await {
            Ok(Some(token)) => outcome = attempt(state, origin, &account, &token).await,
            Ok(None) => {}
            Err(message) => outcome = Err(failure(0, message)),
        }
    }
    match outcome {
        Ok(mut value) => {
            value.provider = "autoclaw".into();
            value.account = account.name;
            value.account_id = Some(account.id);
            value
        }
        Err(failed) => {
            CheckinResult::failed("autoclaw", &account.name, &account.id, failed.message)
        }
    }
}

/// One full pass for an access token: best-effort user-info trigger, card read, claim when
/// claimable, card re-read.
async fn attempt(
    state: &ApiState,
    origin: &str,
    account: &Account,
    access: &str,
) -> Result<CheckinResult, Failure> {
    let key = if account.app_key.trim().is_empty() {
        APP_KEY
    } else {
        &account.app_key
    };
    // Fire-and-forget like the desktop client: a dead token still fails the card read below.
    if !account.device_id.is_empty() {
        let _ = call(
            state,
            origin,
            "/userapi/v1/user-info",
            Some(json!({"source_id":SOURCE_ID,"device_id":account.device_id})),
            access,
            key,
        )
        .await;
    }
    let Some(card) = read_card(state, origin, access, key).await? else {
        return Ok(result("inactive", 0.0, None));
    };
    match card.claim_status {
        "claimed" => return Ok(result("done", card.claimed, None)),
        "processing" => return Ok(result("done", card.claimed, Some("claim processing".into()))),
        _ => {}
    }
    if card.claimable <= 0.0 && card.daily <= 0.0 {
        return Ok(result("ineligible", 0.0, None));
    }
    let (status, body) = call(
        state,
        origin,
        "/asset-operation/api/v1/checkin/claim",
        Some(json!({"client_request_id":request_id()})),
        access,
        key,
    )
    .await
    .map_err(|error| failure(0, format!("check-in claim: {error}")))?;
    let (outcome, mut credit) = evaluate_claim(body.as_ref(), status)
        .map_err(|message| failure(status, message))?;
    if outcome == "ineligible" || outcome == "done" {
        return Ok(result(outcome, credit, None));
    }
    // The settled card's amount wins; a failed re-read keeps the claim's own.
    if let Ok(Some(settled)) = read_card(state, origin, access, key).await
        && settled.claimed > 0.0
    {
        credit = settled.claimed;
    }
    Ok(result(outcome, credit, None))
}

fn request_id() -> String {
    format!("{}-{}", Utc::now().timestamp_nanos_opt().unwrap_or_default(), Utc::now().timestamp())
}

/// The fields the claim decision needs from one card read.
struct CheckinCard {
    claim_status: &'static str,
    claimable: f64,
    claimed: f64,
    daily: f64,
}

/// A hidden card is no card; an unknown `claim_status` is unclaimed.
fn parse_card(data: Option<&Card>) -> Option<CheckinCard> {
    let data = data.filter(|card| card.card_visible)?;
    Some(CheckinCard {
        claim_status: match data.claim_status.as_str() {
            "claimed" => "claimed",
            "processing" => "processing",
            _ => "unclaimed",
        },
        claimable: data.total_claimable_amount,
        claimed: data.claimed_amount,
        daily: data.daily.as_ref().map_or(0.0, |daily| daily.amount),
    })
}

async fn read_card(
    state: &ApiState,
    origin: &str,
    access: &str,
    key: &str,
) -> Result<Option<CheckinCard>, Failure> {
    let (status, body) = call(state, origin, "/asset-operation/api/v1/checkin/card", None, access, key)
        .await
        .map_err(|error| failure(0, format!("check-in status: {error}")))?;
    if !(200..300).contains(&status) {
        return Err(failure(status, format!("check-in status: HTTP {status}")));
    }
    let envelope: CardEnvelope = body
        .and_then(|value| serde_json::from_value(value).ok())
        .ok_or_else(|| failure(status, "check-in status: malformed reply"))?;
    let Some(data) = envelope.data.as_ref() else {
        return Err(failure(status, "check-in status: no card in the reply"));
    };
    match envelope.code {
        41004 => Err(failure(401, "check-in status: not signed in")),
        0 => Ok(parse_card(Some(data))),
        code => Err(failure(status, format!("check-in status: code {code}"))),
    }
}

/// Reads the claim answer: code 0 with `data.result` success/partial_success claimed now, the
/// 6503xx codes mapped the way the desktop client maps them.
fn evaluate_claim(body: Option<&Value>, status: u16) -> Result<(&'static str, f64), String> {
    let Some(body) = body.filter(|_| !matches!(status, 401 | 403)) else {
        return Err(format!("check-in claim: HTTP {status}"));
    };
    let data = body.get("data").unwrap_or(&Value::Null);
    let amount = |value: &Value| value.get("claimed_amount").and_then(Value::as_f64).unwrap_or(0.0);
    match body.get("code").and_then(Value::as_i64).unwrap_or(-1) {
        0 if matches!(
            data.get("result").and_then(Value::as_str),
            Some("success" | "partial_success")
        ) =>
        {
            Ok(("claimed", amount(data)))
        }
        0 => Err("check-in claim: malformed reply".into()),
        650304 => Ok(("done", amount(data))),
        650301 | 650303 => Ok(("ineligible", 0.0)),
        650302 => Ok(("done", 0.0)),
        _ => Err(format!(
            "check-in claim: code {}",
            body.get("code").map_or_else(|| "<nil>".to_owned(), |code| code.to_string())
        )),
    }
}

/// One guarded refresh of the stored connection: the new access token, or `None` when there was
/// nothing to refresh with (no row, no refresh token, parked grant). The rotated pair lands in the
/// executor's `refreshToken|deviceId|appKey` apiKey form so the next chat turn spends the new token.
async fn renewed(state: &ApiState, account: &Account) -> Result<Option<String>, String> {
    if account.id.is_empty() {
        return Ok(None);
    }
    let Some(connection) = state
        .repo
        .get_provider_connection_by_id(&account.id)
        .ok()
        .flatten()
    else {
        return Ok(None);
    };
    let mut raw: serde_json::Map<String, Value> =
        serde_json::from_str(&connection.data).unwrap_or_default();
    let stored = account_from_connection(&connection);
    // Older rows carry the pair only inside apiKey.
    if raw
        .get("refreshToken")
        .and_then(Value::as_str)
        .is_none_or(|token| token.trim().is_empty())
    {
        let pair = raw.get("apiKey").and_then(Value::as_str).unwrap_or_default();
        let refresh = pair.split('|').next().unwrap_or_default().trim().to_owned();
        if !refresh.is_empty() {
            raw.insert("refreshToken".into(), Value::String(refresh.clone()));
            let _ = state.repo.edit_connection_data(&account.id, |data| {
                let missing = data
                    .get("refreshToken")
                    .and_then(Value::as_str)
                    .is_none_or(|token| token.trim().is_empty());
                if missing {
                    data.insert("refreshToken".into(), Value::String(refresh));
                }
                missing
            });
        }
    }
    let mut credentials = Credentials::new(&connection.provider, raw);
    let outcome = run_usage_refresh(state, &connection, &mut credentials).await;
    if let Some(message) = outcome.error {
        return Err(format!("autoclawcheckin: refresh: {message}"));
    }
    if !outcome.refreshed {
        return Ok(None);
    }
    let row = credentials.raw;
    let device = if account.device_id.is_empty() { stored.device_id } else { account.device_id.clone() };
    let key = [account.app_key.as_str(), stored.app_key.as_str(), APP_KEY]
        .into_iter()
        .find(|key| !key.is_empty())
        .unwrap_or(APP_KEY);
    let rotated = row.get("refreshToken").and_then(Value::as_str).unwrap_or_default();
    let bare = rotated.trim_start_matches("Bearer ");
    if !bare.is_empty() {
        let _ = state.repo.edit_connection_data(&account.id, |data| {
            // A refresh since this one owns the row now.
            let ours = data.get("refreshToken").and_then(Value::as_str) == Some(rotated);
            if ours {
                data.insert("apiKey".into(), Value::String(format!("{bare}|{device}|{key}")));
                data.insert("refreshToken".into(), Value::String(bare.to_owned()));
            }
            ours
        });
    }
    let token = row
        .get("accessToken")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    Ok((!token.is_empty()).then_some(token))
}

fn connection_name(connection: &busbar_db::repo::ProviderConnection) -> String {
    connection
        .name
        .as_deref()
        .filter(|name| !name.trim().is_empty())
        .or_else(|| {
            connection
                .email
                .as_deref()
                .filter(|email| !email.trim().is_empty())
        })
        .map(str::trim)
        .unwrap_or(&connection.id)
        .to_owned()
}

pub(super) async fn claim(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let connection = match state.repo.get_provider_connection_by_id(&id) {
        Ok(Some(value)) => value,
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
    if connection.provider != "autoclaw" {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"not an AutoClaw connection"})),
        )
            .into_response();
    }
    if connection.auth_type != "oauth" {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"check-in needs an OAuth sign-in"})),
        )
            .into_response();
    }
    let data: Value = serde_json::from_str(&connection.data).unwrap_or(Value::Null);
    if data
        .get("accessToken")
        .and_then(Value::as_str)
        .is_none_or(|token| token.trim().is_empty())
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"not signed in"})),
        )
            .into_response();
    }
    let account = account_from_connection(&connection);
    let outcome = perform(&state, &account.id, &account.name, &data).await;
    let _ = CheckinLedger::open(state.config.data_dir.join("autoclaw-checkin.json"))
        .record(outcome.clone());
    (StatusCode::OK, Json(outcome)).into_response()
}
fn result(outcome: &str, credit: f64, message: Option<String>) -> CheckinResult {
    CheckinResult {
        outcome: outcome.into(),
        message,
        credit,
        streak: 0,
        valid_until: None,
        checked_at: Utc::now(),
        provider: "autoclaw".into(),
        account: String::new(),
        account_id: None,
    }
}
/// One signed call: the HTTP status and the JSON body (`None` when it is not JSON). Only a
/// transport failure is an `Err`; a refusal status is the caller's to read.
async fn call(
    state: &ApiState,
    origin: &str,
    path: &str,
    body: Option<Value>,
    token: &str,
    key: &str,
) -> Result<(u16, Option<Value>), String> {
    let timestamp = Utc::now().timestamp().to_string();
    let signature = format!(
        "{:x}",
        Md5::digest(format!("{APP_ID}&{timestamp}&{key}").as_bytes())
    );
    let mut builder = if let Some(body) = body {
        state.http.post(format!("{origin}{path}")).json(&body)
    } else {
        state.http.get(format!("{origin}{path}"))
    };
    let authorization = if token.trim().starts_with("Bearer ") {
        token.to_owned()
    } else {
        format!("Bearer {token}")
    };
    builder=builder.header("Authorization",authorization).header("X-Request-ID",request_id()).header("Accept","application/json").header("User-Agent","Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0 Safari/537.36").header("X-Auth-Appid",APP_ID).header("X-Auth-TimeStamp",timestamp).header("X-Auth-Sign",signature).header("X-Product",SOURCE_ID).header("X-Version","2.6.1").header("X-Tm","win").header("X-Lang","zh-CN").timeout(Duration::from_secs(20));
    let response = builder.send().await.map_err(|error| error.to_string())?;
    let status = response.status().as_u16();
    let bytes = response.bytes().await.map_err(|error| error.to_string())?;
    Ok((status, serde_json::from_slice(&bytes).ok()))
}

#[cfg(test)]
mod api1_tests {
    use super::*;

    #[test]
    // go: internal/autoclawcheckin/checkin_test.go::TestAccountFromConnection
    fn account_from_connection_uses_credentials_and_fallbacks() {
        let mut connection = busbar_db::repo::ProviderConnection {
            id: "c1".into(),
            provider: "autoclaw".into(),
            auth_type: "oauth".into(),
            name: Some(" acct ".into()),
            email: Some("a@b.c".into()),
            priority: None,
            is_active: 1,
            data: r#"{"accessToken":" at ","apiKey":"rt|dev-1|appkey-1","providerSpecificData":{"deviceId":"dev-9"}}"#.into(),
            last_used_at: None,
            consecutive_use_count: None,
            expires_at: None,
            expiry_type: None,
            alert_days: None,
            last_checked: None,
            note: None,
            created_at: String::new(),
            updated_at: String::new(),
            extra: Default::default(),
        };
        let account = account_from_connection(&connection);
        assert_eq!(
            (
                account.token.as_str(),
                account.device_id.as_str(),
                account.app_key.as_str(),
                account.name.as_str()
            ),
            ("at", "dev-9", "appkey-1", "acct")
        );
        connection.data = r#"{"accessToken":"at","apiKey":"rt|dev-2|key-2"}"#.into();
        let fallback = account_from_connection(&connection);
        assert_eq!(
            (fallback.device_id.as_str(), fallback.app_key.as_str()),
            ("dev-2", "key-2")
        );
        connection.data = "{}".into();
        assert_eq!(account_from_connection(&connection).token, "");
        connection.name = Some("  ".into());
        assert_eq!(account_from_connection(&connection).name, "a@b.c");
    }
}

#[cfg(test)]
mod go_checkin_tests {
    use std::sync::{Arc, Mutex};

    use axum::{body::to_bytes, extract::Request, response::IntoResponse};

    use super::*;

    #[derive(Default)]
    struct Seen {
        user_info: usize,
        card_reads: usize,
        claims: usize,
        sign: String,
        device: String,
        card_without_request_id: bool,
        claim_without_client_id: bool,
    }

    fn card_json(status: &str, claimed: f64, claimable: f64) -> Value {
        json!({"code":0,"data":{"biz_date":"2026-12-13","card_visible":true,"claim_status":status,
            "total_claimable_amount":claimable,"claimed_amount":claimed,"daily":{"amount":200.0}}})
    }

    /// Serves `answer(path, card_read_number, authorization)` for every request and records what
    /// the check-in sent.
    async fn serve(
        answer: impl Fn(&str, usize, &str) -> (u16, Value) + Send + Sync + 'static,
    ) -> (String, Arc<Mutex<Seen>>) {
        let seen = Arc::new(Mutex::new(Seen::default()));
        let shared = seen.clone();
        let answer = Arc::new(answer);
        let app = Router::new().fallback(move |request: Request| {
            let seen = shared.clone();
            let answer = answer.clone();
            async move {
                let path = request.uri().path().to_owned();
                let headers = request.headers().clone();
                let bytes = to_bytes(request.into_body(), usize::MAX).await.unwrap();
                let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                let header = |name: &str| {
                    headers
                        .get(name)
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or_default()
                        .to_owned()
                };
                let reads = {
                    let mut seen = seen.lock().unwrap();
                    match path.as_str() {
                        "/userapi/v1/user-info" => {
                            seen.user_info += 1;
                            seen.sign = header("x-auth-sign");
                            seen.device = body["device_id"].as_str().unwrap_or_default().to_owned();
                        }
                        "/asset-operation/api/v1/checkin/card" => {
                            seen.card_reads += 1;
                            seen.card_without_request_id |= header("x-request-id").is_empty();
                        }
                        "/asset-operation/api/v1/checkin/claim" => {
                            seen.claims += 1;
                            seen.claim_without_client_id |=
                                body["client_request_id"].as_str().unwrap_or_default().is_empty();
                        }
                        _ => {}
                    }
                    seen.card_reads
                };
                let (status, reply) = answer(&path, reads, &header("authorization"));
                (StatusCode::from_u16(status).unwrap(), Json(reply)).into_response()
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(listener, app).await.ok();
        });
        (origin, seen)
    }

    fn account_data() -> Value {
        json!({"accessToken":"Bearer tok-test","apiKey":"rt-old|dev-1|key-1"})
    }

    async fn check(origin: &str) -> CheckinResult {
        let (_file, state) = crate::providers::tests::test_state();
        perform_at(&state, origin, "c1", "backupheva@gmail.com", &account_data()).await
    }

    // go: internal/handlers/dashboard/autoclaw_checkin_test.go::TestAutoClawCheckinClaimsUnclaimedCard
    #[tokio::test]
    async fn checkin_claims_unclaimed_card() {
        let (origin, seen) = serve(|path, reads, _| match path {
            "/asset-operation/api/v1/checkin/card" if reads == 1 => (200, card_json("unclaimed", 0.0, 200.0)),
            "/asset-operation/api/v1/checkin/card" => (200, card_json("claimed", 200.0, 0.0)),
            "/asset-operation/api/v1/checkin/claim" => (
                200,
                json!({"code":0,"data":{"result":"success","claimed_amount":200.0,"biz_date":"2026-12-13"}}),
            ),
            _ => (200, json!({"code":0,"data":{}})),
        })
        .await;
        let res = check(&origin).await;
        assert_eq!((res.outcome.as_str(), res.credit), ("claimed", 200.0), "{:?}", res.message);
        let seen = seen.lock().unwrap();
        assert_eq!((seen.user_info, seen.claims, seen.card_reads), (1, 1, 2));
        assert!(!seen.sign.is_empty(), "user-info carried no X-Auth-Sign");
        assert_eq!(seen.device, "dev-1");
        assert!(!seen.card_without_request_id, "card read missing X-Request-ID");
        assert!(!seen.claim_without_client_id, "claim missing client_request_id");
    }

    // go: internal/handlers/dashboard/autoclaw_checkin_test.go::TestAutoClawCheckinAlreadyClaimedSkipsClaim
    #[tokio::test]
    async fn checkin_already_claimed_skips_claim() {
        let (origin, seen) = serve(|path, _, _| match path {
            "/asset-operation/api/v1/checkin/card" => (200, card_json("claimed", 200.0, 0.0)),
            _ => (200, json!({"code":0})),
        })
        .await;
        let res = check(&origin).await;
        assert_eq!((res.outcome.as_str(), res.credit), ("done", 200.0));
        assert_eq!(seen.lock().unwrap().claims, 0);
    }

    // go: internal/handlers/dashboard/autoclaw_checkin_test.go::TestAutoClawCheckinHiddenCardIsInactive
    #[tokio::test]
    async fn checkin_hidden_card_is_inactive() {
        let (origin, seen) = serve(|path, _, _| match path {
            "/asset-operation/api/v1/checkin/card" => (
                200,
                json!({"code":0,"data":{"biz_date":"2026-12-13","card_visible":false,"claim_status":"unclaimed"}}),
            ),
            _ => (200, json!({"code":0})),
        })
        .await;
        let res = check(&origin).await;
        assert_eq!(res.outcome, "inactive");
        assert_eq!(seen.lock().unwrap().claims, 0);
    }

    // go: internal/handlers/dashboard/autoclaw_checkin_test.go::TestEvaluateAutoClawCheckinClaim
    #[test]
    fn evaluate_claim_maps_every_answer() {
        type Case = (&'static str, Option<Value>, u16, Option<(&'static str, f64)>);
        let cases: [Case; 9] = [
            ("success", Some(json!({"code":0,"data":{"result":"success","claimed_amount":200.0}})), 200, Some(("claimed", 200.0))),
            ("partial", Some(json!({"code":0,"data":{"result":"partial_success","claimed_amount":50.0}})), 200, Some(("claimed", 50.0))),
            ("already", Some(json!({"code":650304})), 200, Some(("done", 0.0))),
            ("not_eligible", Some(json!({"code":650301})), 200, Some(("ineligible", 0.0))),
            ("identity", Some(json!({"code":650303})), 200, Some(("ineligible", 0.0))),
            ("processing", Some(json!({"code":650302})), 200, Some(("done", 0.0))),
            ("unauth_code", Some(json!({"code":41004})), 200, None),
            ("http401", Some(json!({"code":0})), 401, None),
            ("nil_body", None, 200, None),
        ];
        for (name, body, status, want) in cases {
            let got = evaluate_claim(body.as_ref(), status);
            match want {
                Some(want) => assert_eq!(got, Ok(want), "{name}"),
                None => assert!(got.is_err(), "{name}: {got:?}"),
            }
        }
    }

    // go: internal/handlers/dashboard/autoclaw_checkin_test.go::TestParseAutoClawCard
    #[test]
    fn parse_card_hides_hidden_and_normalises_status() {
        assert!(parse_card(None).is_none(), "nil data should parse to no card");
        let card = |visible: bool, status: &str, claimable: f64| Card {
            card_visible: visible,
            claim_status: status.into(),
            total_claimable_amount: claimable,
            claimed_amount: 0.0,
            daily: None,
        };
        assert!(parse_card(Some(&card(false, "unclaimed", 0.0))).is_none(), "hidden card should parse to no card");
        let parsed = parse_card(Some(&card(true, "weird", 200.0))).unwrap();
        assert_eq!(parsed.claim_status, "unclaimed");
    }

    struct RotatingRefresher {
        calls: std::sync::atomic::AtomicUsize,
    }

    #[async_trait::async_trait]
    impl busbar_auth::token_refresh::TokenRefresher for RotatingRefresher {
        async fn refresh(
            &self,
            _provider: &str,
            _connection: &serde_json::Map<String, Value>,
        ) -> Result<busbar_auth::token_refresh::RefreshedToken, busbar_core::Error> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(busbar_auth::token_refresh::RefreshedToken {
                access_token: "Bearer tok-new".into(),
                refresh_token: Some("rt-new".into()),
                expires_at: Some(Utc::now().timestamp() + 72000),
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

    // go: internal/handlers/dashboard/autoclaw_checkin_test.go::TestAutoClawCheckinRefreshesOn401
    #[tokio::test]
    async fn checkin_refreshes_on_401_and_stores_triple() {
        let (_file, mut state) = crate::providers::tests::test_state();
        let stored = json!({"accessToken":"Bearer tok-stale","apiKey":"rt-old|dev-1|key-1","refreshToken":"rt-old","providerSpecificData":{"deviceId":"dev-1"}});
        let Value::Object(stored) = stored else { unreachable!() };
        state
            .repo
            .create_provider_connection("c1", "autoclaw", "oauth", "backupheva@gmail.com", None, &stored)
            .unwrap();
        let refresher = Arc::new(RotatingRefresher { calls: Default::default() });
        state.chat = state.chat.clone().with_token_refresher(refresher.clone());
        let (origin, seen) = serve(|path, _, authorization| match path {
            "/asset-operation/api/v1/checkin/card" if authorization == "Bearer tok-test" => {
                (401, json!({"code":41004}))
            }
            "/asset-operation/api/v1/checkin/card" => (200, card_json("claimed", 200.0, 0.0)),
            _ => (200, json!({"code":0})),
        })
        .await;
        let res = perform_at(&state, &origin, "c1", "backupheva@gmail.com", &account_data()).await;
        assert_eq!(res.outcome, "done", "{:?}", res.message);
        assert_eq!(refresher.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(seen.lock().unwrap().card_reads >= 2, "card read before and after the refresh");
        // The rotated pair must land in the executor's triple format.
        let saved = state.repo.get_provider_connection_by_id("c1").unwrap().unwrap().data;
        assert!(saved.contains(r#""rt-new|dev-1|key-1""#), "{saved}");
        assert!(saved.contains(r#""Bearer tok-new""#), "{saved}");
    }
}
