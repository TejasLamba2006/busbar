use std::sync::Arc;

use axum::{
    body::Body,
    extract::State,
    http::{HeaderName, HeaderValue, Request, StatusCode, Uri},
    middleware::Next,
    response::{IntoResponse, Response},
};
use busbar_auth::{
    AuthenticatedApiKey,
    client_routes::Principal,
    middleware::ratelimit::{RateLimitState, require_rate_limit},
};
use busbar_db::repo::Repo;

use crate::AppState;

/// The address as the client wrote it, on a request whose `/v1/` was stripped.
#[derive(Clone)]
pub(crate) struct AskedUri(pub Uri);

/// Go `RequestLogger`: strip every repeated leading `/v1/` before routing, so
/// `/v1/chat/completions` and `/v1/v1/chat/completions` hit `/chat/completions`. Node also serves
/// them under `/api/v1/` and `/api/v1beta/`; stripping `/api` here keeps every rule on the path it
/// is written for.
/// Must wrap the whole router: `Router::layer` runs after route matching.
pub(crate) fn normalize_v1(mut request: Request<Body>) -> Request<Body> {
    let path = request.uri().path();
    let mut rest = path
        .strip_prefix("/api")
        .filter(|rest| rest.starts_with("/v1/") || rest.starts_with("/v1beta/"))
        .unwrap_or(path);
    while rest.len() > 3 && rest.starts_with("/v1/") {
        rest = &rest[3..];
    }
    if rest.len() != path.len() {
        let rewritten = match request.uri().query() {
            Some(query) => format!("{rest}?{query}"),
            None => rest.to_owned(),
        };
        if let Ok(uri) = rewritten.parse() {
            let asked = std::mem::replace(request.uri_mut(), uri);
            request.extensions_mut().insert(AskedUri(asked));
        }
    }
    request
}

pub(crate) async fn api_key_gate(
    State(state): State<AppState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    busbar_auth::require_api_key(State(state.auth.clone()), request, next).await
}

/// A playground turn spends a key (a client's own, or the one the operator picked with
/// `?keyId=`), so it passes the same admission as that key's API calls: rate, concurrency, quota
/// and budget limits.
pub(crate) async fn playground_limits(
    State((repo, limits)): State<(Arc<Repo>, RateLimitState)>,
    mut request: Request<Body>,
    next: Next,
) -> Response {
    let spends = request.method() == axum::http::Method::POST
        && request.uri().path().starts_with("/api/playground/");
    if !spends {
        return next.run(request).await;
    }
    let (id, client) = match request.extensions().get::<Principal>() {
        Some(Principal::Client(session)) => (session.key_id.clone(), true),
        _ => {
            let query = request.uri().query().unwrap_or_default();
            match url::form_urlencoded::parse(query.as_bytes()).find(|(name, _)| name == "keyId") {
                Some((_, id)) if !id.is_empty() => (id.into_owned(), false),
                // The chat route also takes `keyId` in its body (old form); the same key pays.
                _ if request.uri().path() == "/api/playground/chat" => {
                    #[derive(serde::Deserialize)]
                    struct Turn {
                        #[serde(rename = "keyId")]
                        key_id: Option<String>,
                    }
                    let (parts, body) = request.into_parts();
                    let Ok(body) = axum::body::to_bytes(body, usize::MAX).await else {
                        return StatusCode::BAD_REQUEST.into_response();
                    };
                    let id = serde_json::from_slice::<Turn>(&body).ok().and_then(|turn| turn.key_id);
                    request = Request::from_parts(parts, Body::from(body));
                    match id {
                        Some(id) if !id.is_empty() => (id, false),
                        _ => return next.run(request).await,
                    }
                }
                _ => return next.run(request).await,
            }
        }
    };
    let key = tokio::task::spawn_blocking(move || repo.get_api_key_by_id(&id)).await;
    match key {
        Ok(Ok(Some(key))) => {
            request.extensions_mut().insert(AuthenticatedApiKey(key));
            require_rate_limit(State(limits), request, next).await
        }
        // The handler names what is wrong with a key the operator picked.
        _ if !client => next.run(request).await,
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Longest a request waits for the usage writer before it is refused.
pub(crate) const WRITER_PATIENCE: std::time::Duration = std::time::Duration::from_secs(30);

/// Holds a new request back, before it reaches a provider, while the database is behind with the
/// rows of earlier ones: every request is recorded, so requests cannot outrun the writer.
pub(crate) async fn wait_for_the_usage_writer(
    State((writer, patience)): State<(busbar_db::usage::UsageWriter, std::time::Duration)>,
    request: Request<Body>,
    next: Next,
) -> Response {
    if request.method() == axum::http::Method::POST && !writer.room(patience).await {
        tracing::error!(?patience, "request refused: the usage writer has been behind for too long");
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            [("retry-after", "10")],
            axum::Json(serde_json::json!({"error": {
                "message": "the database is not keeping up with requests, try again shortly",
                "type": "server_error",
                "code": "service_unavailable",
            }})),
        )
            .into_response();
    }
    next.run(request).await
}

pub(crate) async fn admin_gate(
    State(state): State<AppState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    busbar_auth::require_admin_auth(State(state.auth.clone()), request, next).await
}

pub(crate) async fn dashboard_page_gate(
    State(state): State<AppState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    busbar_auth::require_dashboard_page(State(state.auth.clone()), request, next).await
}

/// Request headers a client set up for a 9Router build still work: each is read under its Busbar
/// name, which wins when both are sent. The old spelling goes no further.
pub(crate) async fn adopt_old_headers(mut request: Request<Body>, next: Next) -> Response {
    const OLD: &str = "x-9router-";
    if request.headers().keys().any(|name| name.as_str().starts_with(OLD)) {
        let headers = request.headers_mut();
        let old: Vec<HeaderName> = headers.keys().filter(|name| name.as_str().starts_with(OLD)).cloned().collect();
        for name in old {
            let Some(value) = headers.remove(&name) else { continue };
            if let Ok(new) = HeaderName::try_from(format!("x-busbar-{}", &name.as_str()[OLD.len()..])) {
                headers.entry(new).or_insert(value);
            }
        }
    }
    next.run(request).await
}

pub(crate) async fn cors_go_compatible(request: Request<Body>, next: Next) -> Response {
    let public_cors = matches!(
        request.uri().path(),
        "/health" | "/api/health" | "/api/tags" | "/tags"
    );
    if public_cors && request.method() == axum::http::Method::OPTIONS {
        return (
            StatusCode::NO_CONTENT,
            [
                ("access-control-allow-origin", "*"),
                ("access-control-allow-methods", "GET, OPTIONS"),
                ("access-control-allow-headers", "*"),
            ],
        )
            .into_response();
    }
    let mut response = next.run(request).await;
    if public_cors {
        response
            .headers_mut()
            .insert("access-control-allow-origin", HeaderValue::from_static("*"));
        response.headers_mut().insert(
            "access-control-allow-methods",
            HeaderValue::from_static("GET, OPTIONS"),
        );
        response.headers_mut().insert(
            "access-control-allow-headers",
            HeaderValue::from_static("*"),
        );
    }
    response
}



#[cfg(test)]
mod old_header_tests {
    use super::*;
    use tower::ServiceExt;

    #[tokio::test]
    async fn a_9router_request_header_is_read_under_the_new_name_which_wins() {
        let seen = |request: Request<Body>| async move {
            let app = axum::Router::new()
                .route("/", axum::routing::get(|headers: axum::http::HeaderMap| async move { format!("{headers:?}") }))
                .layer(axum::middleware::from_fn(adopt_old_headers));
            let body = app.oneshot(request).await.unwrap().into_body();
            String::from_utf8(axum::body::to_bytes(body, 4096).await.unwrap().to_vec()).unwrap()
        };
        let old = Request::get("/").header("x-9router-cache", "bypass").body(Body::empty()).unwrap();
        let got = seen(old).await;
        assert!(got.contains(r#""x-busbar-cache": "bypass""#) && !got.contains("9router"), "{got}");
        let both = Request::get("/").header("x-9router-cache", "old").header("x-busbar-cache", "new").body(Body::empty()).unwrap();
        let got = seen(both).await;
        assert!(got.contains(r#""x-busbar-cache": "new""#) && !got.contains("old"), "{got}");
    }
}

#[cfg(test)]
mod usage_writer_tests {
    use super::*;
    use std::time::Duration;
    use tower::ServiceExt;

    #[tokio::test]
    async fn new_requests_wait_for_the_usage_writer_and_are_refused_when_it_is_stuck() {
        let dir = tempfile::tempdir().unwrap();
        let db = busbar_db::Db::open(dir.path().join("data.sqlite")).unwrap();
        busbar_db::schema::ensure_core_schema(&db).unwrap();
        let writer = busbar_db::usage::UsageWriter::new(std::sync::Arc::new(busbar_db::repo::Repo::new(db)));
        let app = |patience| {
            axum::Router::new()
                .route("/", axum::routing::get(|| async { "read" }).post(|| async { "served" }))
                .layer(axum::middleware::from_fn_with_state((writer.clone(), patience), wait_for_the_usage_writer))
        };
        let post = || Request::post("/").body(Body::empty()).unwrap();
        let (release, parked) = std::sync::mpsc::channel::<()>();
        writer.defer(move |_| {
            let _ = parked.recv();
        });
        for _ in 0..3000 {
            writer.defer(|_| {});
        }

        let refused = app(Duration::from_millis(50)).oneshot(post()).await.unwrap();
        assert_eq!(refused.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(refused.headers()["retry-after"], "10");
        // Reading writes no row.
        let read = app(Duration::from_millis(50)).oneshot(Request::get("/").body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(read.status(), StatusCode::OK);

        let waiting = tokio::spawn(app(Duration::from_secs(30)).oneshot(post()));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!waiting.is_finished());
        release.send(()).unwrap();
        assert_eq!(waiting.await.unwrap().unwrap().status(), StatusCode::OK);
    }
}
