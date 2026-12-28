//! chat.deepseek.com's web client API. It speaks the wire protocol the official API serves,
//! reached with the credential a browser login leaves behind instead of an API key:
//!
//! ```text
//! userToken --GET /users/current--> short-lived Bearer access token
//!           --POST /chat_session/create--> chat session id
//!           --POST /chat/create_pow_challenge--> solve--> completion
//! ```

use base64::Engine;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::fmt;
use std::sync::LazyLock;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

use super::enforce::{
    CODE_AUTH_FAILED, CODE_IP_RESTRICTED, CODE_MISSING_TOKEN, CODE_MUTED, CODE_USER_BANNED,
};
use super::pow;
use super::stealth::{
    self as stealth, API_HEADER_ORDER, COMPLETION_PATH, Endpoints, GATES, HIF, Headers,
    POW_ALGORITHM, Stealth, TOKENS,
};

const POW_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_BODY_BYTES: usize = 32 << 20;

#[derive(Debug)]
pub enum DsError {
    /// DeepSeek's application-level failure: the only way this upstream reports auth and rate
    /// limiting, both arriving as HTTP 200 with a code in the body.
    Api {
        code: i64,
        message: String,
    },
    /// A non-200 HTTP answer.
    Status {
        status: u16,
        body: Vec<u8>,
        #[expect(dead_code, reason = "Go DeepSeek error mapping retains upstream response headers")]
        headers: http::HeaderMap,
    },
    Transport(String),
    Other(String),
}

impl fmt::Display for DsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Api { code, message } if !message.is_empty() => {
                write!(f, "deepseek-web: error {code}: {message}")
            }
            Self::Api { code, .. } => write!(f, "deepseek-web: error {code}"),
            Self::Status { status, body, .. } => write!(
                f,
                "upstream {status}: {}",
                String::from_utf8_lossy(&body[..body.len().min(500)])
            ),
            Self::Transport(message) | Self::Other(message) => f.write_str(message),
        }
    }
}

impl DsError {
    /// An authentication failure, whether it arrived as an HTTP status or as DeepSeek's
    /// 200-with-code-40003 envelope.
    pub fn is_auth(&self) -> bool {
        match self {
            Self::Api { code, .. } => *code == CODE_AUTH_FAILED,
            Self::Status { status, .. } => matches!(status, 401 | 403),
            _ => false,
        }
    }

    pub fn api(code: i64, message: impl Into<String>) -> Self {
        Self::Api {
            code,
            message: message.into(),
        }
    }
}

/// Normalizes a pasted credential. DeepSeek stores its token in localStorage as `{"value":"…"}`,
/// so a straight copy out of DevTools arrives JSON-wrapped; the dashboard probe unwraps the same
/// shapes, or a probe that accepts a credential the executor rejects is a credential the user
/// cannot get working.
pub fn user_token(raw: &str) -> String {
    let token = raw.trim();
    if token.is_empty() {
        return String::new();
    }
    if let Ok(Value::Object(wrapper)) = serde_json::from_str::<Value>(token)
        && let Some(value) = wrapper.get("value").and_then(Value::as_str)
        && !value.is_empty()
    {
        return value.trim().to_owned();
    }
    token.to_owned()
}

/// Unwraps `data.biz_data`, which this API nests one level deeper than a plain payload; some
/// responses carry the fields directly under `data`.
fn biz_data(data: &Value) -> &Value {
    data.get("biz_data")
        .filter(|biz| !biz.is_null())
        .unwrap_or(data)
}

/// One request's state: where this connection's endpoints are, which client dials them, and how
/// closely the request imitates the site's own client.
#[derive(Clone)]
pub struct Turn {
    pub client: crate::relay::EgressClient,
    pub endpoints: Endpoints,
    pub origin: String,
    pub stealth: Stealth,
}

impl Turn {
    pub fn new(client: impl Into<crate::relay::EgressClient>, base_url: &str, stealth: Stealth) -> Self {
        Self {
            client: client.into(),
            endpoints: stealth::endpoints_for(base_url),
            origin: stealth::origin_of(base_url),
            stealth,
        }
    }

    /// The fingerprint a chat call carries. With stealth off it is the minimal set this provider
    /// shipped with, so the two modes are a real comparison.
    fn web_headers(&self, extra: &Headers) -> Headers {
        let mut headers = if self.stealth.enabled {
            stealth::browser_headers(&self.origin, extra)
        } else {
            stealth::plain_headers(&self.origin, extra)
        };
        if !self.stealth.cookie.is_empty() {
            headers
                .entry("cookie".into())
                .or_insert_with(|| self.stealth.cookie.clone());
        }
        headers
    }

    fn ordered(headers: &Headers) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = API_HEADER_ORDER
            .iter()
            .filter_map(|name| {
                headers
                    .get(*name)
                    .filter(|value| !value.trim().is_empty())
                    .map(|value| ((*name).to_owned(), value.clone()))
            })
            .collect();
        let mut rest: Vec<&String> = headers
            .keys()
            .filter(|name| !API_HEADER_ORDER.contains(&name.as_str()))
            .collect();
        rest.sort();
        for name in rest {
            out.push((name.clone(), headers[name].clone()));
        }
        out
    }

    async fn send(
        &self,
        method: reqwest::Method,
        url: &str,
        body: Option<Vec<u8>>,
        headers: &Headers,
    ) -> Result<reqwest::Response, DsError> {
        let mut request = self.client.request(method, url);
        for (name, value) in Self::ordered(headers) {
            request = request.header(name, value);
        }
        if let Some(body) = body {
            request = request.body(body);
        }
        let response = request
            .send()
            .await
            .map_err(|error| DsError::Transport(format!("deepseek-web: {url}: {error}")))?;
        if response.status().as_u16() == 200 {
            return Ok(response);
        }
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let body = response.bytes().await.unwrap_or_default();
        Err(DsError::Status {
            status,
            body: body[..body.len().min(1 << 20)].to_vec(),
            headers,
        })
    }

    /// Sends one request to the API and unwraps the envelope. Transport retries belong to the
    /// shared layer, so this performs exactly one attempt and classifies the outcome itself.
    async fn call(
        &self,
        method: reqwest::Method,
        url: &str,
        bearer: &str,
        extra: Headers,
        payload: Option<Value>,
    ) -> Result<Value, DsError> {
        let body = payload.map(|payload| payload.to_string().into_bytes());
        let mut headers = self.web_headers(&extra);
        if !bearer.is_empty() {
            headers.insert("authorization".into(), format!("Bearer {bearer}"));
        }
        // The site marks a POST as cross-origin and leaves a GET unmarked: a GET that carried an
        // Origin would be a request the site never made.
        if method == reqwest::Method::POST {
            headers.insert("origin".into(), self.origin.clone());
        } else {
            headers.remove("origin");
        }
        let response = self.send(method, url, body, &headers).await?;
        let status = response.status().as_u16();
        let raw = response
            .bytes()
            .await
            .map_err(|error| DsError::Transport(format!("deepseek-web: read {url}: {error}")))?;
        let raw = &raw[..raw.len().min(MAX_BODY_BYTES)];
        let envelope: Value = serde_json::from_slice(raw).map_err(|error| {
            DsError::Other(format!(
                "deepseek-web: {url} returned an unparseable body (HTTP {status}): {error}"
            ))
        })?;
        let code = envelope.get("code").and_then(Value::as_i64).unwrap_or(0);
        if code != 0 {
            return Err(DsError::api(
                code,
                envelope
                    .get("msg")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            ));
        }
        Ok(envelope.get("data").cloned().unwrap_or(Value::Null))
    }

    /// Exchanges a browser-login userToken for the short-lived Bearer token the API calls
    /// authenticate with, memoized for an hour.
    pub async fn acquire_access_token(&self, user_token: &str) -> Result<String, DsError> {
        if let Some(cached) = TOKENS.get(user_token) {
            return Ok(cached);
        }
        let data = match self
            .call(
                reqwest::Method::GET,
                &self.endpoints.users_current,
                user_token,
                Headers::new(),
                None,
            )
            .await
        {
            Ok(data) => data,
            Err(error) if error.is_auth() => {
                TOKENS.drop_token(user_token);
                // The same classification with a friendlier message: the auth check must still
                // see the underlying code.
                return Err(match error {
                    DsError::Api { code, message } => DsError::Api {
                        code,
                        message: format!(
                            "userToken is invalid or expired — get a fresh one from chat.deepseek.com localStorage: {message}"
                        ),
                    },
                    other => other,
                });
            }
            Err(error) => return Err(error),
        };
        let token = biz_data(&data)
            .get("token")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if token.is_empty() {
            return Err(DsError::Other(
                "deepseek-web: users/current returned no access token".into(),
            ));
        }
        TOKENS.put(user_token, token);
        Ok(token.to_owned())
    }

    /// Opens an upstream chat session.
    pub async fn create_session(&self, access_token: &str) -> Result<String, DsError> {
        let data = self
            .call(
                reqwest::Method::POST,
                &self.endpoints.session_create,
                access_token,
                Headers::new(),
                Some(json!({})),
            )
            .await?;
        let id = biz_data(&data)
            .pointer("/chat_session/id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if id.is_empty() {
            return Err(DsError::Other(
                "deepseek-web: chat_session/create returned no session id".into(),
            ));
        }
        Ok(id.to_owned())
    }

    /// Closes an upstream chat session. Best effort by design: a session left open is invisible to
    /// the user, so a failure here must not fail a turn that already produced an answer. The
    /// Referer names the conversation's own page, the page a person deletes from.
    pub async fn delete_session(&self, access_token: &str, session_id: &str) {
        if session_id.is_empty() {
            return;
        }
        let mut extra = Headers::new();
        extra.insert(
            "referer".into(),
            stealth::chat_page_url(&self.origin, session_id),
        );
        if let Err(error) = self
            .call(
                reqwest::Method::POST,
                &self.endpoints.session_delete,
                access_token,
                extra,
                Some(json!({"chat_session_id": session_id})),
            )
            .await
        {
            tracing::debug!("deepseek-web: session cleanup failed: {error}");
        }
    }

    /// The client-attestation headers for a completion call; empty when stealth is off.
    async fn attestation_headers(&self) -> Headers {
        if !self.stealth.enabled {
            return Headers::new();
        }
        HIF.headers(&self.client, &self.origin).await
    }

    /// Fetches and answers a fresh challenge for one completion attempt (single-use upstream),
    /// requested from the conversation's page.
    async fn request_pow(
        &self,
        access_token: &str,
        chat_session_id: &str,
    ) -> Result<String, DsError> {
        let mut extra = Headers::new();
        extra.insert(
            "referer".into(),
            stealth::chat_page_url(&self.origin, chat_session_id),
        );
        let data = self
            .call(
                reqwest::Method::POST,
                &self.endpoints.pow_challenge,
                access_token,
                extra,
                Some(json!({"target_path": COMPLETION_PATH})),
            )
            .await?;
        let challenge = biz_data(&data)
            .get("challenge")
            .cloned()
            .unwrap_or(Value::Null);
        if challenge
            .get("challenge")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .is_empty()
        {
            return Err(DsError::Other(
                "deepseek-web: create_pow_challenge returned no challenge".into(),
            ));
        }
        solve_pow(&challenge).await
    }

    /// One completion attempt against a session; returns the still-open response so a whole
    /// answer is never buffered.
    pub async fn completion(
        &self,
        access_token: &str,
        request: &CompletionRequest,
    ) -> Result<reqwest::Response, DsError> {
        let pow = self
            .request_pow(access_token, &request.chat_session_id)
            .await?;
        let payload = serde_json::to_vec(&request.to_json()).map_err(|error| {
            DsError::Other(format!("deepseek-web: marshal completion: {error}"))
        })?;
        let mut extra = Headers::new();
        extra.insert("x-ds-pow-response".into(), pow);
        // The completion is issued from the conversation's own page.
        extra.insert(
            "referer".into(),
            stealth::chat_page_url(&self.origin, &request.chat_session_id),
        );
        let mut headers = self.web_headers(&extra);
        // Attestation belongs to a completion call, not to the session or challenge calls.
        headers.extend(self.attestation_headers().await);
        headers.insert("authorization".into(), format!("Bearer {access_token}"));
        headers.insert("origin".into(), self.origin.clone());
        match self
            .send(
                reqwest::Method::POST,
                &self.endpoints.completion,
                Some(payload),
                &headers,
            )
            .await
        {
            Ok(response) => Ok(response),
            Err(DsError::Status { status: 401 | 403, .. }) => {
                Err(DsError::api(
                    CODE_AUTH_FAILED,
                    "access token expired — re-paste your userToken from chat.deepseek.com localStorage",
                ))
            }
            Err(DsError::Transport(message)) => Err(DsError::Transport(format!(
                "deepseek-web: completion: {message}"
            ))),
            Err(error) => Err(error),
        }
    }
}

/// `parent_message_id` is the upstream's own integer message id, and the site threads a follow-up
/// turn on it: the first turn of a conversation sends null.
pub struct CompletionRequest {
    pub chat_session_id: String,
    pub parent_message_id: Option<i64>,
    pub model_type: &'static str,
    pub prompt: String,
    pub thinking_enabled: bool,
    pub search_enabled: bool,
}

impl CompletionRequest {
    fn to_json(&self) -> Value {
        // The site's own client has no non-streaming mode: every completion it issues is an
        // event stream, so a non-streaming client is served by draining one.
        json!({
            "chat_session_id": self.chat_session_id,
            "parent_message_id": self.parent_message_id,
            "model_type": self.model_type,
            "prompt": self.prompt,
            "ref_file_ids": [],
            "thinking_enabled": self.thinking_enabled,
            "search_enabled": self.search_enabled,
            "stream": true,
            "preempt": false,
        })
    }
}

/// Answers one challenge, bounded so a pathological difficulty cannot pin a request handler.
pub async fn solve_pow(challenge: &Value) -> Result<String, DsError> {
    let text = |key: &str| {
        challenge
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let algorithm = text("algorithm");
    if algorithm != POW_ALGORITHM {
        return Err(DsError::Other(format!(
            "deepseek-web: unsupported pow algorithm {algorithm:?}"
        )));
    }
    let salt = text("salt");
    let expire_at = challenge
        .get("expire_at")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let target = text("challenge");
    let difficulty = challenge
        .get("difficulty")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let prefix = format!("{salt}_{expire_at}_");
    let search_target = target.clone();
    let nonce = tokio::time::timeout(
        POW_TIMEOUT,
        tokio::task::spawn_blocking(move || {
            pow::solve(&prefix, &search_target, difficulty.max(0) as usize)
        }),
    )
    .await
    .map_err(|_| DsError::Other("deepseek-web: proof of work timed out".into()))?
    .map_err(|error| DsError::Other(format!("deepseek-web: proof of work failed: {error}")))?
    .map_err(|error| DsError::Other(error.to_string()))?;
    let encoded = serde_json::to_vec(&json!({
        "algorithm": algorithm,
        "challenge": target,
        "salt": salt,
        "answer": nonce,
        "signature": text("signature"),
        "target_path": text("target_path"),
    }))
    .map_err(|error| DsError::Other(format!("deepseek-web: marshal pow response: {error}")))?;
    Ok(base64::engine::general_purpose::STANDARD.encode(encoded))
}

// ---- retired-session queue -------------------------------------------------------------
//
// A browser never deletes a conversation in the same second it created it: a delete is something
// a person does from the sidebar, minutes or hours later, several at a time or none. A gateway
// that opens a session per stateless request and closes it the moment the answer is streamed
// produces a create-then-delete-in-the-same-second cadence on every turn, and instant
// temp-session deletion is one of the strongest scripted-client signals. So with stealth on, a
// session this provider will not continue is queued and drains the way a person cleaning up their
// sidebar does: in batches, after a delay, with a randomized gap between the individual deletes.

pub struct QueueEntry {
    /// The turn that used the session: it carries the client, the endpoints and the stealth
    /// options, which is everything a later delete needs to look like the turn that created it.
    pub turn: Turn,
    pub user_token: String,
    pub session_id: String,
}

#[derive(Default)]
struct QueueState {
    pending: Vec<QueueEntry>,
    timer_armed: bool,
}

pub struct DeleteQueue {
    state: Mutex<QueueState>,
    /// Flushes run one at a time: a flush that finds another in flight waits for it, so its
    /// caller sees the queue drained.
    flushing: tokio::sync::Mutex<()>,
}

const DELETE_CALL_TIMEOUT: Duration = Duration::from_secs(30);

fn batch_size() -> usize {
    6 + rand::random_range(0..5)
}

fn window() -> Duration {
    Duration::from_secs(60 + rand::random_range(0..61))
}

fn gap() -> Duration {
    if cfg!(test) {
        Duration::ZERO
    } else {
        Duration::from_millis(150 + rand::random_range(0..301))
    }
}

pub static DELETES: LazyLock<DeleteQueue> = LazyLock::new(|| DeleteQueue {
    state: Mutex::new(QueueState::default()),
    flushing: tokio::sync::Mutex::new(()),
});

impl DeleteQueue {
    /// Queues one session for retirement. The batch flushes as soon as it reaches the cycle's
    /// size, or on the cycle's window timer, whichever comes first.
    pub fn add(&'static self, entry: QueueEntry) {
        if entry.session_id.is_empty() {
            return;
        }
        let (ready, arm) = {
            let mut state = self.state.lock();
            state.pending.push(entry);
            let ready = state.pending.len() >= batch_size();
            let arm = !ready && !state.timer_armed;
            if arm {
                state.timer_armed = true;
            }
            (ready, arm)
        };
        if ready {
            tokio::spawn(async move {
                self.flush(&CancellationToken::new()).await;
            });
        } else if arm {
            self.arm_timer();
        }
    }

    fn arm_timer(&'static self) {
        tokio::spawn(async move {
            tokio::time::sleep(window()).await;
            self.flush(&CancellationToken::new()).await;
        });
    }

    /// Retires every queued session it can, re-queuing whatever could not be retired yet.
    pub async fn flush(&'static self, cancel: &CancellationToken) {
        let _flushing = self.flushing.lock().await;
        let batch = {
            let mut state = self.state.lock();
            state.timer_armed = false;
            std::mem::take(&mut state.pending)
        };
        let mut requeued = Vec::new();
        let mut entries = batch.into_iter().enumerate();
        while let Some((index, entry)) = entries.next() {
            if cancel.is_cancelled() {
                requeued.push(entry);
                requeued.extend(entries.map(|(_, entry)| entry));
                break;
            }
            // The gap runs between deletes, not after the last one: a single delete has no
            // interval to disguise.
            if index > 0 {
                tokio::time::sleep(gap()).await;
            }
            if let Some(entry) = self.delete_one(cancel, entry).await {
                // The account's slot is held, so a generation is in flight: deleting beside it is
                // the concurrency this queue exists to avoid, so the entry waits for the next
                // window.
                requeued.push(entry);
            }
        }
        let arm = {
            let mut state = self.state.lock();
            requeued.append(&mut state.pending);
            state.pending = requeued;
            let arm = !state.pending.is_empty() && !state.timer_armed;
            if arm {
                state.timer_armed = true;
            }
            arm
        };
        if arm {
            self.arm_timer();
        }
    }

    /// Retires one session on its own account, under the account's concurrency gate. Hands the
    /// entry back only when the account is busy; every other failure is terminal, because a
    /// delete this upstream already refused or a credential that no longer exchanges will not
    /// start working by being retried.
    async fn delete_one(
        &self,
        cancel: &CancellationToken,
        entry: QueueEntry,
    ) -> Option<QueueEntry> {
        let release = match GATES
            .acquire(
                cancel,
                &entry.user_token,
                entry.turn.stealth.max_concurrency,
                stealth::QUEUE_WAIT,
            )
            .await
        {
            Ok(release) => release,
            Err(_) => return Some(entry),
        };
        let _ = tokio::time::timeout(DELETE_CALL_TIMEOUT, async {
            match entry.turn.acquire_access_token(&entry.user_token).await {
                Ok(token) => entry.turn.delete_session(&token, &entry.session_id).await,
                Err(error) => tracing::debug!(
                    "deepseek-web: queued session delete skipped: no access token: {error}"
                ),
            }
        })
        .await;
        release.release();
        None
    }

    /// Drops everything queued and disarms the timer.
    #[cfg_attr(not(test), expect(dead_code, reason = "Go tests reset queued session deletions between cases"))]
    pub fn reset(&self) {
        let mut state = self.state.lock();
        state.pending.clear();
        state.timer_armed = false;
    }

    #[expect(dead_code, reason = "Go tests inspect pending session deletions during queue checks")]
    pub fn pending(&self) -> usize {
        self.state.lock().pending.len()
    }
}

/// Queues a session for batched retirement (stealth). Returns false on the plain path, where the
/// caller closes it immediately instead.
pub fn queue_close(turn: &Turn, user_token: &str, session_id: &str) -> bool {
    if session_id.is_empty() {
        return true;
    }
    if !turn.stealth.enabled {
        return false;
    }
    DELETES.add(QueueEntry {
        turn: turn.clone(),
        user_token: user_token.to_owned(),
        session_id: session_id.to_owned(),
    });
    true
}

/// Retires a session this turn will not continue: queued and batched with stealth on, closed
/// immediately on the plain path.
pub async fn close_session(turn: &Turn, user_token: &str, access_token: &str, session_id: &str) {
    if !queue_close(turn, user_token, session_id) {
        turn.delete_session(access_token, session_id).await;
    }
}

/// Retires every queued session now, on the caller's path: the synchronous handle for a diagnosis
/// and for the test suite.
pub async fn flush_session_deletes() {
    DELETES.flush(&CancellationToken::new()).await;
}

// ---- error -> status mapping -----------------------------------------------------------

/// The HTTP status a failure surfaces as, with the cached access token dropped when it is an
/// auth failure so the next attempt re-exchanges the credential instead of replaying a refused
/// one.
pub fn auth_failure(error: &DsError, user_token: &str) -> (u16, String) {
    if let DsError::Api { code, .. } = error {
        return match *code {
            CODE_AUTH_FAILED | CODE_MISSING_TOKEN => {
                TOKENS.drop_token(user_token);
                (401, error.to_string())
            }
            // The account itself is refused: cooling it down would only send the next turn to
            // the same refusal. An address refusal is the egress, not the account.
            CODE_USER_BANNED | CODE_IP_RESTRICTED => (403, error.to_string()),
            CODE_MUTED => (429, error.to_string()),
            _ => (502, error.to_string()),
        };
    }
    if error.is_auth() {
        TOKENS.drop_token(user_token);
        return (401, format!("deepseek-web: {error}"));
    }
    (502, format!("deepseek-web: {error}"))
}
