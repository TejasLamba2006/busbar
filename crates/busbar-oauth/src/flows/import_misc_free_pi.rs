use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
};
use busbar_api::ApiState;
use serde_json::{Map, Value, json};

use super::{connection_id, error, save};

#[cfg(test)]
#[path = "oauth_ports_free_pi_tests.rs"]
mod oauth_ports_tests;

const BASE: &str = busbar_providers::free_pi::ORIGIN;
const CONSENT_VERSION: &str = busbar_providers::free_pi::CONSENT_VERSION;
const PENDING_CAP: usize = 64;
/// Go `freePiPendingTTL`: a backstop against abandoned attempts, not a policy on how long a
/// user may take. The device code lives ~899s and a first GitHub sign-in with 2FA can outlast
/// it, so an entry normally lives the server's `expires_in` plus a minute of slack.
const PENDING_TTL: Duration = Duration::from_secs(20 * 60);
const CLIENT_VERSION_FLOOR: &str = busbar_providers::free_pi::CLIENT_VERSION;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const CONSENT_REQUIRED: &str = "consent_required";

/// Go `freePiAuthBaseURL`: tests point the auth surface at a loopback upstream.
#[derive(Clone)]
struct Ctx {
    state: ApiState,
    base: String,
}

struct PendingLogin {
    created: Instant,
    expires: Instant,
    /// Proof the start reply handed out; every poll echoes it.
    poll_secret: Option<String>,
    /// Browser "connect" sign-in rather than the GitHub device code.
    connect: bool,
}
static PENDING: LazyLock<Mutex<HashMap<String, PendingLogin>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn pending() -> std::sync::MutexGuard<'static, HashMap<String, PendingLogin>> {
    PENDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Go `freePiPendingStore`: records a login awaiting GitHub authorisation for `expires_in`
/// seconds (plus a minute of slack so a late poll still gets upstream's answer).
fn pending_store(session: &str, expires_in: u64) {
    let mut table = pending();
    let now = Instant::now();
    table.retain(|_, login| now <= login.expires);
    let lifetime = if expires_in > 0 {
        Duration::from_secs(expires_in) + Duration::from_secs(60)
    } else {
        PENDING_TTL
    };
    if table.len() >= PENDING_CAP
        && let Some(oldest) = table
            .iter()
            .min_by_key(|(_, login)| login.created)
            .map(|(key, _)| key.clone())
    {
        table.remove(&oldest);
    }
    table.insert(
        session.to_owned(),
        PendingLogin {
            created: now,
            expires: now + lifetime,
            poll_secret: None,
            connect: false,
        },
    );
}

fn pending_secret(session: &str, poll_secret: String, connect: bool) {
    if let Some(login) = pending().get_mut(session) {
        login.poll_secret = Some(poll_secret).filter(|secret| !secret.is_empty());
        login.connect = connect;
    }
}

/// Go `freePiPendingKnown`: whether this gateway started the session and it has not expired.
/// Unknown ids are refused rather than forwarded, so the endpoint cannot be used as a proxy
/// for login sessions it never opened.
fn pending_known(session: &str) -> bool {
    let mut table = pending();
    let Some(login) = table.get(session) else {
        return false;
    };
    let expired = Instant::now() > login.expires;
    if expired {
        table.remove(session);
    }
    !expired
}

const CONSENT_TEXT: &str = "free-pi — before you start\n\n  * Inference is free. Ads pay for it, and so does training.\n  * Ad cards render in the terminal UI. Some ads come from a third-party ad\n    provider (Gravity), which receives excerpts of your recent conversation\n    to pick a relevant ad.\n  * Gravity also keeps a session and visitor ID on your machine (in\n    ~/.free-pi) and receives usage events from free-pi to measure and\n    attribute ads.\n  * Your coding sessions (prompts, code, files, and model responses) are saved\n    as traces and used to train models. We may share or sell that data to\n    third parties. Once you accept, there is no opt-out, except where the law\n    gives you one.\n  * We do our best to remove personal information from traces before we store\n    them. We cannot promise it is perfectly clean.\n  * free-pi is in alpha and testing. There are no warranties or guarantees,\n    expressed or implied, and no guarantee of uptime.\n  * If GitHub email capture is enabled, we collect your GitHub email and may\n    use it to contact you about the service or product.\n  * free-pi-cli auto-updates itself when a new version is available. Disable\n    with FREEPI_NO_AUTO_UPDATE or {\"autoUpdate\":false} in ~/.free-pi/config.json.\n\nBy accepting you agree to the Terms of Service (https://freepi.ai/terms)\nand the Privacy Policy (https://freepi.ai/privacy).\n\nDecline and nothing is sent to the free-pi server.";

pub(super) fn routes(state: ApiState) -> Router {
    routes_at(state, BASE.to_owned())
}

fn routes_at(state: ApiState, base: String) -> Router {
    Router::new()
        .route("/api/oauth/free-pi/consent", get(consent))
        .route("/api/oauth/free-pi/initiate", post(initiate))
        .route("/api/oauth/free-pi/poll", post(poll))
        .route("/api/oauth/free-pi/session/reset", post(reset))
        .with_state(Ctx { state, base })
}

async fn consent() -> axum::response::Response {
    Json(json!({"provider":"free-pi","version":CONSENT_VERSION,"text":CONSENT_TEXT}))
        .into_response()
}

/// Go `io.LimitReader(r.Body, 1<<16)` followed by a lenient decode: a malformed body is the
/// zero value, which every caller here treats as "field absent".
fn lenient_body(body: &[u8]) -> Value {
    serde_json::from_slice(&body[..body.len().min(1 << 16)]).unwrap_or(Value::Null)
}

async fn initiate(State(ctx): State<Ctx>, body: Bytes) -> axum::response::Response {
    let request = lenient_body(&body);
    // The gate. No consent, no upstream call: not even the device-code request, so declining
    // leaves no trace on free-pi's side.
    if request.get("consentAccepted").and_then(Value::as_bool) != Some(true) {
        return error(
            StatusCode::BAD_REQUEST,
            "free-pi consent must be accepted explicitly before signing in; it covers training on your prompts and code",
        );
    }
    if let Some(version) = request
        .get("consentVersion")
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty() && *v != CONSENT_VERSION)
    {
        return error(
            StatusCode::BAD_REQUEST,
            format!(
                "stale consent version {version:?}; the current version is {CONSENT_VERSION:?} — reload and review it again"
            ),
        );
    }
    // Browser sign-in first (it records consent itself); the GitHub device code when it cannot
    // start, as free-pi-cli does.
    let device = match start_connect_flow(&ctx).await {
        Ok(device) => device,
        Err(connect_error) => {
            tracing::debug!(%connect_error, "free-pi browser sign-in unavailable, using the device code");
            let device = match start_device_flow(&ctx).await {
                Ok(device) => device,
                Err(message) => return error(StatusCode::BAD_GATEWAY, message),
            };
            if let Err(message) = submit_consent(&ctx, &device.session_id).await {
                return error(StatusCode::BAD_GATEWAY, message);
            }
            device
        }
    };
    pending_store(&device.session_id, device.expires_in);
    pending_secret(&device.session_id, device.poll_secret.clone(), device.connect);
    let mut result = json!({
        "sessionId": device.session_id,
        "userCode": device.user_code,
        "verificationUri": device.verification_uri,
        "interval": device.interval,
        "expiresIn": device.expires_in,
        "consentVersion": CONSENT_VERSION,
        "connect": device.connect,
    });
    // verification_uri_complete has the code pre-filled so the user just clicks Authorize.
    if !device.verification_uri_complete.is_empty() {
        result["verificationUriComplete"] = json!(device.verification_uri_complete);
    }
    Json(result).into_response()
}

async fn poll(State(ctx): State<Ctx>, body: Bytes) -> axum::response::Response {
    let request = lenient_body(&body);
    let Some(session) = request
        .get("sessionId")
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())
    else {
        return error(StatusCode::BAD_REQUEST, "sessionId is required");
    };
    if !pending_known(session) {
        // 410, not a bare 400: the client must tell "this attempt is dead, start again" from a
        // transient failure worth retrying, or the dashboard can only spin forever.
        return error(
            StatusCode::GONE,
            "this free-pi sign-in attempt expired or was never started here; start again",
        );
    }
    let (secret, connect) = pending()
        .get(session)
        .map(|login| (login.poll_secret.clone(), login.connect))
        .unwrap_or_default();
    let outcome = if connect {
        poll_connect(&ctx, session, secret.as_deref()).await
    } else {
        match poll_token(&ctx, session, secret.as_deref()).await {
            Ok(outcome) => outcome,
            Err(message) => return error(StatusCode::BAD_GATEWAY, message),
        }
    };
    match outcome.status {
        PollStatus::Granted => {
            pending().remove(session);
            save_connection(&ctx, &outcome.token).await
        }
        // The server has no record of consent for this session: a real state, not a transient
        // one, so it gets its own status instead of an endless poll.
        PollStatus::ConsentRequired => {
            pending().remove(session);
            Json(json!({"status":"consent_required","message":"free-pi did not record consent for this login; start again and accept the terms"})).into_response()
        }
        PollStatus::Pending => {
            Json(json!({"status":"pending","retryAfter":outcome.retry_after})).into_response()
        }
        PollStatus::Failed => {
            pending().remove(session);
            Json(json!({"status":"failed","message":outcome.message})).into_response()
        }
    }
}

async fn reset(State(ctx): State<Ctx>, body: Bytes) -> axum::response::Response {
    let request = lenient_body(&body);
    let Some(id) = request
        .get("connectionId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
    else {
        return error(StatusCode::BAD_REQUEST, "connectionId is required");
    };
    let connection = match ctx.state.repo.get_provider_connection_by_id(id) {
        Ok(Some(conn)) if conn.provider == "free-pi" => conn,
        _ => {
            return error(
                StatusCode::NOT_FOUND,
                format!("no free-pi connection with id {id}"),
            );
        }
    };
    // The device flow writes the credential under both apiKey and accessToken; a manually
    // created connection may carry only one.
    let data: Value = serde_json::from_str(&connection.data).unwrap_or(Value::Null);
    let token = ["apiKey", "accessToken"]
        .into_iter()
        .find_map(|key| {
            data.get(key)
                .and_then(Value::as_str)
                .filter(|token| !token.is_empty())
        })
        .unwrap_or_default();
    if token.is_empty() {
        return error(
            StatusCode::BAD_REQUEST,
            "connection has no free-pi credential",
        );
    }
    match post_upstream(&ctx, "/session/reset", None, Some(token)).await {
        Ok((200, raw)) => {
            let released = serde_json::from_slice::<Value>(&raw)
                .ok()
                .and_then(|body| body.get("released").and_then(Value::as_bool))
                .unwrap_or(false);
            Json(json!({"released":released})).into_response()
        }
        Ok((status, raw)) => error(
            StatusCode::BAD_GATEWAY,
            format!("session reset failed: HTTP {status}: {}", truncate_body(&raw)),
        ),
        Err(message) => error(StatusCode::BAD_GATEWAY, message),
    }
}

/// Go `truncateBody`: upstream prose for an error message, without a huge HTML page in it.
fn truncate_body(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    let text = text.trim();
    match text.char_indices().nth(200) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// The client of the sign-in calls: they refuse redirects (a credential never follows one).
fn auth_client() -> Result<reqwest::Client, String> {
    busbar_executor::egress::with_outbound_proxy(
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(busbar_providers::free_pi::USER_AGENT)
            .timeout(REQUEST_TIMEOUT),
    )
    .build()
    .map_err(|error| format!("sign-in client: {error}"))
}

/// Go `freePiPost`: a JSON POST whose non-2xx answer is reported through the status, because
/// every caller branches on it (403 consent_required is a normal outcome, not a failure).
async fn post_upstream(
    ctx: &Ctx,
    path: &str,
    payload: Option<&Value>,
    bearer: Option<&str>,
) -> Result<(u16, Vec<u8>), String> {
    let mut request = auth_client()?
        .post(format!("{}{path}", ctx.base))
        .header("Accept", "application/json");
    if let Some(payload) = payload {
        request = request.json(payload);
    } else {
        request = request.header("Content-Type", "application/json");
    }
    if let Some(token) = bearer {
        request = request.bearer_auth(token);
    }
    let response = request
        .send()
        .await
        .map_err(|error| format!("{path}: {error}"))?;
    let status = response.status().as_u16();
    let raw = response
        .bytes()
        .await
        .map_err(|error| format!("read {path} response: {error}"))?;
    Ok((status, raw[..raw.len().min(1 << 20)].to_vec()))
}

struct DeviceFlow {
    session_id: String,
    user_code: String,
    verification_uri: String,
    verification_uri_complete: String,
    interval: u64,
    expires_in: u64,
    poll_secret: String,
    connect: bool,
}

/// free-pi-cli's "connect this terminal" browser sign-in.
async fn start_connect_flow(ctx: &Ctx) -> Result<DeviceFlow, String> {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        other => busbar_providers::registry::node_platform_for(other),
    };
    let payload = json!({"consent_version":CONSENT_VERSION,"client":{"os":os,"cli_version":CLIENT_VERSION_FLOOR}});
    let response = auth_client()?
        .post(format!("{}/auth/connect/start", ctx.base))
        .header("Accept", "application/json")
        .header("x-freepi-signin-exp", "1")
        .json(&payload)
        .send()
        .await
        .map_err(|error| format!("/auth/connect/start: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("/auth/connect/start: HTTP {}", response.status().as_u16()));
    }
    let body: Value = response
        .json()
        .await
        .map_err(|error| format!("/auth/connect/start: {error}"))?;
    let text = |key: &str| body.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
    let (session_id, poll_secret, url) = (text("session_id"), text("poll_secret"), text("connect_url"));
    // The link is opened in the user's browser: only a plain https URL is accepted.
    let https = url.starts_with("https://") && url.len() > 8 && !url.contains(char::is_whitespace);
    if session_id.is_empty() || poll_secret.is_empty() || !https {
        return Err("/auth/connect/start returned an unexpected reply".into());
    }
    let number = |key: &str| body.get(key).and_then(Value::as_u64).unwrap_or(0);
    Ok(DeviceFlow {
        session_id,
        user_code: text("confirm_code"),
        verification_uri: url.clone(),
        verification_uri_complete: url,
        interval: match number("interval") {
            0 => 5,
            seconds => seconds,
        },
        expires_in: number("expires_in"),
        poll_secret,
        connect: true,
    })
}

/// Go `freePiStartDeviceFlow`.
async fn start_device_flow(ctx: &Ctx) -> Result<DeviceFlow, String> {
    let (status, raw) =
        post_upstream(ctx, "/auth/github/device", Some(&json!({"poll_secret":true})), None).await?;
    if status != 200 {
        return Err(format!("device flow start failed: HTTP {status}"));
    }
    let body: Value = serde_json::from_slice(&raw)
        .map_err(|error| format!("parse device flow response: {error}"))?;
    let text = |key: &str| {
        body.get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let number = |key: &str| {
        body.get(key)
            .and_then(Value::as_u64)
            .filter(|value| *value > 0)
            .unwrap_or(0)
    };
    let session_id = text("session_id");
    if session_id.is_empty() {
        return Err("device flow returned no session id".into());
    }
    Ok(DeviceFlow {
        session_id,
        user_code: text("user_code"),
        verification_uri: text("verification_uri"),
        verification_uri_complete: text("verification_uri_complete"),
        // The server's own cadence wins; 5s is the CLI's fallback for a reply that omits it.
        interval: match number("interval") {
            0 => 5,
            seconds => seconds,
        },
        expires_in: number("expires_in"),
        poll_secret: text("poll_secret"),
        connect: false,
    })
}

/// Go `freePiSubmitConsent`: records consent for one login session, only after the user accepted.
async fn submit_consent(ctx: &Ctx, session_id: &str) -> Result<(), String> {
    let payload = json!({"session_id":session_id,"consent_version":CONSENT_VERSION});
    let (status, raw) = post_upstream(ctx, "/auth/consent", Some(&payload), None).await?;
    if status != 200 {
        return Err(format!(
            "consent submission failed: HTTP {status}: {}",
            truncate_body(&raw)
        ));
    }
    Ok(())
}

/// Go `freePiPollStatus`: one POST /auth/token reply, classified.
#[derive(Debug, PartialEq)]
enum PollStatus {
    Pending,
    Granted,
    ConsentRequired,
    /// The attempt can never succeed (denied, expired, used, or an upgrade is demanded).
    Failed,
}

#[derive(Debug)]
struct PollOutcome {
    status: PollStatus,
    token: String,
    retry_after: i64,
    message: String,
}

fn outcome(status: PollStatus, retry_after: i64, message: impl Into<String>) -> PollOutcome {
    PollOutcome {
        status,
        token: String::new(),
        retry_after,
        message: message.into(),
    }
}

#[derive(serde::Deserialize, Default)]
struct PollBody {
    token: Option<String>,
    code: Option<String>,
    status: Option<String>,
    retry_after: Option<i64>,
    message: Option<String>,
}

fn session_payload(session: &str, secret: Option<&str>) -> Value {
    let mut payload = json!({"session_id":session});
    if let Some(secret) = secret {
        payload["poll_secret"] = json!(secret);
    }
    payload
}

/// One poll of the browser sign-in, classified as free-pi-cli does: a busy server or a dropped
/// connection keeps the attempt alive, an unknown 4xx ends it.
async fn poll_connect(ctx: &Ctx, session: &str, secret: Option<&str>) -> PollOutcome {
    let payload = session_payload(session, secret);
    let Ok((status, raw)) = post_upstream(ctx, "/auth/connect/poll", Some(&payload), None).await
    else {
        return outcome(PollStatus::Pending, 0, "");
    };
    let body: PollBody = serde_json::from_slice(&raw).unwrap_or_default();
    let code = body.code.as_deref().unwrap_or_default();
    let message = body.message.unwrap_or_default();
    if (200..300).contains(&status) {
        if let Some(token) = body.token.filter(|token| !token.is_empty()) {
            return PollOutcome {
                token,
                ..outcome(PollStatus::Granted, 0, "")
            };
        }
        if code == CONSENT_REQUIRED {
            return outcome(PollStatus::ConsentRequired, 0, message);
        }
        return outcome(PollStatus::Pending, body.retry_after.unwrap_or(0).max(0), message);
    }
    if status == 403 && code == CONSENT_REQUIRED {
        return outcome(PollStatus::ConsentRequired, 0, message);
    }
    let known = status == 410
        || matches!(code, "denied" | "access_denied" | "expired" | "upgrade_required" | "already_used")
        || message == "expired_token";
    if !known && (status >= 500 || status == 429) {
        return outcome(PollStatus::Pending, 0, "");
    }
    let message = if message.is_empty() {
        format!("free-pi sign-in failed: {}", if code.is_empty() { format!("HTTP {status}") } else { code.to_owned() })
    } else {
        message
    };
    outcome(PollStatus::Failed, 0, message)
}

/// Go `freePiPollToken`: one poll of POST /auth/token. Shapes observed against api.freepi.ai:
/// not authorised yet -> 200 `{"status":"pending"}`; no consent recorded -> 403
/// `{"code":"consent_required"}`; authorised -> 200 carrying a `token`. A body that will not
/// parse is an error, never "pending": the silent version of that mistake is an endless spinner.
async fn poll_token(ctx: &Ctx, session: &str, secret: Option<&str>) -> Result<PollOutcome, String> {
    let payload = session_payload(session, secret);
    let (status, raw) = post_upstream(ctx, "/auth/token", Some(&payload), None).await?;
    let body: PollBody = serde_json::from_slice(&raw).map_err(|_| {
        format!(
            "token poll: unparseable response: HTTP {status}: {}",
            truncate_body(&raw)
        )
    })?;
    // A token wins over any status wording, as free-pi-cli itself decides on the field's presence.
    if let Some(token) = body.token.filter(|token| !token.is_empty()) {
        return Ok(PollOutcome {
            token,
            ..outcome(PollStatus::Granted, 0, "")
        });
    }
    if body.code.as_deref() == Some(CONSENT_REQUIRED)
        || body.status.as_deref() == Some(CONSENT_REQUIRED)
        || status == 403
    {
        return Ok(outcome(PollStatus::ConsentRequired, 0, ""));
    }
    if status != 200 {
        return Err(format!(
            "token poll failed: HTTP {status}: {}",
            truncate_body(&raw)
        ));
    }
    Ok(outcome(PollStatus::Pending, body.retry_after.unwrap_or(0), ""))
}

/// Go `freePiFetchClientVersion`: the server's catalogue, best-effort (unauthenticated).
async fn fetch_client_version(ctx: &Ctx) -> Result<Value, String> {
    let response = ctx
        .state
        .http
        .get(format!("{}/client-version", ctx.base))
        .header("User-Agent", busbar_providers::free_pi::USER_AGENT)
        .timeout(Duration::from_secs(20))
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|error| error.to_string())?;
    if response.status() != StatusCode::OK {
        return Err(format!("client-version: HTTP {}", response.status().as_u16()));
    }
    let raw = response.bytes().await.map_err(|error| error.to_string())?;
    serde_json::from_slice(&raw[..raw.len().min(1 << 20)])
        .map_err(|error| format!("parse client-version: {error}"))
}

/// Go `saveFreePiConnection`: persists the connection a successful login produced. It stores
/// no session id: the executor derives one from the account identity, and a stored value would
/// be read back as an operator PIN that blocks session rotation.
async fn save_connection(ctx: &Ctx, token: &str) -> axum::response::Response {
    let state = &ctx.state;
    // Not fatal: the token is what matters, and the catalogue is re-derivable later.
    let catalogue = fetch_client_version(ctx).await.unwrap_or(Value::Null);
    let client_version = catalogue
        .get("latest")
        .and_then(Value::as_str)
        .filter(|latest| !latest.is_empty())
        .unwrap_or(CLIENT_VERSION_FLOOR);
    let mut specific = json!({
        "authMethod": "device_flow",
        "freePiClientVersion": client_version,
        "freePiConsentVersion": CONSENT_VERSION,
    });
    // models[].id is the value a request has to send; blanks never reach the dashboard.
    let models = catalogue
        .get("models")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|model| model.get("id").and_then(Value::as_str))
        .filter(|id| !id.is_empty())
        .collect::<Vec<_>>();
    if !models.is_empty() {
        specific["freePiModels"] = json!(models);
    }
    let id = connection_id("fp", token);
    let data = Map::from_iter([
        ("apiKey".into(), json!(token)),
        ("accessToken".into(), json!(token)),
        ("providerSpecificData".into(), specific),
    ]);
    let stored = match state.repo.get_provider_connection_by_id(&id) {
        Ok(Some(existing)) => state
            .repo
            .replace_provider_connection_payload(
                &id,
                &id,
                &serde_json::to_string(&data).unwrap_or_default(),
            )
            .and_then(|()| {
                if existing.is_active == 0 {
                    state.repo.set_connection_active(&id, true)
                } else {
                    Ok(())
                }
            })
            .map_err(|error| error.to_string()),
        _ => save(state, &id, "free-pi", &id, &data),
    };
    if let Err(message) = stored {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to save connection: {message}"),
        );
    }
    Json(json!({"status":"connected","connectionId":id})).into_response()
}
