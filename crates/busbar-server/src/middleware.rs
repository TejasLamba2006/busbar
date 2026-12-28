use std::sync::Arc;

use axum::{
    body::Body,
    extract::State,
    http::{HeaderName, HeaderValue, Request, StatusCode},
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
            *request.uri_mut() = uri;
        }
    }
    request
}

pub(crate) async fn api_key_gate(
    State(state): State<AppState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    busbar_auth::require_api_key(State(state.auth), request, next).await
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

pub(crate) async fn admin_gate(
    State(state): State<AppState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    busbar_auth::require_admin_auth(State(state.auth), request, next).await
}

pub(crate) async fn dashboard_page_gate(
    State(state): State<AppState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    busbar_auth::require_dashboard_page(State(state.auth), request, next).await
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
