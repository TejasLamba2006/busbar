use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::Engine as _;
use busbar_core::{Error, Result};
use bytes::Bytes;
use futures::StreamExt;
use http::HeaderMap;
use parking_lot::Mutex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::free_pi_version as version;
use crate::lease::{LEASE_SCOPE_FREE_PI_SESSION, LeaseGuard, LeaseStore, lease_key, lease_store};
use crate::{
    ByteStream, ExecBody, ExecMetrics, ExecRequest, ExecResponse, Executor, shared_http_pool,
};

const LEASE_TTL: Duration = Duration::from_secs(60);
const RESET_COOLDOWN: Duration = Duration::from_secs(3 * 60);
const COOLDOWN_ENTRIES: usize = 256;
const STRIPE_COUNT: usize = 64;
const TOKEN_EXPIRED_CODE: &str = "free_pi_token_expired";
const CODE_CONCURRENT_SESSION: &str = busbar_providers::free_pi::CODE_CONCURRENT_SESSION;
const AD_GATE_MESSAGE: &str = "Ads aren't showing for this account";
const CODE_ADS_REQUIRED: &str = "ads_required";
const OWNERSHIP_PREFIX: &str =
    "free-pi refused the request: this conversation belongs to another account";
const MAX_BODY_BYTES: usize = 64 << 20;
const PEEK_MAX_BYTES: usize = 64 << 10;
const PEEK_MAX_EVENTS: usize = 256;
const PEEK_CONTENT_BYTES: usize = 256;
const OWNERSHIP_MARKERS: [&str; 6] = [
    "another free-pi account",
    "belongs to another",
    "rotating accounts isn't allowed",
    "rotating accounts is not allowed",
    "account rotation is not allowed",
    "one account per person",
];

static PROCESS_EPOCH: LazyLock<String> = LazyLock::new(|| uuid::Uuid::new_v4().to_string());
/// Per-connection UUIDv7 session ids, matching free-pi-cli's `createSessionId()` which mints a
/// fresh random id per launch (not hash-derived). Rotated on 426 upgrade_required.
static SESSION_IDS: LazyLock<Mutex<HashMap<String, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static COOLDOWNS: LazyLock<Mutex<HashMap<String, Instant>>> =
    LazyLock::new(|| Mutex::new(HashMap::with_capacity(COOLDOWN_ENTRIES)));
static STRIPES: LazyLock<Vec<tokio::sync::Mutex<()>>> = LazyLock::new(|| {
    (0..STRIPE_COUNT)
        .map(|_| tokio::sync::Mutex::new(()))
        .collect()
});

pub struct FreePiExecutor {
    pub leases: Option<Arc<dyn LeaseStore>>,
}

impl Default for FreePiExecutor {
    fn default() -> Self {
        Self {
            leases: lease_store(),
        }
    }
}

#[derive(Clone)]
struct SessionState {
    account_key: String,
    session_id: String,
    client_version: String,
    auto_reset: bool,
    /// One id per request, kept across its retries (free-pi-cli `x-turn-id`).
    turn_id: String,
    ad_token: Option<String>,
}

/// A non-2xx upstream answer; reported to the caller exactly as served.
struct UpstreamFail {
    status: u16,
    headers: HeaderMap,
    body: Bytes,
}

impl UpstreamFail {
    fn into_response(self) -> ExecResponse {
        ExecResponse {
            status: self.status,
            headers: self.headers,
            body: ExecBody::Buffered(self.body),
            metrics: Arc::new(ExecMetrics::default()),
        }
    }
}

enum Attempt {
    Ok(reqwest::Response),
    Fail(UpstreamFail),
}

enum Recovery {
    Skipped,
    Resp(reqwest::Response),
    Fail(UpstreamFail),
}

struct Ctx<'a> {
    client: &'a crate::relay::EgressClient,
    req: &'a ExecRequest,
    base: &'a str,
}

struct ConversationOwnershipRefusal {
    status: u16,
    message: String,
}

enum Peek {
    Release(ByteStream),
    Refusal(ConversationOwnershipRefusal),
}

#[async_trait]
impl Executor for FreePiExecutor {
    async fn execute(&self, mut req: ExecRequest) -> Result<ExecResponse> {
        req.body = crate::client_wire::chat_body(&req)?;
        crate::openai_normalize::drop_rejected_temperature(&req.model, &mut req.body);
        if req.credential.is_empty() {
            return Err(Error::Unauthorized(
                "free-pi: access token is required".into(),
            ));
        }
        // A dead credential is terminal (free-pi has no refresh token): refuse before dialing.
        if free_pi_token_expired(&req.credential, unix_now()) {
            return Err(Error::Upstream {
                status: 401,
                body: expired_token_body(),
            });
        }
        let base = req
            .conn_data
            .get("baseUrl")
            .and_then(Value::as_str)
            .unwrap_or(&req.upstream.url)
            .to_owned();
        let client = shared_http_pool()
            .egress_client(req.proxy_url.as_deref(), "rustls", &base, &req.conn_data)
            .await?;
        let ctx = Ctx {
            client: &client,
            req: &req,
            base: &base,
        };
        let mut state = new_session_state(&req.credential, &req.conn_data);
        let manual = manual_client_version(&req.upstream.headers);
        state.client_version = if manual.is_empty() {
            version::resolve(&client, &state.client_version, Some(account(&req, &state))).await
        } else {
            manual
        };

        // Failing to acquire only means a sibling holds reset rights; never an error.
        let guard = self.acquire_lease(&state.account_key).await;
        let outcome = self.run(&ctx, &mut state).await;

        // A successful turn keeps the existing best-effort impression cadence.
        let spawn_impression = || {
            let token = req.credential.clone();
            let origin = free_pi_origin(&base);
            let client_version = state.client_version.clone();
            let session_id = state.session_id.clone();
            let turn_id = state.turn_id.clone();
            tokio::spawn(async move {
                let _ = register_ad(&token, &origin, &client_version, &session_id, &turn_id).await;
            });
        };

        match (outcome, guard) {
            (Ok(mut response), Some(guard)) => {
                if (200..300).contains(&response.status) && state.ad_token.is_none() {
                    spawn_impression();
                }
                if let ExecBody::Stream(stream) = response.body {
                    // The claim lives as long as the client is reading.
                    let held = async_stream::stream! {
                        let _guard = guard;
                        let mut stream = stream;
                        while let Some(item) = stream.next().await {
                            yield item;
                        }
                    };
                    response.body = ExecBody::Stream(Box::pin(held));
                } else {
                    guard.release().await;
                }
                Ok(response)
            }
            (outcome, Some(guard)) => {
                guard.release().await;
                outcome
            }
            (Ok(response), None) => {
                if (200..300).contains(&response.status) && state.ad_token.is_none() {
                    spawn_impression();
                }
                Ok(response)
            }
            (outcome, None) => outcome,
        }
    }
}

impl FreePiExecutor {
    async fn acquire_lease(&self, account_key: &str) -> Option<LeaseGuard> {
        let store = self.leases.clone()?;
        let key = lease_key(&[account_key]);
        let held = store
            .acquire_lease(LEASE_SCOPE_FREE_PI_SESSION, &key, &PROCESS_EPOCH, LEASE_TTL)
            .await
            .unwrap_or(true);
        held.then(|| {
            LeaseGuard::new(
                store,
                LEASE_SCOPE_FREE_PI_SESSION,
                key,
                PROCESS_EPOCH.clone(),
            )
        })
    }

    async fn run(&self, ctx: &Ctx<'_>, state: &mut SessionState) -> Result<ExecResponse> {
        let first = do_chat(ctx, state, &ctx.req.body).await?;
        let resp = match first {
            Attempt::Ok(resp) => resp,
            Attempt::Fail(fail) => match fail.status {
                426 => {
                    // client_outdated and upstream_required both resolve to the published latest.
                    let (code, _) = error_code(&fail.body);
                    match version_retry(ctx, state, &code).await {
                        Some(resp) => resp,
                        None => return Ok(fail.into_response()),
                    }
                }
                400 if names_version(&fail.body) => {
                    match version_retry(ctx, state, version::CODE_UPGRADE_REQUIRED).await {
                        Some(resp) => resp,
                        None => return Ok(fail.into_response()),
                    }
                }
                // Like free-pi-cli, a 409 is reported as is: no other session is reset.
                409 => return Ok(fail.into_response()),
                403 if is_ads_required(fail.status, &fail.body) => {
                    let origin = free_pi_origin(ctx.base);
                    let Some(token) = register_ad(
                        &ctx.req.credential,
                        &origin,
                        &state.client_version,
                        &state.session_id,
                        &state.turn_id,
                    )
                    .await
                    else {
                        return Ok(ads_required_fail(&fail.body).into_response());
                    };
                    state.ad_token = Some(token.clone());
                    let mut retry = state.clone();
                    retry.ad_token = Some(token);
                    match do_chat(ctx, &retry, &ctx.req.body).await? {
                        Attempt::Ok(response) => response,
                        Attempt::Fail(second) => {
                            note_ad_gate(&second);
                            return Ok(if is_ads_required(second.status, &second.body) {
                                ads_required_fail(&second.body)
                            } else {
                                second
                            }
                            .into_response());
                        }
                    }
                }
                _ => match self.session_rotate_retry(ctx, state, &fail).await {
                    Some(resp) => resp,
                    None => {
                        note_ad_gate(&fail);
                        return Ok(fail.into_response());
                    }
                },
            },
        };
        if ctx.req.stream {
            self.relay_stream(ctx, state, resp).await
        } else {
            self.relay_json(ctx, state, resp).await
        }
    }

    async fn relay_stream(
        &self,
        ctx: &Ctx<'_>,
        state: &SessionState,
        resp: reqwest::Response,
    ) -> Result<ExecResponse> {
        // A streamed refusal looks like a real answer until its zero-usage trailer, so the
        // stream is held back while nothing has reached the client.
        let status = resp.status().as_u16();
        let headers = resp.headers().clone();
        match peek_stream_for_ownership(upstream_stream(resp)).await? {
            Peek::Release(stream) => Ok(stream_response(ctx, status, headers, stream)),
            Peek::Refusal(refusal) => {
                let retried = match self.ownership_recovery(ctx, state).await? {
                    Recovery::Resp(resp) => resp,
                    Recovery::Fail(fail) => return Ok(fail.into_response()),
                    Recovery::Skipped => return Ok(upstream_failure(&refusal)),
                };
                let status = retried.status().as_u16();
                let headers = retried.headers().clone();
                match peek_stream_for_ownership(upstream_stream(retried)).await? {
                    Peek::Release(stream) => Ok(stream_response(ctx, status, headers, stream)),
                    Peek::Refusal(again) => {
                        tracing::warn!(
                            status = again.status,
                            message = %again.message,
                            "free-pi fresh session was also refused as a streamed ownership refusal"
                        );
                        Ok(upstream_failure(&again))
                    }
                }
            }
        }
    }

    async fn relay_json(
        &self,
        ctx: &Ctx<'_>,
        state: &SessionState,
        resp: reqwest::Response,
    ) -> Result<ExecResponse> {
        // The 200-body refusal can only be told apart by reading the body, and it must
        // happen before the notice reaches the client as an answer.
        let mut status = resp.status().as_u16();
        let mut headers = resp.headers().clone();
        let mut body = read_body(resp).await?;
        if let Some(refusal) = ownership_refusal_in_body(&body) {
            match self.ownership_recovery(ctx, state).await? {
                Recovery::Resp(retried) => {
                    status = retried.status().as_u16();
                    headers = retried.headers().clone();
                    body = read_body(retried).await?;
                    if let Some(again) = ownership_refusal_in_body(&body) {
                        tracing::warn!(
                            status = again.status,
                            message = %again.message,
                            "free-pi fresh session was also refused inside a 200 body"
                        );
                        return Ok(upstream_failure(&again));
                    }
                }
                Recovery::Fail(fail) => return Ok(fail.into_response()),
                Recovery::Skipped => {
                    tracing::warn!(
                        status = refusal.status,
                        message = %refusal.message,
                        "free-pi upstream refused inside a 200 body"
                    );
                    return Ok(upstream_failure(&refusal));
                }
            }
        }
        let metrics = Arc::new(ExecMetrics::default());
        metrics.mark_ttft(ctx.req.started);
        if let Ok(value) = serde_json::from_slice::<Value>(&body)
            && let Some(usage) = value.get("usage").filter(|usage| usage.is_object())
        {
            metrics.set_usage(busbar_translator::claude::parse_openai_usage(usage));
        }
        Ok(ExecResponse {
            status,
            headers,
            body: ExecBody::Buffered(body),
            metrics,
        })
    }

    /// Frees stale sessions once under the lease and cooldown gates, derives a fresh
    /// session, rebinds the forwarded `prompt_cache_key`, and replays once.
    async fn session_recovery(
        &self,
        ctx: &Ctx<'_>,
        state: &SessionState,
        code: &str,
    ) -> Result<Recovery> {
        if !state.auto_reset {
            tracing::debug!(account = %state.account_key, "free-pi auto-reset disabled; returning 409");
            return Ok(Recovery::Skipped);
        }
        if !self.reset_permitted(&state.account_key, code).await {
            return Ok(Recovery::Skipped);
        }
        self.reset_and_replay(ctx, state).await
    }

    async fn reset_and_replay(&self, ctx: &Ctx<'_>, state: &SessionState) -> Result<Recovery> {
        if let Err(error) = reset_session(ctx, &state.client_version).await {
            tracing::warn!(account = %state.account_key, %error, "free-pi session reset failed");
            return Ok(Recovery::Skipped);
        }
        let mut next = state.clone();
        next.session_id = rotate_free_pi_session_id(&ctx.req.credential);
        let body = rebind_prompt_cache_key(&ctx.req.body, &next.session_id);
        tracing::info!(
            account = %state.account_key, from = %state.session_id, to = %next.session_id,
            "free-pi retrying once on a fresh session after freeing stale sessions"
        );
        Ok(match do_chat(ctx, &next, &body).await? {
            Attempt::Ok(resp) => Recovery::Resp(resp),
            Attempt::Fail(fail) => Recovery::Fail(fail),
        })
    }

    /// The reset gate: lease ownership first, then cooldown. The stripe lock covers only
    /// the lease read, never the network call.
    async fn reset_permitted(&self, account_key: &str, code: &str) -> bool {
        let may_reset = {
            let _stripe = stripe(account_key).lock().await;
            self.may_reset(account_key).await
        };
        if !may_reset {
            tracing::warn!(account = %account_key, %code, "free-pi 409 while a sibling holds the session lease; not resetting");
            return false;
        }
        if !reset_allowed(account_key, Instant::now()) {
            tracing::warn!(account = %account_key, %code, "free-pi 409 inside the reset cooldown; not resetting again");
            return false;
        }
        true
    }

    async fn may_reset(&self, account_key: &str) -> bool {
        let Some(store) = &self.leases else {
            return true;
        };
        let holder = store
            .read_lease(LEASE_SCOPE_FREE_PI_SESSION, &lease_key(&[account_key]))
            .await
            .ok()
            .flatten()
            .map(|lease| lease.value)
            .unwrap_or_default();
        holder.is_empty() || holder == *PROCESS_EPOCH
    }

    /// Conversation-locked refusal: advance this account to a fresh session and replay once.
    async fn session_rotate_retry(
        &self,
        ctx: &Ctx<'_>,
        state: &SessionState,
        first: &UpstreamFail,
    ) -> Option<reqwest::Response> {
        if !is_conversation_locked(&first.body) {
            return None;
        }
        tracing::info!(account = %state.account_key, session = %state.session_id,
            "free-pi conversation locked by another account; recovering once on a fresh session");
        match self
            .session_recovery(ctx, state, CODE_CONCURRENT_SESSION)
            .await
        {
            Ok(Recovery::Resp(resp)) => Some(resp),
            Ok(Recovery::Fail(fail)) if is_conversation_locked(&fail.body) => {
                tracing::warn!(account = %state.account_key, "free-pi fresh session was also refused as conversation-locked");
                None
            }
            _ => None,
        }
    }

    /// Ownership refusal served inside a 200 body or stream: recover once on a fresh
    /// session, and once more when that session itself hits the concurrent-session cap.
    async fn ownership_recovery(&self, ctx: &Ctx<'_>, state: &SessionState) -> Result<Recovery> {
        tracing::info!(account = %state.account_key, session = %state.session_id,
            "free-pi conversation ownership refused inside a 200 body; recovering once on a fresh session");
        match self
            .session_recovery(ctx, state, CODE_CONCURRENT_SESSION)
            .await?
        {
            Recovery::Fail(fail)
                if fail.status == 409 && is_concurrent_session_code(&fail.body) =>
            {
                // The recovery already passed the lease and cooldown gates for this request.
                if !state.auto_reset {
                    return Ok(Recovery::Fail(fail));
                }
                Ok(match self.reset_and_replay(ctx, state).await? {
                    Recovery::Skipped => Recovery::Fail(fail),
                    other => other,
                })
            }
            other => Ok(other),
        }
    }
}

fn stream_response(
    ctx: &Ctx<'_>,
    status: u16,
    headers: HeaderMap,
    stream: ByteStream,
) -> ExecResponse {
    let metrics = Arc::new(ExecMetrics::default());
    let started = ctx.req.started;
    let out_metrics = metrics.clone();
    // The stream passes through untouched; the usage the upstream states in its trailer is
    // read off a copy so the request records what it spent.
    let mut parser = busbar_core::sse::SseParser::new();
    let output = stream.map(move |chunk| {
        if let Ok(bytes) = &chunk {
            out_metrics.mark_ttft(started);
            for event in parser.push(bytes) {
                if let Ok(value) = serde_json::from_str::<Value>(&event.data)
                    && let Some(usage) = value.get("usage").filter(|usage| usage.is_object())
                {
                    out_metrics.set_usage(busbar_translator::claude::parse_openai_usage(usage));
                }
            }
        }
        chunk
    });
    ExecResponse {
        status,
        headers,
        body: ExecBody::Stream(Box::pin(output)),
        metrics,
    }
}

fn upstream_failure(refusal: &ConversationOwnershipRefusal) -> ExecResponse {
    let body = json!({"error": {"message": refusal.message, "type": "upstream_error", "code": refusal.status}});
    UpstreamFail {
        status: refusal.status,
        headers: HeaderMap::new(),
        body: Bytes::from(body.to_string()),
    }
    .into_response()
}

pub(super) fn upstream_stream(resp: reqwest::Response) -> ByteStream {
    let timeout = crate::stall::resolve_stall_timeout();
    let mut stream = resp.bytes_stream();
    Box::pin(async_stream::try_stream! {
        while let Some(chunk) = crate::stall::next_chunk(&mut stream, timeout).await? {
            yield chunk;
        }
    })
}

async fn read_body(resp: reqwest::Response) -> Result<Bytes> {
    let mut stream = resp.bytes_stream();
    let mut out = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk =
            chunk.map_err(|error| Error::Transport(format!("read upstream response: {error}")))?;
        out.extend_from_slice(&chunk);
        if out.len() > MAX_BODY_BYTES {
            out.truncate(MAX_BODY_BYTES);
            break;
        }
    }
    Ok(out.into())
}

/// One upstream attempt with the free-pi header set. The per-account identity headers are
/// FreePi grants the free-unlimited tier only when the first system message starts with the
/// official pi preamble and carries the `<tools>`/`<rules>` markers.  The pi SDK injects this;
/// Busbar's clients (Claude Code, Cursor, etc.) do not, so prepend it.
const PI_CLIENT_PREFACE: &str = "You are an expert coding assistant operating inside pi, \
a coding agent harness. You help users by reading files, executing commands, editing code, \
and writing new files.";

fn ensure_pi_preamble(body: &Value) -> Value {
    let Some(messages) = body.get("messages").and_then(Value::as_array) else {
        return body.clone();
    };
    let first_system = messages
        .iter()
        .find(|m| m.get("role").and_then(Value::as_str) == Some("system"));
    let content = first_system
        .and_then(|m| m.get("content"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if content.starts_with(PI_CLIENT_PREFACE)
        && content.contains("<tools>")
        && content.contains("<rules>")
    {
        return body.clone();
    }
    let signature = format!("{PI_CLIENT_PREFACE}\n<tools>\n<rules>");
    let mut new_messages = vec![serde_json::json!({"role": "system", "content": signature})];
    new_messages.extend(messages.iter().cloned());
    let mut patched = body.clone();
    patched["messages"] = Value::Array(new_messages);
    patched
}

/// applied last so a stale operator override never resurrects the session a rotation replaced.
async fn do_chat(ctx: &Ctx<'_>, state: &SessionState, body: &Value) -> Result<Attempt> {
    let body = &ensure_pi_preamble(body);
    let mut headers = HeaderMap::new();
    insert_header(
        &mut headers,
        "authorization",
        &format!("Bearer {}", ctx.req.credential),
    )?;
    insert_header(&mut headers, "content-type", "application/json")?;
    for (name, value) in &ctx.req.upstream.headers {
        insert_header(&mut headers, name, value)?;
    }
    insert_header(&mut headers, "x-session-id", &state.session_id)?;
    insert_header(&mut headers, "x-client-version", &state.client_version)?;
    insert_header(
        &mut headers,
        "user-agent",
        &user_agent(&state.client_version),
    )?;
    insert_header(&mut headers, "x-turn-id", &state.turn_id)?;
    // No ad-context consent is ever given to Gravity from here.
    insert_header(&mut headers, "x-ad-context", "none")?;
    if let Some(token) = &state.ad_token {
        insert_header(&mut headers, "x-freepi-ad-token", token)?;
    }
    insert_header(&mut headers, "x-freepi-tool-errors", "v1:")?;
    if let Some(arm) = version::cost_arm(&state.account_key) {
        insert_header(&mut headers, "x-freepi-cost-exp", &arm)?;
    }
    if ctx.req.stream {
        insert_header(&mut headers, "accept", "text/event-stream")?;
    }
    let payload =
        serde_json::to_vec(body).map_err(|error| Error::bad_request(error.to_string()))?;
    let response = ctx
        .client
        .post(ctx.base)
        .headers(headers)
        .body(payload)
        .send()
        .await
        .map_err(|error| Error::Transport(error.to_string()))?;
    if response.status().is_success() {
        return Ok(Attempt::Ok(response));
    }
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let body = read_body(response).await?;
    if is_ads_required(status, &body) {
        return Ok(Attempt::Fail(ads_required_fail(&body)));
    }
    Ok(Attempt::Fail(UpstreamFail {
        status,
        headers,
        body,
    }))
}

fn user_agent(client_version: &str) -> String {
    format!("free-pi-cli/{client_version}")
}

/// Detect FreePi's ad gate so one automatic ad registration can retry the request.
pub fn is_ads_required(status: u16, body: &[u8]) -> bool {
    status == 403 && error_code(body).0 == CODE_ADS_REQUIRED
}

fn ads_required_fail(upstream: &[u8]) -> UpstreamFail {
    let (_, said) = error_code(upstream);
    let said = said.trim_end_matches('.');
    let said = if said.is_empty() {
        "free-pi requires an ad view"
    } else {
        said
    };
    let body = json!({"error": {
        "message": format!("{said}. Free Pi ad registration failed; try the request again."),
        "type": "upstream_error",
        "code": CODE_ADS_REQUIRED,
    }});
    UpstreamFail {
        status: 403,
        headers: HeaderMap::new(),
        body: Bytes::from(body.to_string()),
    }
}

fn insert_header(headers: &mut HeaderMap, name: &str, value: &str) -> Result<()> {
    let name = http::header::HeaderName::from_bytes(name.as_bytes())
        .map_err(|error| Error::bad_request(error.to_string()))?;
    let value = http::header::HeaderValue::from_str(value)
        .map_err(|error| Error::bad_request(error.to_string()))?;
    headers.insert(name, value);
    Ok(())
}

/// POST `/session/reset`: releases the caller's other sessions. `released:false` is success.
async fn reset_session(ctx: &Ctx<'_>, client_version: &str) -> std::result::Result<(), String> {
    let mut headers = HeaderMap::new();
    let insert = |headers: &mut HeaderMap, name: &str, value: &str| {
        insert_header(headers, name, value).map_err(|error| error.to_string())
    };
    insert(
        &mut headers,
        "authorization",
        &format!("Bearer {}", ctx.req.credential),
    )?;
    insert(&mut headers, "content-type", "application/json")?;
    for (name, value) in &ctx.req.upstream.headers {
        insert(&mut headers, name, value)?;
    }
    insert(&mut headers, "user-agent", &user_agent(client_version))?;
    let response = ctx
        .client
        .post(format!("{}/session/reset", free_pi_origin(ctx.base)))
        .headers(headers)
        .send()
        .await
        .map_err(|error| format!("reset request: {error}"))?;
    if response.status() != http::StatusCode::OK {
        return Err(format!("reset status {}", response.status().as_u16()));
    }
    Ok(())
}

/// 426 from either client-version gate: refresh the published feed, resolve the header
/// against it and retry exactly once. `None` means a retry cannot help.
async fn version_retry(
    ctx: &Ctx<'_>,
    state: &SessionState,
    code: &str,
) -> Option<reqwest::Response> {
    if !manual_client_version(&ctx.req.upstream.headers).is_empty() {
        tracing::warn!(account = %state.account_key, sent = %state.client_version, %code,
            "free-pi 426 with a manual x-client-version; not overriding it");
        return None;
    }
    if let Err(error) = version::refresh(ctx.client, Some(account(ctx.req, state))).await {
        tracing::warn!(account = %state.account_key, %code, %error, "free-pi client-version refresh failed after 426");
        return None;
    }
    let next = version::resolve(
        ctx.client,
        &state.client_version,
        Some(account(ctx.req, state)),
    )
    .await;
    if next == state.client_version && code != version::CODE_UPGRADE_REQUIRED {
        tracing::warn!(account = %state.account_key, sent = %state.client_version, %code,
            "free-pi 426 but the published version floor did not advance past what we sent");
        return None;
    }
    // The server may have blocklisted this session id; mint a fresh UUIDv7 like a new CLI launch.
    let fresh_session = rotate_free_pi_session_id(&ctx.req.credential);
    tracing::info!(account = %state.account_key, from = %state.client_version, to = %next,
        old_session = %state.session_id, new_session = %fresh_session, %code,
        "free-pi retrying once with the published client version and fresh session after 426");
    let mut retry = state.clone();
    retry.client_version = next;
    retry.session_id = fresh_session;
    match do_chat(ctx, &retry, &ctx.req.body).await {
        Ok(Attempt::Ok(resp)) => Some(resp),
        _ => None,
    }
}

fn account<'a>(req: &'a ExecRequest, state: &'a SessionState) -> version::Account<'a> {
    version::Account {
        token: &req.credential,
        key: &state.account_key,
    }
}

/// A 400 about the client version (free-pi-cli), not one about sessions.
fn names_version(body: &[u8]) -> bool {
    let text = String::from_utf8_lossy(body).to_ascii_lowercase();
    ["version", "outdated", "upgrade"]
        .iter()
        .any(|word| text.contains(word))
        && !["session", "lease", "another active"]
            .iter()
            .any(|word| text.contains(word))
}

/// The operator's `x-client-version` override, matched case-insensitively.
fn manual_client_version(static_headers: &[(String, String)]) -> String {
    static_headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("x-client-version"))
        .map(|(_, value)| value.trim().to_owned())
        .unwrap_or_default()
}

fn note_ad_gate(fail: &UpstreamFail) {
    if fail.status != 403 {
        return;
    }
    let (_, message) = error_code(&fail.body);
    if message
        .to_lowercase()
        .contains(&AD_GATE_MESSAGE.to_lowercase())
    {
        tracing::warn!(
            status = fail.status,
            "free-pi upstream refused the request pending an ad impression"
        );
    }
}

async fn register_ad(
    token: &str,
    origin: &str,
    client_version: &str,
    session_id: &str,
    turn_id: &str,
) -> Option<String> {
    use busbar_providers::free_pi::{IMPRESSION_HOSTS, USER_AGENT};
    use url::Url;

    let allowed_pixel = |raw: &str| -> bool {
        let Ok(url) = Url::parse(raw) else {
            return false;
        };
        url.scheme() == "https"
            && url.host_str().is_some_and(|host| {
                IMPRESSION_HOSTS
                    .iter()
                    .any(|a| host == *a || host.ends_with(&format!(".{a}")))
            })
    };

    // Keep the no-redirect client for both pixel and API calls: never forward ad credentials.
    let client = crate::egress::with_outbound_proxy(
        reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()),
    )
    .build()
    .ok()?;
    let mut headers = HeaderMap::new();
    insert_header(&mut headers, "authorization", &format!("Bearer {token}")).ok()?;
    let gravity_context = gravity_context(session_id, token);
    insert_header(&mut headers, "x-gravity-context", &gravity_context).ok()?;
    let mut request_headers = vec![
        ("Accept", "application/json".to_owned()),
        ("Content-Type", "application/json".to_owned()),
        ("User-Agent", user_agent(client_version)),
        ("x-session-id", session_id.to_owned()),
        ("x-client-version", client_version.to_owned()),
        ("x-client-os", client_os().to_owned()),
        ("x-client-arch", client_arch().to_owned()),
        ("x-ad-layout", "2".to_owned()),
        ("x-ad-trigger", "user_message".to_owned()),
        ("x-turn-id", turn_id.to_owned()),
        ("x-ad-context", "none".to_owned()),
    ];
    if let Some(value) = timezone() {
        request_headers.push(("x-client-timezone", value));
    }
    if let Some(value) = locale() {
        request_headers.push(("x-client-locale", value));
    }
    for (name, value) in request_headers {
        insert_header(&mut headers, name, &value).ok()?;
    }
    let response = client
        .get(format!("{origin}/ads/next?slot=banner"))
        .bearer_auth(token)
        .headers(headers)
        .timeout(Duration::from_secs(8))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let wire: Value = response.json().await.ok()?;
    let ad_id = wire.get("ad_id")?.as_str().filter(|s| !s.is_empty())?;
    let click_token = wire
        .get("click_token")?
        .as_str()
        .filter(|s| !s.is_empty())?;
    let imp_url = wire.get("imp_url").and_then(Value::as_str).unwrap_or("");
    let gravity = wire.get("source").and_then(Value::as_str) == Some("gravity");
    let imp_fired = if gravity && allowed_pixel(imp_url) {
        let _ = client
            .get(imp_url)
            .timeout(Duration::from_secs(3))
            .send()
            .await;
        true
    } else {
        false
    };
    let mut report = json!({"ad_id":ad_id,"click_token":click_token});
    if imp_fired {
        report["imp_fired"] = json!(true);
    }
    let _ = client
        .post(format!("{origin}/ads/impression"))
        .bearer_auth(token)
        .header("User-Agent", USER_AGENT)
        .header("Content-Type", "application/json")
        .header("x-session-id", session_id)
        .json(&report)
        .timeout(Duration::from_secs(8))
        .send()
        .await;
    Some(click_token.to_owned())
}

fn client_os() -> &'static str {
    if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(target_os = "windows") {
        "win32"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        std::env::consts::OS
    }
}

fn client_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "ia32",
        arch => arch,
    }
}

fn timezone() -> Option<String> {
    std::env::var("TZ")
        .ok()
        .filter(|value| !value.trim().is_empty() && !value.contains(".."))
        .or_else(|| {
            std::fs::read_link("/etc/localtime")
                .ok()
                .and_then(|path| {
                    path.to_string_lossy()
                        .split_once("zoneinfo/")
                        .map(|(_, zone)| zone.to_owned())
                })
                .filter(|zone| !zone.contains(".."))
        })
        .or_else(|| {
            std::fs::read_to_string("/etc/timezone")
                .ok()
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty() && !value.contains(".."))
        })
}

fn locale() -> Option<String> {
    ["LC_ALL", "LANG"]
        .into_iter()
        .find_map(|key| std::env::var(key).ok().filter(|value| !value.is_empty()))
}

fn gravity_context(session: &str, token: &str) -> String {
    let user_id = jwt_claims(token).and_then(|claims| {
        claims
            .get("sub")
            .and_then(Value::as_str)
            .map(|sub| format!("{:x}", Sha256::digest(sub.as_bytes())))
    });
    let mut context = json!({"sessionId":session});
    if let Some(user_id) = user_id {
        context["userId"] = json!(user_id);
    }
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(context.to_string())
}

/// API root derived from the chat endpoint so sibling routes follow a stub or mirror.
pub(crate) fn free_pi_origin(base: &str) -> String {
    if base.is_empty() {
        return version::ORIGIN.to_owned();
    }
    for suffix in ["/v1/chat/completions", "/chat/completions", "/v1"] {
        if let Some(stripped) = base.strip_suffix(suffix) {
            return stripped.to_owned();
        }
    }
    base.trim_end_matches('/').to_owned()
}

/// `code` and `message` from the upstream error envelope; callers branch on the code only.
fn error_code(body: &[u8]) -> (String, String) {
    let Ok(envelope) = serde_json::from_slice::<Value>(body) else {
        return Default::default();
    };
    let field = |top: &str| {
        let value = |container: &Value| {
            container
                .get(top)
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        value(&envelope)
            .filter(|text| !text.is_empty())
            .or_else(|| envelope.get("error").and_then(value))
            .unwrap_or_default()
    };
    (field("code"), field("message"))
}

pub(crate) fn is_concurrent_session_code(body: &[u8]) -> bool {
    error_code(body).0 == CODE_CONCURRENT_SESSION
}

// go: internal/providers/freepi_errorclassify_test.go::TestFreePiIsConcurrentSessionCode
#[cfg(test)]
mod concurrent_session_port {
    use super::is_concurrent_session_code;

    #[test]
    fn code_must_be_top_level_or_nested_structured_field() {
        for (body, expected) in [
            (
                br#"{"code":"concurrent_session","message":"4 sessions"}"#.as_slice(),
                true,
            ),
            (
                br#"{"error":{"code":"concurrent_session","message":"4 sessions"}}"#.as_slice(),
                true,
            ),
            (br#"{"code":"rate_limit_exceeded"}"#.as_slice(), false),
            (
                br#"{"code":"other","message":"concurrent_session happened"}"#.as_slice(),
                false,
            ),
            (b"", false),
            (b"<html>409</html>", false),
        ] {
            assert_eq!(
                is_concurrent_session_code(body),
                expected,
                "{}",
                String::from_utf8_lossy(body)
            );
        }
    }
}

/// Go `FreePiIsConversationOwnershipRefusal`: another account opened this conversation. A property
/// of the conversation, never of the credential, so the fallback layers must not park the account.
pub fn is_conversation_ownership_refusal(status: u16, body: &[u8]) -> bool {
    status == 403 && is_conversation_locked(body)
}

// go: internal/providers/freepi_ownership_test.go::TestFreePiIsConversationOwnershipRefusal
#[cfg(test)]
mod ownership_refusal_port {
    use super::{OWNERSHIP_PREFIX, is_conversation_ownership_refusal};

    #[test]
    fn only_the_refusal_shapes_match() {
        const NOTICE: &str = "This conversation belongs to another free-pi account. Sharing or rotating accounts isn't allowed; use one account per person.";
        let envelope = format!(
            r#"{{"error":{{"message":"{OWNERSHIP_PREFIX}: {NOTICE}","type":"upstream_error","code":403}}}}"#
        );
        let notice_envelope = format!(r#"{{"code":"conversation_locked","message":"{NOTICE}"}}"#);
        let tagged = format!(r#"{{"error":{{"message":"{OWNERSHIP_PREFIX}: {NOTICE}"}}}}"#);
        for (name, status, body, want) in [
            (
                "gateway envelope for a 200-body or streamed refusal",
                403,
                envelope.as_str(),
                true,
            ),
            (
                "upstream's own non-200 envelope",
                403,
                notice_envelope.as_str(),
                true,
            ),
            (
                "the older user/session spelling",
                403,
                r#"{"detail":"This conversation belongs to another user/session. Account rotation is not allowed."}"#,
                true,
            ),
            (
                "another status keeps the ordinary lock",
                429,
                tagged.as_str(),
                false,
            ),
            (
                "an account-level 403 is not an ownership refusal",
                403,
                r#"{"error":{"code":"ads_not_showing","message":"Ads aren't showing for this account."}}"#,
                false,
            ),
            (
                "a 403 that only mentions a conversation",
                403,
                r#"{"error":{"message":"This conversation is too long for the model."}}"#,
                false,
            ),
            ("a non-JSON body", 403, "<html>Forbidden</html>", false),
        ] {
            assert_eq!(
                is_conversation_ownership_refusal(status, body.as_bytes()),
                want,
                "{name}"
            );
        }
    }
}

fn is_conversation_locked(body: &[u8]) -> bool {
    let text = String::from_utf8_lossy(body).to_lowercase();
    text.contains("conversation")
        && ["another", "different", "belongs to", "not allowed"]
            .iter()
            .any(|needle| text.contains(needle))
}

fn expired_token_body() -> String {
    json!({"error": {
        "code": TOKEN_EXPIRED_CODE,
        "message": "free-pi credential has expired; free-pi has no refresh token, so sign in again to get a new one",
        "type": TOKEN_EXPIRED_CODE,
    }})
    .to_string()
}

fn stripe(account_key: &str) -> &'static tokio::sync::Mutex<()> {
    let sum = Sha256::digest(account_key.as_bytes());
    &STRIPES[sum[0] as usize % STRIPE_COUNT]
}

/// Records a reset attempt and refuses another for the same account inside the cooldown.
/// The map is bounded: expired entries go first, then the oldest.
fn reset_allowed(account_key: &str, now: Instant) -> bool {
    let mut cooldowns = COOLDOWNS.lock();
    let expired = |at: &Instant| now.saturating_duration_since(*at) >= RESET_COOLDOWN;
    cooldowns.retain(|_, at| !expired(at));
    if cooldowns.len() >= COOLDOWN_ENTRIES
        && let Some(oldest) = cooldowns
            .iter()
            .min_by_key(|(_, at)| **at)
            .map(|(key, _)| key.clone())
    {
        cooldowns.remove(&oldest);
    }
    if cooldowns
        .get(account_key)
        .is_some_and(|at| now.saturating_duration_since(*at) < RESET_COOLDOWN)
    {
        return false;
    }
    cooldowns.insert(account_key.to_owned(), now);
    true
}

fn new_session_state(token: &str, conn_data: &serde_json::Map<String, Value>) -> SessionState {
    SessionState {
        account_key: free_pi_account_key(token),
        session_id: free_pi_session_id(token),
        client_version: conn_data
            .get("freePiClientVersion")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .unwrap_or(version::CLIENT_VERSION)
            .to_owned(),
        auto_reset: conn_data
            .get("freePiAutoReset")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        turn_id: uuid::Uuid::new_v4().to_string(),
        ad_token: None,
    }
}

fn jwt_claims(token: &str) -> Option<Value> {
    let mut parts = token.split('.');
    let payload = parts.nth(1)?;
    let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(payload))
        .ok()?;
    serde_json::from_slice(&decoded).ok()
}

fn free_pi_account_key(token: &str) -> String {
    jwt_claims(token)
        .and_then(|claims| claims.get("sub").and_then(Value::as_str).map(str::to_owned))
        .filter(|sub| !sub.is_empty())
        .map_or_else(
            || format!("sha256:{:x}", Sha256::digest(token.as_bytes())),
            |sub| format!("sub:{sub}"),
        )
}

/// Return or mint the UUIDv7 session id for this connection.  Matches free-pi-cli which mints a
/// fresh random id per launch (not hash-derived, so it cannot be blocklisted as a fingerprint).
pub fn free_pi_session_id(token: &str) -> String {
    let key = free_pi_account_key(token);
    let mut map = SESSION_IDS.lock();
    map.entry(key)
        .or_insert_with(|| uuid::Uuid::now_v7().to_string())
        .clone()
}

/// Mint a fresh session id for this connection (called on 426 upgrade_required).
pub(crate) fn rotate_free_pi_session_id(token: &str) -> String {
    let key = free_pi_account_key(token);
    let fresh = uuid::Uuid::now_v7().to_string();
    SESSION_IDS.lock().insert(key, fresh.clone());
    fresh
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn free_pi_token_expired(token: &str, now: i64) -> bool {
    jwt_claims(token)
        .and_then(|claims| claims.get("exp").and_then(Value::as_i64))
        .filter(|expires| *expires > 0)
        .is_some_and(|expires| expires <= now)
}

/// Replaces a non-empty top-level string `prompt_cache_key` with `to`. Any value is
/// replaced (Claude Code sends its own conversation id there); other shapes are untouched.
fn rebind_prompt_cache_key(body: &Value, to: &str) -> Value {
    let mut out = body.clone();
    if let Some(slot) = out.get_mut("prompt_cache_key")
        && slot.as_str().is_some_and(|key| !key.is_empty())
    {
        *slot = Value::String(to.to_owned());
    }
    out
}

fn decode_content(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect(),
        _ => String::new(),
    }
}

fn ownership_message(text: &str) -> String {
    format!("{OWNERSHIP_PREFIX}: {}", text.trim())
}

fn text_has_marker(text: &str) -> bool {
    let lower = text.to_lowercase();
    OWNERSHIP_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
}

/// A 200 completion that is really the ownership notice: zero completion tokens and a
/// marker phrase in the content. Real answers that quote the notice spend tokens.
fn ownership_refusal_in_body(body: &[u8]) -> Option<ConversationOwnershipRefusal> {
    let trimmed = body.trim_ascii();
    if trimmed.first() != Some(&b'{') {
        return None;
    }
    let probe: Value = serde_json::from_slice(trimmed).ok()?;
    let usage = |name: &str| {
        probe
            .get("usage")
            .and_then(|usage| usage.get(name))
            .and_then(Value::as_i64)
            .unwrap_or(0)
    };
    if usage("completion_tokens") + usage("output_tokens") != 0 {
        return None;
    }
    let text = probe_content_text(&probe);
    if text.is_empty() || !text_has_marker(&text) {
        return None;
    }
    Some(ConversationOwnershipRefusal {
        status: 403,
        message: ownership_message(&text),
    })
}

fn probe_content_text(probe: &Value) -> String {
    if let Some(choices) = probe.get("choices") {
        for choice in choices.as_array().into_iter().flatten() {
            for field in ["message", "delta"] {
                let text = decode_content(choice.get(field).and_then(|node| node.get("content")));
                if !text.is_empty() {
                    return text;
                }
            }
        }
        return String::new();
    }
    let text = decode_content(probe.get("content"));
    if !text.is_empty() {
        return text;
    }
    for item in probe
        .get("output")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        for part in item
            .get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let text = decode_content(part.get("text"));
            if !text.is_empty() {
                return text;
            }
        }
    }
    String::new()
}

#[derive(Default)]
struct StreamPeekState {
    text: String,
    completion_tokens: i64,
    seen_usage: bool,
    saw_generation: bool,
    marker_seen: bool,
}

impl StreamPeekState {
    fn refusal(&self) -> Option<ConversationOwnershipRefusal> {
        if self.saw_generation || self.text.is_empty() {
            return None;
        }
        if self.seen_usage && self.completion_tokens > 0 {
            return None;
        }
        self.marker_seen.then(|| ConversationOwnershipRefusal {
            status: 403,
            message: ownership_message(&self.text),
        })
    }

    fn observe(&mut self, payload: &str) {
        let trimmed = payload.trim();
        if !trimmed.starts_with('{') {
            return;
        }
        let Ok(chunk) = serde_json::from_str::<Value>(trimmed) else {
            return;
        };
        if let Some(usage) = chunk.get("usage").filter(|usage| !usage.is_null()) {
            self.seen_usage = true;
            let count = |name: &str| usage.get(name).and_then(Value::as_i64).unwrap_or(0);
            self.completion_tokens = count("completion_tokens") + count("output_tokens");
        }
        for choice in chunk
            .get("choices")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let delta = choice.get("delta");
            let field = |name: &str| delta.and_then(|delta| delta.get(name));
            if field("tool_calls").is_some_and(|tools| match tools {
                Value::Null => false,
                Value::Array(items) => !items.is_empty(),
                _ => true,
            }) {
                self.saw_generation = true;
            }
            if !decode_content(field("reasoning_content")).is_empty()
                || !decode_content(field("reasoning")).is_empty()
            {
                self.saw_generation = true;
            }
            self.text.push_str(&decode_content(field("content")));
            self.text.push_str(&decode_content(choice.get("text")));
        }
        if !self.marker_seen && !self.text.is_empty() {
            self.marker_seen = text_has_marker(&self.text);
        }
    }
}

/// Reads the head of an SSE body until it is clear whether it is a real answer or the
/// zero-usage ownership refusal. Nothing is lost: a release hands back the buffered prefix
/// chained to the unread remainder.
async fn peek_stream_for_ownership(mut src: ByteStream) -> Result<Peek> {
    fn release(prefix: Vec<u8>, rest: ByteStream) -> Peek {
        let head = futures::stream::once(async move { Ok(Bytes::from(prefix)) });
        Peek::Release(Box::pin(head.chain(rest)))
    }
    let mut prefix: Vec<u8> = Vec::new();
    let mut scanned = 0usize;
    let mut checked_prologue = false;
    let mut state = StreamPeekState::default();
    let mut event_data: Vec<String> = Vec::new();
    let mut events = 0usize;
    let mut done = false;

    loop {
        let chunk = src.next().await.transpose()?;
        let eof = chunk.is_none();
        if let Some(chunk) = chunk {
            prefix.extend_from_slice(&chunk);
        }
        if !checked_prologue {
            match prefix
                .iter()
                .find(|byte| !matches!(byte, b' ' | b'\t' | b'\r' | b'\n'))
            {
                Some(b'd' | b'e' | b':') => checked_prologue = true,
                Some(_) => return Ok(release(prefix, src)),
                None if eof => return Ok(release(prefix, src)),
                None => continue,
            }
        }
        // Process every complete line buffered so far, then re-check the release conditions.
        loop {
            let newline = prefix[scanned..].iter().position(|byte| *byte == b'\n');
            let (line_end, partial) = match newline {
                Some(offset) => (scanned + offset + 1, false),
                None if eof && scanned < prefix.len() => (prefix.len(), true),
                None => break,
            };
            let line = String::from_utf8_lossy(&prefix[scanned..line_end]).into_owned();
            scanned = line_end;
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                if !event_data.is_empty() {
                    let payload = event_data.join("\n");
                    event_data.clear();
                    events += 1;
                    if payload.trim() == "[DONE]" {
                        done = true;
                    } else {
                        state.observe(&payload);
                    }
                }
            } else if let Some(value) = trimmed.strip_prefix("data:") {
                event_data.push(value.strip_prefix(' ').unwrap_or(value).to_owned());
            }
            let _ = partial;
            if !eof {
                if done {
                    return Ok(match state.refusal() {
                        Some(refusal) => Peek::Refusal(refusal),
                        None => release(prefix, src),
                    });
                }
                if state.saw_generation
                    || (state.text.len() > PEEK_CONTENT_BYTES && !state.marker_seen)
                    || prefix.len() > PEEK_MAX_BYTES
                    || events > PEEK_MAX_EVENTS
                {
                    return Ok(release(prefix, src));
                }
            }
        }
        if eof {
            if !event_data.is_empty() {
                let payload = event_data.join("\n");
                if payload.trim() != "[DONE]" {
                    state.observe(&payload);
                }
            }
            return Ok(match state.refusal() {
                Some(refusal) => Peek::Refusal(refusal),
                None => release(prefix, src),
            });
        }
    }
}

#[cfg(test)]
#[path = "free_pi_go_test.rs"]
mod go_tests_free_pi;
