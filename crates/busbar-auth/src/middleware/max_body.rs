//! Request body ceilings (Go `middleware/max_body.go`).

use crate::errors::json_error;
use axum::{
    body::Body,
    extract::{Request, State},
    http::StatusCode,
    middleware::Next,
    response::Response,
};
use http_body_util::LengthLimitError;
use std::error::Error;

/// Ceiling for the JSON APIs (chat, embeddings, dashboard CRUD).
pub const DEFAULT_MAX_BODY_SIZE: i64 = 10 * 1024 * 1024;
/// Ceiling for multipart media uploads; deliberately separate so JSON endpoints keep the small one.
pub const MEDIA_MAX_BODY_SIZE: i64 = 128 * 1024 * 1024;
/// Operator override for [`DEFAULT_MAX_BODY_SIZE`], in MiB.
pub const MAX_JSON_BODY_SIZE_ENV: &str = "MAX_JSON_BODY_SIZE_MB";
/// Bounds the override so a typo cannot make the limit effectively unlimited.
pub const MAX_JSON_BODY_SIZE_CEILING_MB: i64 = 1024;

/// JSON body ceiling: the default when the env var is unset/blank, otherwise the configured whole
/// number of MiB. Anything else is an error so a bad setting fails the boot.
pub fn json_body_limit_from_env() -> Result<i64, String> {
    let raw = std::env::var(MAX_JSON_BODY_SIZE_ENV).unwrap_or_default();
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(DEFAULT_MAX_BODY_SIZE);
    }
    match raw.parse::<i64>() {
        Ok(mb) if (1..=MAX_JSON_BODY_SIZE_CEILING_MB).contains(&mb) => Ok(mb << 20),
        _ => Err(format!(
            "invalid {MAX_JSON_BODY_SIZE_ENV}={raw:?}: want a whole number of MiB between 1 and {MAX_JSON_BODY_SIZE_CEILING_MB}"
        )),
    }
}

/// Raises the body limit for a request path suffix.
#[derive(Clone, Debug)]
pub struct BodyLimitRule {
    /// Matches the end of the path, so `/videos/generations` also covers `/v1/...` prefixes.
    pub suffix: &'static str,
    /// A rule lower than the default is ignored: overrides only raise.
    pub max_bytes: i64,
}

pub fn media_body_limit_rules() -> Vec<BodyLimitRule> {
    [
        "/videos/generations",
        "/videos/edits",
        "/videos/extensions",
        "/audio/transcriptions",
        // Attachments: the playground caps these at 50 MB itself.
        "/api/playground/chat",
        "/api/playground/stt",
    ]
    .into_iter()
    .map(|suffix| BodyLimitRule {
        suffix,
        max_bytes: MEDIA_MAX_BODY_SIZE,
    })
    .collect()
}

/// The default unless a rule suffix matches and asks for more.
pub fn body_limit_for_path(path: &str, default_bytes: i64, rules: &[BodyLimitRule]) -> i64 {
    let trimmed = path.trim_end_matches('/');
    rules
        .iter()
        .find(|rule| trimmed.ends_with(rule.suffix) && rule.max_bytes > default_bytes)
        .map_or(default_bytes, |rule| rule.max_bytes)
}

/// The ceiling applied to a request, stored as a request extension so a handler that trips it
/// can name the number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BodyLimit(pub i64);

/// Go `MaxBodyByPath`: JSON routes get the configured ceiling, media routes a larger one. The body is
/// read up to the ceiling here so every handler, whatever cap it reads with, sees an over-limit
/// request as the same 413 naming the ceiling.
pub async fn max_body_by_path(
    State(json_limit): State<i64>,
    request: Request,
    next: Next,
) -> Response {
    let limit = body_limit_for_path(request.uri().path(), json_limit, &media_body_limit_rules());
    let (parts, body) = request.into_parts();
    let ceiling = usize::try_from(limit).unwrap_or(usize::MAX);
    let bytes = match axum::body::to_bytes(body, ceiling).await {
        Ok(bytes) => bytes,
        Err(error) => return write_body_read_error(&error, Some(BodyLimit(limit))),
    };
    let mut request = Request::from_parts(parts, Body::from(bytes));
    request.extensions_mut().insert(BodyLimit(limit));
    next.run(request).await
}

/// True when the error chain contains the limiter's overflow error.
pub fn is_body_too_large(error: &(dyn Error + 'static)) -> bool {
    let mut current = Some(error);
    while let Some(error) = current {
        if error.is::<LengthLimitError>() {
            return true;
        }
        current = error.source();
    }
    false
}

/// Turns a failed body read into a response: an over-limit body is a 413 naming the ceiling,
/// anything else (a corrupt body, a dropped connection) stays a 400.
pub fn write_body_read_error(error: &(dyn Error + 'static), limit: Option<BodyLimit>) -> Response {
    if is_body_too_large(error) {
        let limit = limit.map_or(0, |limit| limit.0);
        return json_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            &format!(
                "request body too large: this endpoint accepts up to {}",
                human_bytes(limit)
            ),
        );
    }
    json_error(StatusCode::BAD_REQUEST, "failed to read request body")
}

/// Renders a byte ceiling the way the constants are declared ("10MB", not "10485760 bytes").
pub fn human_bytes(n: i64) -> String {
    const KB: i64 = 1024;
    const MB: i64 = 1024 * 1024;
    if n >= MB && n % MB == 0 {
        format!("{}MB", n / MB)
    } else if n >= KB && n % KB == 0 {
        format!("{}KB", n / KB)
    } else {
        format!("{n} bytes")
    }
}

#[cfg(test)]
mod ports_tests {
    use super::*;
    use axum::{
        Router,
        body::{Body, to_bytes},
        http::{Request, StatusCode},
        middleware,
        routing::post,
    };
    use tower::ServiceExt;

    async fn limited_request(path: &str, size: usize, limit: i64) -> Response {
        let app = Router::new()
            .fallback(post(|request: Request<Body>| async move {
                assert!(request.extensions().get::<BodyLimit>().is_some());
                StatusCode::OK
            }))
            .layer(middleware::from_fn_with_state(limit, max_body_by_path));
        app.oneshot(
            Request::post(path)
                .body(Body::from(vec![0; size]))
                .expect("request"),
        )
        .await
        .expect("middleware response")
    }

    // go: internal/middleware/max_body_test.go::TestMaxBodyMiddleware
    #[tokio::test]
    async fn max_body_accepts_small_bodies_and_rejects_overflow() {
        assert_eq!(limited_request("/", 50, 100).await.status(), StatusCode::OK);
        assert_eq!(limited_request("/", 200, 100).await.status(), StatusCode::PAYLOAD_TOO_LARGE);
    }

    // go: internal/middleware/max_body_test.go::TestMaxBodyByPathCeilings
    #[tokio::test]
    async fn path_ceilings_enforce_json_and_media_boundaries() {
        let json_limit = 1024 * 1024;
        let media_body = limited_request("/v1/videos/generations", 2 * 1024 * 1024, json_limit).await;
        assert_eq!(media_body.status(), StatusCode::OK);
        let json_body = limited_request("/v1/chat/completions", json_limit as usize + 1, json_limit).await;
        assert_eq!(json_body.status(), StatusCode::PAYLOAD_TOO_LARGE);
    }

    // go: internal/middleware/max_body_test.go::TestBodyLimitRulesCoverMediaUploads
    #[test]
    fn media_rules_cover_all_upload_routes_without_shrinking_defaults() {
        let rules = media_body_limit_rules();
        for path in ["/videos/generations", "/videos/edits", "/videos/extensions", "/audio/transcriptions"] {
            for prefixed in [path.to_owned(), format!("/v1{path}"), format!("/api/v1{path}")] {
                assert_eq!(body_limit_for_path(&prefixed, DEFAULT_MAX_BODY_SIZE, &rules), MEDIA_MAX_BODY_SIZE, "{prefixed}");
            }
        }
        assert_eq!(body_limit_for_path("/v1/chat/completions", DEFAULT_MAX_BODY_SIZE, &rules), DEFAULT_MAX_BODY_SIZE);
        assert_eq!(body_limit_for_path("/videos/generations", DEFAULT_MAX_BODY_SIZE, &[BodyLimitRule { suffix: "/videos/generations", max_bytes: 128 }]), DEFAULT_MAX_BODY_SIZE);
    }

    // go: internal/middleware/max_body_test.go::TestWriteBodyReadErrorKeepsCorruptBodiesAt400
    #[tokio::test]
    async fn malformed_body_errors_remain_bad_requests() {
        let response = write_body_read_error(&std::io::Error::from(std::io::ErrorKind::UnexpectedEof), None);
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = to_bytes(response.into_body(), 1024).await.expect("body");
        assert!(String::from_utf8_lossy(&body).contains("failed to read request body"));
    }

    // go: internal/middleware/max_body_test.go::TestMaxBodyByPathWithoutContentLength
    #[tokio::test]
    async fn path_limit_rejects_large_body_without_length_header() {
        let response = limited_request("/v1/responses", 1025, 1024).await;
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    }

    // go: internal/middleware/max_body_test.go::TestMediaRulesWithRaisedJSONLimit
    #[test]
    fn media_rules_only_raise_to_the_larger_configured_ceiling() {
        let rules = media_body_limit_rules();
        for (json_limit, expected) in [(32 << 20, MEDIA_MAX_BODY_SIZE), (MEDIA_MAX_BODY_SIZE, MEDIA_MAX_BODY_SIZE), (256 << 20, 256 << 20)] {
            assert_eq!(body_limit_for_path("/v1/audio/transcriptions", json_limit, &rules), expected);
            assert_eq!(body_limit_for_path("/v1/responses", json_limit, &rules), json_limit);
        }
    }
}
