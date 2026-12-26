use axum::{
    body::Body,
    extract::State,
    http::{HeaderValue, Request, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};

use crate::AppState;

/// Go `RequestLogger`: strip every repeated leading `/v1/` before routing, so
/// `/v1/chat/completions` and `/v1/v1/chat/completions` hit `/chat/completions`.
/// Must wrap the whole router: `Router::layer` runs after route matching.
pub(crate) fn normalize_v1(mut request: Request<Body>) -> Request<Body> {
    let path = request.uri().path();
    let mut rest = path;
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
    nr_auth::require_api_key(State(state.auth), request, next).await
}

pub(crate) async fn admin_gate(
    State(state): State<AppState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    nr_auth::require_admin_auth(State(state.auth), request, next).await
}

pub(crate) async fn dashboard_page_gate(
    State(state): State<AppState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    nr_auth::require_dashboard_page(State(state.auth), request, next).await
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


