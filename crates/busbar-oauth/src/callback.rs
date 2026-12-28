//! OAuth callback page, the relay that hands its result to the dashboard, and the reconnect
//! bindings (Go `handlers/oauth/callback.go`).

use axum::{
    Json,
    extract::Query,
    http::{HeaderValue, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use serde_json::json;
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex, MutexGuard},
    time::{Duration, Instant},
};

const RELAY_TTL: Duration = Duration::from_secs(10 * 60);
const RELAY_MAX_ENTRIES: usize = 64;
const RELAY_MAX_VALUE_LEN: usize = 4096;
const CALLBACK_PAGE: &str = include_str!("callback_page.html");

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RelayEntry {
    pub raw: String,
    /// `raw` is a token rather than an authorization code (`POST /api/oauth/relay` only).
    pub token: bool,
    pub error_code: String,
    pub error_desc: String,
}

struct Stored<T> {
    value: T,
    at: Instant,
}

/// What the callback page saw, keyed by OAuth `state`, plus which `state`s belong to a reconnect of
/// an existing connection. Both expire after ten minutes and are capped at 64 entries.
#[derive(Default)]
pub(crate) struct CallbackRelay {
    entries: HashMap<String, Stored<RelayEntry>>,
    reconnect: HashMap<String, Stored<String>>,
}

fn insert_bounded<T>(map: &mut HashMap<String, Stored<T>>, key: &str, value: T, now: Instant) {
    if !map.contains_key(key) && map.len() >= RELAY_MAX_ENTRIES {
        let oldest = map.iter().min_by_key(|(_, stored)| stored.at).map(|(key, _)| key.clone());
        if let Some(oldest) = oldest {
            map.remove(&oldest);
        }
    }
    map.insert(key.to_owned(), Stored { value, at: now });
}

impl CallbackRelay {
    fn prune(&mut self, now: Instant) {
        self.entries.retain(|_, stored| now.duration_since(stored.at) <= RELAY_TTL);
    }

    pub(crate) fn record(&mut self, state: &str, raw: &str, error_code: &str, error_desc: &str) {
        if state.is_empty() || (raw.is_empty() && error_code.is_empty()) {
            return;
        }
        if [state, raw, error_code, error_desc].iter().any(|value| value.len() > RELAY_MAX_VALUE_LEN) {
            return;
        }
        let now = Instant::now();
        self.prune(now);
        insert_bounded(
            &mut self.entries,
            state,
            RelayEntry { raw: raw.into(), token: false, error_code: error_code.into(), error_desc: error_desc.into() },
            now,
        );
    }

    /// One-shot: the entry is gone after it is read.
    pub(crate) fn take(&mut self, state: &str) -> Option<RelayEntry> {
        if state.is_empty() {
            return None;
        }
        self.prune(Instant::now());
        self.entries.remove(state).map(|stored| stored.value)
    }

    /// Ties an authorize `state` to the connection a re-login must update.
    pub(crate) fn bind_reconnect(&mut self, state: &str, connection_id: &str) {
        if state.is_empty() || connection_id.is_empty() {
            return;
        }
        let now = Instant::now();
        self.reconnect.retain(|_, stored| now.duration_since(stored.at) <= RELAY_TTL);
        insert_bounded(&mut self.reconnect, state, connection_id.to_owned(), now);
    }

    /// One-shot: the binding is consumed even when it has expired.
    pub(crate) fn take_reconnect(&mut self, state: &str) -> Option<String> {
        if state.is_empty() {
            return None;
        }
        let stored = self.reconnect.remove(state)?;
        (Instant::now().duration_since(stored.at) <= RELAY_TTL).then_some(stored.value)
    }
}

pub(crate) static RELAY: LazyLock<Arc<Mutex<CallbackRelay>>> =
    LazyLock::new(|| Arc::new(Mutex::default()));

pub(crate) fn lock(relay: &Mutex<CallbackRelay>) -> MutexGuard<'_, CallbackRelay> {
    relay.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(crate) fn relay() -> MutexGuard<'static, CallbackRelay> {
    lock(&RELAY)
}

fn first_non_empty<'a>(values: impl IntoIterator<Item = &'a str>) -> &'a str {
    values.into_iter().find(|value| !value.is_empty()).unwrap_or_default()
}

const CODE_KEYS: [&str; 5] = ["code", "access_token", "token", "refreshToken", "refresh_token"];

/// The code alone when it is the only parameter besides `state`; otherwise the whole query, so a
/// provider that returns several values loses none of them.
fn extract_callback_raw(query: &[(String, String)], raw_query: &str) -> String {
    let get = |key: &str| {
        query
            .iter()
            .find(|(name, _)| name == key)
            .map_or("", |(_, value)| value.as_str())
    };
    let code = first_non_empty(CODE_KEYS.iter().map(|key| get(key)));
    let mut extra = 0;
    let mut seen = std::collections::HashSet::new();
    for (key, _) in query {
        if !seen.insert(key.as_str()) {
            continue;
        }
        let value = first_non_empty(query.iter().filter(|(name, _)| name == key).map(|(_, value)| value.as_str()));
        if value.is_empty() || key == "state" {
            continue;
        }
        if !(CODE_KEYS.contains(&key.as_str()) && value == code) {
            extra += 1;
        }
    }
    if !code.is_empty() && extra == 0 {
        return code.to_owned();
    }
    raw_query.trim_start_matches(['?', '#', '&']).to_owned()
}

fn page_headers() -> [(header::HeaderName, HeaderValue); 3] {
    [
        (header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8")),
        (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        (
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'"),
        ),
    ]
}

/// GET /callback: records what the provider sent for the dashboard to pick up, then shows the page.
pub(crate) fn serve_page(relay: &Mutex<CallbackRelay>, uri: &Uri) -> Response {
    let raw_query = uri.query().unwrap_or_default();
    let query: Vec<(String, String)> = url::form_urlencoded::parse(raw_query.as_bytes())
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    let get = |keys: &[&str]| {
        first_non_empty(keys.iter().map(|key| {
            query.iter().find(|(name, _)| name == key).map_or("", |(_, value)| value.as_str())
        }))
        .to_owned()
    };
    let state = get(&["state"]);
    let error_code = get(&["error", "error_code", "errorCode"]);
    let error_desc = get(&["error_description", "error_desc", "message"]);
    let raw = if error_code.is_empty() { extract_callback_raw(&query, raw_query) } else { String::new() };
    if !state.is_empty() && (!error_code.is_empty() || !raw.is_empty()) {
        lock(relay).record(&state, &raw, &error_code, &error_desc);
    }
    (page_headers(), CALLBACK_PAGE).into_response()
}

/// GET /api/oauth/callback-result: the one-shot hand-off of what the callback page saw.
pub(crate) fn serve_result(relay: &Mutex<CallbackRelay>, query: &HashMap<String, String>) -> Response {
    let state = query.get("state").map_or("", |state| state.trim());
    if state.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "missing state"}))).into_response();
    }
    let body = match lock(relay).take(state) {
        Some(entry) => json!({
            "found": true,
            "state": state,
            "raw": entry.raw,
            "error": entry.error_code,
            "errorDesc": entry.error_desc,
        }),
        None => json!({"found": false}),
    };
    ([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

/// Caps of `POST /api/oauth/relay`: an oversized member counts as absent.
const POST_STATE_MAX: usize = 512;
const POST_CODE_MAX: usize = 16_000;
const POST_DESC_MAX: usize = 2048;

/// POST /api/oauth/relay: a popup that cannot reach its opener leaves the result here. Stored
/// with what `/callback` records, so either read route hands it out once.
pub(crate) fn serve_relay_post(relay: &Mutex<CallbackRelay>, body: &[u8]) -> Response {
    let refuse = |message: &str| {
        (StatusCode::BAD_REQUEST, Json(json!({"error": message}))).into_response()
    };
    let Ok(body) = serde_json::from_slice::<serde_json::Value>(body) else {
        return refuse("Invalid request body");
    };
    let text = |key: &str, max: usize| {
        body.get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty() && value.len() <= max)
            .unwrap_or_default()
    };
    let state = text("state", POST_STATE_MAX);
    let code = text("code", POST_CODE_MAX);
    let token = text("token", POST_CODE_MAX);
    let error_code = text("error", POST_STATE_MAX);
    if state.is_empty() || (code.is_empty() && token.is_empty() && error_code.is_empty()) {
        return refuse("Missing state or result");
    }
    let entry = RelayEntry {
        raw: first_non_empty([code, token]).into(),
        token: code.is_empty() && !token.is_empty(),
        error_code: error_code.into(),
        error_desc: text("errorDescription", POST_DESC_MAX).into(),
    };
    let now = Instant::now();
    let mut relay = lock(relay);
    relay.prune(now);
    insert_bounded(&mut relay.entries, state, entry, now);
    Json(json!({"ok": true})).into_response()
}

/// GET /api/oauth/relay?state=: the entry once, else `{pending:true}`.
pub(crate) fn serve_relay_get(relay: &Mutex<CallbackRelay>, query: &HashMap<String, String>) -> Response {
    let state = query.get("state").map_or("", |state| state.trim());
    if state.is_empty() || state.len() > POST_STATE_MAX {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "Missing state"}))).into_response();
    }
    let Some(entry) = lock(relay).take(state) else {
        return Json(json!({"pending": true})).into_response();
    };
    let mut body = json!({"state": state});
    let result_key = if entry.token { "token" } else { "code" };
    for (key, value) in [
        (result_key, entry.raw),
        ("error", entry.error_code),
        ("errorDescription", entry.error_desc),
    ] {
        if !value.is_empty() {
            body[key] = json!(value);
        }
    }
    Json(body).into_response()
}

pub(crate) async fn relay_post(body: axum::body::Bytes) -> Response {
    serve_relay_post(&RELAY, &body)
}

pub(crate) async fn relay_get(Query(query): Query<HashMap<String, String>>) -> Response {
    serve_relay_get(&RELAY, &query)
}

pub(crate) async fn callback_page(uri: Uri) -> Response {
    serve_page(&RELAY, &uri)
}

/// HEAD /callback: the page's headers only, nothing recorded.
pub(crate) async fn callback_head() -> Response {
    (page_headers(), "").into_response()
}

pub(crate) async fn callback_result(Query(query): Query<HashMap<String, String>>) -> Response {
    serve_result(&RELAY, &query)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn get(uri: &str) -> Uri {
        uri.parse().unwrap()
    }

    async fn text(response: Response) -> (StatusCode, axum::http::HeaderMap, String) {
        let (status, headers) = (response.status(), response.headers().clone());
        let body = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
        (status, headers, String::from_utf8_lossy(&body).into_owned())
    }

    async fn poll(relay: &Mutex<CallbackRelay>, state: &str) -> Value {
        let query = HashMap::from([("state".to_owned(), state.to_owned())]);
        let (status, _, body) = text(serve_result(relay, &query)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        serde_json::from_str(&body).unwrap()
    }

    // go: internal/handlers/oauth/callback_test.go::TestHandleCallbackPage_ok
    #[tokio::test]
    async fn the_page_is_html_with_the_copy_ui() {
        let relay = Mutex::default();
        let (status, headers, body) = text(serve_page(&relay, &get("/callback?code=abc123&state=s1"))).await;
        assert_eq!(status, StatusCode::OK);
        assert!(headers[header::CONTENT_TYPE].to_str().unwrap().contains("text/html"));
        for want in ["OAuth callback", r#"id="code""#, "Copy", "paste"] {
            assert!(body.contains(want), "callback page missing {want:?}");
        }
    }

    // go: internal/handlers/oauth/callback_test.go::TestHandleCallbackPage_noReflection
    #[tokio::test]
    async fn the_page_never_reflects_query_input() {
        let relay = Mutex::default();
        let payload = "<script>alert(1)</script>";
        let (_, _, body) = text(serve_page(&relay, &get(&format!("/callback?code={}", urlencoding::encode(payload))))).await;
        assert!(!body.contains(payload), "callback page reflects query input (XSS)");
    }

    // go: internal/handlers/oauth/callback_test.go::TestHandleCallbackPage_methodNotAllowed
    #[tokio::test]
    async fn only_get_and_head_reach_the_page() {
        use axum::{Router, body::Body, http::Request, routing::get as route};
        use tower::ServiceExt;
        let router = Router::new().route("/callback", route(callback_page).head(callback_head));
        let response = router
            .oneshot(Request::post("/callback").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    }

    // go: internal/handlers/oauth/callback_test.go::TestCallbackRelay_RecordAndConsume
    #[tokio::test]
    async fn the_relay_records_and_consumes() {
        // one-shot code relay across origins
        let relay = Mutex::default();
        let (status, _, body) = text(serve_page(&relay, &get("http://localhost:20130/callback?code=abc123&state=s1"))).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("127.0.0.1"), "callbackPage missing loopback peer 127.0.0.1 postMessage handling");
        let result = poll(&relay, "s1").await;
        assert_eq!(
            (result["found"].as_bool(), result["state"].as_str(), result["raw"].as_str(), result["error"].as_str()),
            (Some(true), Some("s1"), Some("abc123"), Some(""))
        );
        assert_eq!(poll(&relay, "s1").await["found"], false, "one-shot removal");

        // error callback is relayed
        let relay = Mutex::default();
        text(serve_page(&relay, &get("/callback?error=access_denied&error_description=User+denied&state=s2"))).await;
        let result = poll(&relay, "s2").await;
        assert_eq!(
            (result["found"].as_bool(), result["error"].as_str(), result["errorDesc"].as_str()),
            (Some(true), Some("access_denied"), Some("User denied"))
        );

        // multi-param query preserves the full raw query
        let relay = Mutex::default();
        text(serve_page(&relay, &get("/callback?refreshToken=tok&loginHost=api.trae.ai&state=s3"))).await;
        let result = poll(&relay, "s3").await;
        assert_eq!(result["raw"], "refreshToken=tok&loginHost=api.trae.ai&state=s3");

        // missing state returns 400
        let relay: Mutex<CallbackRelay> = Mutex::default();
        let (status, _, _) = text(serve_result(&relay, &HashMap::new())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        // expired entry returns found=false
        let relay = Mutex::default();
        lock(&relay).record("s-old", "code-old", "", "");
        lock(&relay).entries.get_mut("s-old").unwrap().at =
            Instant::now().checked_sub(RELAY_TTL + Duration::from_secs(1)).unwrap();
        assert_eq!(poll(&relay, "s-old").await["found"], false, "expired relay");

        // bounded eviction caps entries and rejects oversized code
        let relay = Mutex::default();
        for index in 0..RELAY_MAX_ENTRIES + 10 {
            lock(&relay).record(&format!("s-{index}"), "c", "", "");
        }
        assert!(lock(&relay).entries.len() <= RELAY_MAX_ENTRIES);
        let big = "x".repeat(RELAY_MAX_VALUE_LEN + 1);
        text(serve_page(&relay, &get(&format!("/callback?code={big}&state=s-big")))).await;
        assert!(lock(&relay).take("s-big").is_none(), "oversized callback code must not be stored");
    }

    #[test]
    fn reconnect_bindings_are_one_shot() {
        let mut relay = CallbackRelay::default();
        relay.bind_reconnect("s1", "conn-1");
        assert_eq!(relay.take_reconnect("s1").as_deref(), Some("conn-1"));
        assert_eq!(relay.take_reconnect("s1"), None);
        relay.bind_reconnect("", "conn");
        relay.bind_reconnect("s2", "");
        assert_eq!(relay.take_reconnect("s2"), None);
    }
}
