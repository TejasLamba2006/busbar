//! `X-Request-ID` correlation (Go `middleware/request_id.go`).

use axum::{
    body::Body,
    http::{HeaderValue, Request},
    middleware::Next,
    response::Response,
};
use rand::RngCore;

pub const HEADER: &str = "x-request-id";

/// The request's correlation id, stored as a request extension.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestId(pub String);

fn generate() -> String {
    let mut bytes = [0u8; 6];
    rand::rng().fill_bytes(&mut bytes);
    format!("req_{}", hex::encode(bytes))
}

/// Keeps an incoming `X-Request-ID` or mints one, exposes it to handlers and echoes it back.
pub async fn request_id(mut request: Request<Body>, next: Next) -> Response {
    let id = request
        .headers()
        .get(HEADER)
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .map_or_else(generate, str::to_owned);
    request.extensions_mut().insert(RequestId(id.clone()));
    let mut response = next.run(request).await;
    if let Ok(value) = HeaderValue::from_str(&id) {
        response.headers_mut().insert(HEADER, value);
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, extract::Extension, middleware::from_fn, routing::get};
    use tower::ServiceExt;

    async fn echo(Extension(id): Extension<RequestId>) -> String {
        id.0
    }

    fn app() -> Router {
        Router::new()
            .route("/v1/models", get(echo))
            .layer(from_fn(request_id))
    }

    // go: internal/middleware/request_id_test.go::TestRequestIDMiddleware_Generated
    #[tokio::test]
    async fn generated_when_absent() {
        let response = app()
            .oneshot(Request::get("/v1/models").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let header = response.headers()[HEADER].to_str().unwrap().to_owned();
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        assert!(
            header.starts_with("req_") && header.len() == 4 + 12,
            "{header}"
        );
        assert_eq!(
            body,
            header.as_bytes(),
            "handler sees the same id the client gets"
        );
    }

    // go: internal/middleware/request_id_test.go::TestRequestIDMiddleware_Preserved
    #[tokio::test]
    async fn incoming_id_is_preserved() {
        let response = app()
            .oneshot(
                Request::get("/v1/models")
                    .header("X-Request-ID", "custom-req-id-12345")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.headers()[HEADER], "custom-req-id-12345");
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        assert_eq!(body, "custom-req-id-12345");
    }
}
