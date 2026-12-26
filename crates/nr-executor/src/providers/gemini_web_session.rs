//! One Gemini Web session: the cookie jar the site writes to, the page tokens every call echoes
//! back, and the requests that carry them.

use bytes::Bytes;
use parking_lot::Mutex;
use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use super::frames::{self as frames, Line, RpcError};
use super::payload::{
    self as payload, Attachment, CORS_ORDER, HeaderValues, Model, NAVIGATION_ORDER, ORIGIN,
};

pub const FIRST_BYTE_TIMEOUT: Duration = Duration::from_secs(60);
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(90);
const PAGE_TIMEOUT: Duration = Duration::from_secs(30);
const RPC_TIMEOUT: Duration = Duration::from_secs(30);
const TOKEN_TTL: Duration = Duration::from_secs(20 * 60);

pub const UPLOAD_ENDPOINT: &str = "https://content-push.googleapis.com/upload";
pub const UPLOAD_FALLBACK: &str = "https://push.clients6.google.com/upload/";
pub const UPLOAD_PATH: &str = "/upload";
pub const UPLOAD_FALLBACK_PATH: &str = "/upload/";

static BL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""cfb2h":"([^"]+)""#).expect("pattern"));
static F_SID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""FdrFJe":"([^"]+)""#).expect("pattern"));
static AT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""SNlM0e":"([^"]+)""#).expect("pattern"));
static PUSH_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""(?:qKIAYe|q2k)":"(feeds/[a-z0-9]+)""#).expect("pattern"));

/// Test seam: points the content-push service somewhere else (a second server).
pub static UPLOAD_ENDPOINT_OVERRIDE: Mutex<Option<String>> = Mutex::new(None);

static REQUEST_ID: LazyLock<AtomicU64> = LazyLock::new(|| {
    AtomicU64::new(
        (chrono::Utc::now()
            .timestamp_nanos_opt()
            .unwrap_or(0)
            .unsigned_abs())
            % 900_000,
    )
});

pub fn request_id() -> String {
    (REQUEST_ID.fetch_add(7, Ordering::Relaxed) + 7).to_string()
}

pub fn request_uuid() -> String {
    uuid::Uuid::new_v4().to_string().to_uppercase()
}

/// Session cookies the site's own client carries to the content-push service.
const SESSION_COOKIE_NAMES: &[&str] = &[
    "SID",
    "HSID",
    "SSID",
    "APISID",
    "SAPISID",
    "__Secure-1PSID",
    "__Secure-1PAPISID",
    "__Secure-3PSID",
    "__Secure-3PAPISID",
    "__Secure-1PSIDTS",
    "__Secure-3PSIDTS",
    "SIDCC",
    "__Secure-1PSIDCC",
    "__Secure-3PSIDCC",
    "NID",
    "AEC",
];

#[derive(Debug)]
pub enum TurnError {
    SessionRefused,
    Rpc(RpcError),
    Status { status: u16, operation: String },
    Other(String),
}

impl fmt::Display for TurnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SessionRefused => f.write_str(
                "gemini-web: gemini.google.com refused the configured session (code 1016) — re-paste the __Secure-1PSID cookie from a signed-in gemini.google.com tab",
            ),
            Self::Rpc(error) => f.write_str(&error.message),
            Self::Status { status, operation } => {
                write!(f, "gemini-web: {operation} answered HTTP {status}")
            }
            Self::Other(message) => f.write_str(message),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Endpoints {
    pub origin: String,
    pub app: String,
    pub batch: String,
    pub stream: String,
    pub upload: String,
    pub upload_fallback: String,
}

impl Endpoints {
    /// Every URL derives from the configured base's origin, so a mirror (or a test server)
    /// serves the whole turn.
    pub fn for_base(base: &str) -> Self {
        let origin = url::Url::parse(base.trim())
            .ok()
            .filter(|url| url.has_host())
            .map(|url| url.origin().ascii_serialization())
            .filter(|origin| origin != "null")
            .unwrap_or_else(|| ORIGIN.to_owned());
        let (mut upload, mut fallback) = (UPLOAD_ENDPOINT.to_owned(), UPLOAD_FALLBACK.to_owned());
        if origin != ORIGIN {
            upload = format!("{origin}{UPLOAD_PATH}");
            fallback = format!("{origin}{UPLOAD_FALLBACK_PATH}");
        }
        if let Some(over) = UPLOAD_ENDPOINT_OVERRIDE.lock().clone() {
            upload = over;
        }
        Self {
            app: format!("{origin}/app"),
            batch: format!("{origin}{}", payload::BATCH_PATH),
            stream: format!("{origin}{}", payload::STREAM_PATH),
            origin,
            upload,
            upload_fallback: fallback,
        }
    }

    pub fn referer(&self) -> &str {
        &self.app
    }
}

#[derive(Debug, Clone, Default)]
pub struct Tokens {
    pub bl: String,
    pub f_sid: String,
    pub at: String,
    pub push_id: String,
}

/// A Set-Cookie as far as credential renewal cares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetCookie {
    pub name: String,
    pub value: String,
    pub deleted: bool,
}

pub fn parse_set_cookie(raw: &str) -> Option<SetCookie> {
    let mut parts = raw.split(';');
    let (name, value) = parts.next()?.split_once('=')?;
    let (name, value) = (name.trim(), value.trim());
    if name.is_empty() {
        return None;
    }
    let mut deleted = value.is_empty();
    for attribute in parts {
        let Some((key, attr)) = attribute.split_once('=') else {
            continue;
        };
        let attr = attr.trim();
        match key.trim().to_ascii_lowercase().as_str() {
            "max-age" => {
                if attr.parse::<i64>().is_ok_and(|age| age <= 0) {
                    deleted = true;
                }
            }
            "expires" => {
                if let Ok(when) = chrono::DateTime::parse_from_rfc2822(attr)
                    && when.timestamp() <= chrono::Utc::now().timestamp()
                {
                    deleted = true;
                }
            }
            _ => {}
        }
    }
    Some(SetCookie {
        name: name.to_owned(),
        value: value.to_owned(),
        deleted,
    })
}

pub fn set_cookies(headers: &http::HeaderMap) -> Vec<SetCookie> {
    headers
        .get_all(http::header::SET_COOKIE)
        .iter()
        .filter_map(|value| parse_set_cookie(value.to_str().ok()?))
        .collect()
}

fn host_key(target: &str) -> Option<String> {
    let url = url::Url::parse(target).ok()?;
    let host = url.host_str()?;
    Some(match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    })
}

pub struct Session {
    pub endpoints: Endpoints,
    /// The credential this session was built from, as a Cookie header.
    pub cookie: String,
    client: crate::relay::EgressClient,
    jar: Mutex<HashMap<String, Vec<(String, String)>>>,
    page: tokio::sync::Mutex<Option<(Tokens, Instant)>>,
    warned_no_at: AtomicBool,
}

static SESSIONS: LazyLock<Mutex<HashMap<String, Arc<Session>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// The session a turn with this credential uses. Keyed by credential and origin so one
/// connection's cookies are never presented for another's turn.
pub fn session_for(
    credential: &str,
    endpoints: Endpoints,
    client: impl Into<crate::relay::EgressClient>,
) -> Arc<Session> {
    let client = client.into();
    let key = format!("{credential}\0{}", endpoints.origin);
    let mut sessions = SESSIONS.lock();
    if let Some(session) = sessions.get(&key) {
        return session.clone();
    }
    let session = Arc::new(Session::new(credential, endpoints, client));
    sessions.insert(key, session.clone());
    session
}

/// The session the rotation loop renews, when no turn has built one yet.
pub fn session_for_credential(
    credential: &str,
    base: &str,
    client: impl Into<crate::relay::EgressClient>,
) -> Arc<Session> {
    session_for(credential, Endpoints::for_base(base), client)
}

/// Drops the sessions a credential owns; a renewed credential is a different session and each
/// renewal would otherwise leave the previous one behind.
pub fn evict_session(credential: &str) {
    if credential.is_empty() {
        return;
    }
    let prefix = format!("{credential}\0");
    SESSIONS.lock().retain(|key, _| !key.starts_with(&prefix));
}

#[cfg_attr(not(test), expect(dead_code, reason = "Go Gemini quota and rotation paths check credential session presence"))]
pub fn has_session(credential: &str) -> bool {
    let prefix = format!("{credential}\0");
    SESSIONS.lock().keys().any(|key| key.starts_with(&prefix))
}

impl Session {
    fn new(credential: &str, endpoints: Endpoints, client: crate::relay::EgressClient) -> Self {
        let session = Self {
            endpoints,
            cookie: credential.to_owned(),
            client,
            jar: Mutex::new(HashMap::new()),
            page: tokio::sync::Mutex::new(None),
            warned_no_at: AtomicBool::new(false),
        };
        // Seeded once: the jar is the one place a cookie's current value lives, and re-seeding
        // would put the pasted value back over one the site has since rotated.
        if let Some(key) = host_key(&session.endpoints.origin) {
            let cookies = credential
                .split(';')
                .filter_map(|part| {
                    let (name, value) = part.trim().split_once('=')?;
                    (!name.trim().is_empty())
                        .then(|| (name.trim().to_owned(), value.trim().to_owned()))
                })
                .collect::<Vec<_>>();
            if !cookies.is_empty() {
                session.jar.lock().insert(key, cookies);
            }
        }
        session
    }

    fn jar_header(&self, target: &str) -> String {
        let Some(key) = host_key(target) else {
            return String::new();
        };
        self.jar
            .lock()
            .get(&key)
            .map(|cookies| {
                cookies
                    .iter()
                    .map(|(name, value)| format!("{name}={value}"))
                    .collect::<Vec<_>>()
                    .join("; ")
            })
            .unwrap_or_default()
    }

    /// The session's current cookies for the site, rotated values included.
    pub fn current_cookie(&self) -> String {
        self.jar_header(&self.endpoints.origin)
    }

    fn absorb(&self, target: &str, headers: &http::HeaderMap) {
        let Some(key) = host_key(target) else { return };
        let issued = set_cookies(headers);
        if issued.is_empty() {
            return;
        }
        let mut jar = self.jar.lock();
        let cookies = jar.entry(key).or_default();
        for cookie in issued {
            let existing = cookies.iter().position(|(name, _)| *name == cookie.name);
            match (existing, cookie.deleted) {
                (Some(index), true) => {
                    cookies.remove(index);
                }
                (Some(index), false) => cookies[index].1 = cookie.value,
                (None, false) => cookies.push((cookie.name, cookie.value)),
                (None, true) => {}
            }
        }
    }

    /// Copies the session cookies to another host. A jar is per host, and an upload (or a
    /// renewal) made without them belongs to no session.
    pub fn share_credential_to(&self, target: &str) {
        let (Some(source), Some(destination)) =
            (host_key(&self.endpoints.origin), host_key(target))
        else {
            return;
        };
        if source == destination {
            return;
        }
        let mut jar = self.jar.lock();
        let shared: Vec<(String, String)> = jar
            .get(&source)
            .map(|cookies| {
                cookies
                    .iter()
                    .filter(|(name, _)| SESSION_COOKIE_NAMES.contains(&name.as_str()))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        if shared.is_empty() {
            return;
        }
        let target_cookies = jar.entry(destination).or_default();
        for (name, value) in shared {
            match target_cookies
                .iter_mut()
                .find(|(existing, _)| *existing == name)
            {
                Some(slot) => slot.1 = value,
                None => target_cookies.push((name, value)),
            }
        }
    }

    /// One request, headers in Chrome's order, cookies from the jar.
    pub async fn dispatch(
        &self,
        method: reqwest::Method,
        target: &str,
        body: Option<Vec<u8>>,
        mut values: HeaderValues,
        order: &[&str],
        timeout: Option<Duration>,
    ) -> Result<reqwest::Response, TurnError> {
        let cookie = self.jar_header(target);
        if !cookie.is_empty() {
            values.insert("cookie".into(), cookie);
        }
        let mut request = self.client.request(method, target);
        for (name, value) in payload::set_ordered(order, &values) {
            request = request.header(name, value);
        }
        if let Some(body) = body {
            request = request.body(body);
        }
        if let Some(timeout) = timeout {
            request = request.timeout(timeout);
        }
        let response = request
            .send()
            .await
            .map_err(|error| TurnError::Other(format!("gemini-web: request {target}: {error}")))?;
        self.absorb(target, response.headers());
        Ok(response)
    }

    /// An in-page XHR against the site (or the content-push host).
    pub async fn xhr(
        &self,
        target: &str,
        body: Vec<u8>,
        content_type: &str,
        extra: HeaderValues,
        timeout: Option<Duration>,
    ) -> Result<reqwest::Response, TurnError> {
        self.share_credential_to(target);
        let mut values = payload::cors_values(&self.endpoints.origin, self.endpoints.referer());
        values.extend(extra);
        if !content_type.is_empty() {
            values.insert("content-type".into(), content_type.to_owned());
        }
        self.dispatch(
            reqwest::Method::POST,
            target,
            Some(body),
            values,
            CORS_ORDER,
            timeout,
        )
        .await
    }

    pub async fn tokens(&self) -> Result<Tokens, TurnError> {
        if let Some((tokens, fetched)) = &*self.page.lock().await
            && !tokens.bl.is_empty()
            && !tokens.f_sid.is_empty()
            && fetched.elapsed() < TOKEN_TTL
        {
            return Ok(tokens.clone());
        }
        self.refresh_tokens().await
    }

    async fn refresh_tokens(&self) -> Result<Tokens, TurnError> {
        let mut page = self.page.lock().await;
        let values = payload::navigation_values(&self.endpoints.origin);
        let response = self
            .dispatch(
                reqwest::Method::GET,
                &self.endpoints.app,
                None,
                values,
                NAVIGATION_ORDER,
                Some(PAGE_TIMEOUT),
            )
            .await
            .map_err(|error| {
                TurnError::Other(format!("gemini-web: fetch {}: {error}", self.endpoints.app))
            })?;
        let status = response.status().as_u16();
        let body = response.bytes().await.map_err(|error| {
            TurnError::Other(format!("gemini-web: read {}: {error}", self.endpoints.app))
        })?;
        let html = String::from_utf8_lossy(&body[..body.len().min(4 << 20)]).into_owned();
        let capture = |pattern: &Regex| pattern.captures(&html).map(|found| found[1].to_owned());
        let (Some(bl), Some(f_sid)) = (capture(&BL), capture(&F_SID)) else {
            return Err(TurnError::Other(format!(
                "gemini-web: {} did not carry session tokens (HTTP {status})",
                self.endpoints.app
            )));
        };
        let tokens = Tokens {
            bl,
            f_sid,
            at: capture(&AT).unwrap_or_default(),
            push_id: capture(&PUSH_ID).unwrap_or_default(),
        };
        *page = Some((tokens.clone(), Instant::now()));
        Ok(tokens)
    }

    pub async fn invalidate_tokens(&self) {
        *self.page.lock().await = None;
    }

    pub async fn push_id(&self) -> String {
        self.page
            .lock()
            .await
            .as_ref()
            .map(|(tokens, _)| tokens.push_id.clone())
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| "feeds/mcudyrk2a4khkz".to_owned())
    }

    /// Runs one batchexecute RPC and returns the payload of its first `wrb.fr` envelope.
    pub async fn batch_payload(&self, rpc_id: &str, rpc_payload: &str) -> Result<Value, TurnError> {
        let tokens = self.tokens().await?;
        let body = json!([[[rpc_id, rpc_payload, null, "generic"]]]).to_string();
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("rpcids", rpc_id)
            .append_pair("source-path", "/app")
            .append_pair("hl", "en")
            .append_pair("rt", "c")
            .append_pair("bl", &tokens.bl)
            .append_pair("f.sid", &tokens.f_sid)
            .finish();
        // The registry RPC decides which models a session may use, so it carries the
        // signed-in caller's signature when the credential can produce one.
        let mut extra = HeaderValues::new();
        if let Some(authorization) =
            payload::authorization(&self.current_cookie_or_configured(), &self.endpoints.origin)
        {
            extra.insert("authorization".into(), authorization);
        }
        let response = self
            .xhr(
                &format!("{}?{query}", self.endpoints.batch),
                payload::form_body(&tokens.at, &body).into_bytes(),
                "application/x-www-form-urlencoded;charset=UTF-8",
                extra,
                Some(RPC_TIMEOUT),
            )
            .await
            .map_err(|error| TurnError::Other(format!("gemini-web: call {rpc_id}: {error}")))?;
        let status = response.status().as_u16();
        if status != 200 {
            return Err(TurnError::Status {
                status,
                operation: rpc_id.to_owned(),
            });
        }
        let decoded = response.bytes().await.map_err(|error| {
            TurnError::Other(format!("gemini-web: read {rpc_id} response: {error}"))
        })?;
        let decoded = String::from_utf8_lossy(&decoded[..decoded.len().min(8 << 20)]).into_owned();
        for line in decoded.lines() {
            if let Ok(Some(Line {
                rpc_error: Some(error),
                ..
            })) = frames::parse_line(line)
            {
                return Err(TurnError::Rpc(error));
            }
        }
        payload::decode_batch_payload(&decoded).ok_or_else(|| {
            TurnError::Other(format!("gemini-web: {rpc_id} response carried no payload"))
        })
    }

    fn current_cookie_or_configured(&self) -> String {
        let current = self.current_cookie();
        if current.is_empty() {
            self.cookie.clone()
        } else {
            current
        }
    }

    /// The registry of models this session can be answered by.
    pub async fn available_models(&self) -> Result<Vec<Model>, TurnError> {
        let parsed = |value: &Value| {
            payload::parse_registry(value).filter(|(models, ..)| !models.is_empty())
        };
        let first = self.batch_payload("otAQ7b", "[]").await?;
        if let Some((models, ..)) = parsed(&first) {
            return Ok(models);
        }
        // The cached page tokens may simply be stale.
        self.invalidate_tokens().await;
        let second = self.batch_payload("otAQ7b", "[]").await?;
        if let Some((models, ..)) = parsed(&second) {
            return Ok(models);
        }
        if self.cookie.is_empty() {
            Err(TurnError::Other(
                "gemini-web: gemini.google.com returned no model registry".into(),
            ))
        } else {
            Err(TurnError::SessionRefused)
        }
    }

    /// Sends one turn and returns the open StreamGenerate response.
    pub async fn open_turn(
        &self,
        prompt: &str,
        thinking_level: i64,
        model: &Model,
        attachments: &[Attachment],
    ) -> Result<reqwest::Response, TurnError> {
        let tokens = self.tokens().await?;
        if tokens.at.is_empty()
            && !self.cookie.is_empty()
            && !self.warned_no_at.swap(true, Ordering::Relaxed)
        {
            tracing::warn!(
                "gemini-web: the configured cookie produced no SNlM0e token; the site served an anonymous page (the cookie is likely stale or missing __Secure-1PSID)"
            );
        }
        let uuid = request_uuid();
        let mut inner = payload::build_inner(prompt, thinking_level, model.number, attachments);
        payload::set_request_uuid(&mut inner, &uuid);
        let inner_json = serde_json::to_string(&inner)
            .map_err(|error| TurnError::Other(format!("gemini-web: encode turn: {error}")))?;
        let form = json!([null, inner_json]).to_string();
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("hl", "en")
            .append_pair("_reqid", &request_id())
            .append_pair("rt", "c")
            .append_pair("bl", &tokens.bl)
            .append_pair("f.sid", &tokens.f_sid)
            .finish();
        let mut extra = HeaderValues::new();
        extra.insert(
            "x-goog-ext-525005358-jspb".into(),
            format!("[{},1]", json!(uuid)),
        );
        extra.insert("x-goog-ext-73010989-jspb".into(), "[0]".into());
        extra.insert("x-goog-ext-73010990-jspb".into(), "[0,0,0]".into());
        let header = payload::build_model_header(model, thinking_level, &tokens.f_sid);
        if !header.is_empty() {
            extra.insert("x-goog-ext-525001261-jspb".into(), header);
        }
        let response = self
            .xhr(
                &format!("{}?{query}", self.endpoints.stream),
                payload::form_body(&tokens.at, &form).into_bytes(),
                "application/x-www-form-urlencoded;charset=utf-8",
                extra,
                None,
            )
            .await
            .map_err(|error| TurnError::Other(format!("gemini-web: stream turn: {error}")))?;
        let status = response.status().as_u16();
        if status != 200 {
            return Err(TurnError::Status {
                status,
                operation: "StreamGenerate".into(),
            });
        }
        Ok(response)
    }
}

/// Yields the stream's lines while enforcing the two clocks a streamed turn needs: the wait
/// before the first line and the gap between lines once the answer is under way.
pub struct LineReader {
    response: reqwest::Response,
    buffer: Vec<u8>,
    started: bool,
    first: Duration,
    idle: Duration,
}

impl LineReader {
    pub fn new(response: reqwest::Response) -> Self {
        Self::with_timeouts(response, FIRST_BYTE_TIMEOUT, IDLE_TIMEOUT)
    }

    pub fn with_timeouts(response: reqwest::Response, first: Duration, idle: Duration) -> Self {
        Self {
            response,
            buffer: Vec::new(),
            started: false,
            first,
            idle,
        }
    }

    fn take_line(&mut self) -> Option<String> {
        while let Some(position) = self.buffer.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = self.buffer.drain(..=position).collect();
            let line = String::from_utf8_lossy(&line).trim().to_owned();
            if !line.is_empty() {
                return Some(line);
            }
        }
        None
    }

    /// The next non-empty line, or `None` once the stream ended cleanly.
    pub async fn next(&mut self) -> Result<Option<String>, TurnError> {
        loop {
            if let Some(line) = self.take_line() {
                self.started = true;
                return Ok(Some(line));
            }
            let timeout = if self.started { self.idle } else { self.first };
            let chunk: Option<Bytes> =
                match tokio::time::timeout(timeout, self.response.chunk()).await {
                    Ok(Ok(chunk)) => chunk,
                    Ok(Err(error)) => {
                        return Err(TurnError::Other(format!(
                            "gemini-web: read stream: {error}"
                        )));
                    }
                    Err(_) if !self.started => {
                        return Err(TurnError::Other(format!(
                            "gemini-web: gemini.google.com sent no stream bytes within {}s",
                            self.first.as_secs()
                        )));
                    }
                    Err(_) => {
                        return Err(TurnError::Other(format!(
                            "gemini-web: the answer stream stalled — no frames for {}s",
                            self.idle.as_secs()
                        )));
                    }
                };
            match chunk {
                Some(chunk) => {
                    self.started = true;
                    self.buffer.extend_from_slice(&chunk);
                    if self.buffer.len() > 8 << 20 && !self.buffer.contains(&b'\n') {
                        return Err(TurnError::Other(
                            "gemini-web: stream line exceeds 8 MiB".into(),
                        ));
                    }
                }
                None => {
                    // A final line without a trailing newline is still a line.
                    let rest = String::from_utf8_lossy(&std::mem::take(&mut self.buffer))
                        .trim()
                        .to_owned();
                    return Ok((!rest.is_empty()).then_some(rest));
                }
            }
        }
    }
}
