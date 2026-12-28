//! Request logging (Go `middleware/logging.go`).

use std::time::Instant;

use axum::{body::Body, extract::Request, middleware::Next, response::Response};

/// Logs request fields at Go-compatible levels; path rewriting belongs to outer router normalization.
pub async fn request_logger(request: Request<Body>, next: Next) -> Response {
    let start = Instant::now();
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let id = request.headers().get("x-request-id").and_then(|id| id.to_str().ok());
    let id = id.unwrap_or_default().to_owned();
    let response = next.run(request).await;
    let status = response.status().as_u16();
    let duration = format!("{:?}", start.elapsed());
    let message = format!("{method} {path}");
    if status >= 500 {
        tracing::error!(target: "request", status, %duration, id, "{message}");
    } else if is_quiet_path(&path) {
        tracing::debug!(target: "request", status, %duration, id, "{message}");
    } else if status >= 400 {
        tracing::warn!(target: "request", status, %duration, id, "{message}");
    } else {
        tracing::info!(target: "request", status, %duration, id, "{message}");
    }
    response
}

/// Routine UI assets and dashboard polling endpoints that must not flood INFO/WARN logs.
pub fn is_quiet_path(path: &str) -> bool {
    path.starts_with("/providers/")
        || path.starts_with("/assets/")
        || matches!(
            path,
            "/favicon.ico"
                | "/favicon.svg"
                | "/icons.svg"
                | "/api/connections"
                | "/api/provider-nodes"
                | "/api/usage/stats"
                | "/api/usage/stream"
                | "/usage/stream"
                | "/health"
                | "/api/tunnel/status"
        )
}


#[cfg(test)]
mod tests {
    use super::*;

    // go: internal/middleware/logging_test.go::TestIsQuietPath
    #[test]
    fn quiet_paths_are_assets_and_polling_endpoints() {
        for path in [
            "/providers/claude.png",
            "/providers/inference.dahl.global.png",
            "/assets/index.js",
            "/favicon.ico",
            "/favicon.svg",
            "/icons.svg",
            "/api/connections",
            "/api/provider-nodes",
            "/api/usage/stats",
            "/api/usage/stream",
            "/usage/stream",
            "/health",
            "/api/tunnel/status",
        ] {
            assert!(is_quiet_path(path), "{path}");
        }
        for path in [
            "/v1/chat/completions",
            "/chat/completions",
            "/v1/messages",
            "/v1/models",
            "/api/keys",
            "/api/combos",
        ] {
            assert!(!is_quiet_path(path), "{path}");
        }
    }

    // go: internal/middleware/logging_test.go::TestRequestLogger_ServesAndPassesThrough
    #[tokio::test]
    async fn request_logger_passes_handler_status_and_body_through() {
        use axum::{Router, body::Body, http::{Request, StatusCode}, middleware, routing::get};
        use tower::ServiceExt;

        let app = Router::new()
            .route("/v1/api/usage/stats", get(|| async { (StatusCode::OK, "ok") }))
            .layer(middleware::from_fn(request_logger));
        let response = app
            .oneshot(Request::get("/v1/api/usage/stats").body(Body::empty()).expect("request"))
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(axum::body::to_bytes(response.into_body(), 64).await.expect("body"), "ok");
    }
}
