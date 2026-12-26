//! IP blacklist enforcement (Go `middleware/blocked_ip.go`).

use super::remote_addr;
use crate::{
    AuthState, clientip::login_client_ip_for, current_session, errors::json_error, valid_cli_token,
};
use axum::{
    body::Body,
    extract::State,
    http::{Method, Request, StatusCode},
    middleware::Next,
    response::Response,
};
use std::net::IpAddr;

/// Rejects requests from blocklisted IPs. Fails open on lookup errors; exempts loopback and the
/// dashboard/login routes. An authenticated operator (valid session or local CLI token) is
/// exempt only on `DELETE /api/blocked-ips`, so a self-banned operator can unblock in-band;
/// every other path, all engine traffic included, stays enforced.
pub async fn enforce_blocked_ip(
    State(state): State<AuthState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let path = request.uri().path().to_owned();
    if path.starts_with("/dashboard")
        || path.starts_with("/api/auth/login")
        || path.starts_with("/api/auth/reset-password")
    {
        return next.run(request).await;
    }
    if request.method() == Method::DELETE && path == "/api/blocked-ips" {
        let cli = request
            .headers()
            .get(crate::CLI_TOKEN_HEADER)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| valid_cli_token(value, &state.cli_token));
        if cli || current_session(request.headers().clone(), &state).await {
            return next.run(request).await;
        }
    }
    let ip = login_client_ip_for(&remote_addr(&request), request.headers());
    if ip.is_empty() || ip == "unknown" {
        return next.run(request).await;
    }
    if let Ok(addr) = ip.parse::<IpAddr>()
        && match addr {
            IpAddr::V6(v6) => v6
                .to_ipv4_mapped()
                .map_or(v6.is_loopback(), |v4| v4.is_loopback()),
            IpAddr::V4(v4) => v4.is_loopback(),
        }
    {
        return next.run(request).await;
    }
    let repo = state.repo.clone();
    let lookup =
        tokio::task::spawn_blocking(move || repo.is_ip_blocked(&ip).map(|blocked| (ip, blocked)))
            .await;
    match lookup {
        Ok(Ok((_, true))) => json_error(StatusCode::FORBIDDEN, "Access denied"),
        Ok(Ok((_, false))) => next.run(request).await,
        Ok(Err(error)) => {
            tracing::warn!(%error, "blacklist lookup failed; failing open");
            next.run(request).await
        }
        Err(error) => {
            tracing::warn!(%error, "blacklist lookup task failed; failing open");
            next.run(request).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::middleware::test_support::auth_state;
    use axum::{Router, extract::ConnectInfo, middleware::from_fn_with_state, routing::any};
    use std::net::SocketAddr;
    use std::time::SystemTime;
    use tower::ServiceExt;

    fn app(state: &AuthState) -> Router {
        Router::new()
            .fallback(any(|| async { "ok" }))
            .layer(from_fn_with_state(state.clone(), enforce_blocked_ip))
    }

    async fn status(
        app: &Router,
        method: Method,
        path: &str,
        remote: Option<&str>,
        extra: &[(&str, &str)],
    ) -> StatusCode {
        let mut builder = Request::builder().method(method).uri(path);
        for (name, value) in extra {
            builder = builder.header(*name, *value);
        }
        let mut request = builder.body(Body::empty()).unwrap();
        if let Some(remote) = remote {
            request
                .extensions_mut()
                .insert(ConnectInfo(remote.parse::<SocketAddr>().unwrap()));
        }
        app.clone().oneshot(request).await.unwrap().status()
    }

    // go: internal/middleware/blocked_ip_test.go::TestEnforceBlockedIP
    #[tokio::test]
    async fn enforce_blocked_ip_blocks_exempts_and_fails_open() {
        let mut env = crate::test_env::EnvGuard::set(&[("NINEROUTER_PEER_TOKEN", None)]).await;
        let (state, _dir) = auth_state();
        state
            .repo
            .block_ip("198.51.100.55", "US", "abusive", "admin")
            .unwrap();
        let app = app(&state);
        let blocked = Some("198.51.100.55:12345");
        assert_eq!(
            status(&app, Method::POST, "/v1/chat/completions", blocked, &[]).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            status(
                &app,
                Method::POST,
                "/v1/chat/completions",
                Some("198.51.100.56:12345"),
                &[]
            )
            .await,
            StatusCode::OK
        );
        assert_eq!(
            status(&app, Method::GET, "/dashboard/overview", blocked, &[]).await,
            StatusCode::OK
        );
        for exempt in ["/api/auth/login", "/api/auth/reset-password"] {
            assert_eq!(
                status(&app, Method::POST, exempt, blocked, &[]).await,
                StatusCode::OK,
                "{exempt}"
            );
        }
        assert_eq!(
            status(&app, Method::POST, "/v1/chat/completions", None, &[]).await,
            StatusCode::OK,
            "unknown ip is never blocked"
        );
        // An IP that does not parse makes the repo lookup fail; the middleware must fail open.
        env.assign("NINEROUTER_PEER_TOKEN", Some("test-peer-token"));
        let code = status(
            &app,
            Method::POST,
            "/v1/chat/completions",
            blocked,
            &[
                ("x-9r-peer-token", "test-peer-token"),
                ("x-9r-real-ip", "not-an-ip"),
            ],
        )
        .await;
        assert_eq!(code, StatusCode::OK, "unparseable ip fail-open");
    }

    // go: internal/middleware/blocked_ip_test.go::TestEnforceBlockedIPAuthenticatedOperatorRecovery
    #[tokio::test]
    async fn authenticated_operator_may_only_unblock() {
        let _env = crate::test_env::EnvGuard::set(&[("NINEROUTER_PEER_TOKEN", None)]).await;
        let (state, _dir) = auth_state();
        state
            .repo
            .block_ip("198.51.100.77", "US", "self-ban", "admin")
            .unwrap();
        let app = app(&state);
        let remote = Some("198.51.100.77:12345");
        assert_eq!(
            status(&app, Method::POST, "/v1/chat/completions", remote, &[]).await,
            StatusCode::FORBIDDEN
        );
        let token = crate::sign_session(
            &state.jwt_secret,
            SystemTime::now(),
            crate::TOKEN_TTL,
            0,
            "",
        )
        .unwrap();
        let cookie = format!("auth_token={token}");
        let session = [("cookie", cookie.as_str())];
        assert_eq!(
            status(
                &app,
                Method::DELETE,
                "/api/blocked-ips?ip=198.51.100.77",
                remote,
                &session
            )
            .await,
            StatusCode::OK
        );
        let cli = [("x-9r-cli-token", &*state.cli_token)];
        assert_eq!(
            status(
                &app,
                Method::DELETE,
                "/api/blocked-ips?ip=198.51.100.77",
                remote,
                &cli
            )
            .await,
            StatusCode::OK
        );
        assert_eq!(
            status(&app, Method::POST, "/v1/chat/completions", remote, &session).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            status(&app, Method::POST, "/api/blocked-ips", remote, &session).await,
            StatusCode::FORBIDDEN
        );
    }
}
