use axum::{
    Router,
    body::Body,
    extract::{DefaultBodyLimit, FromRef},
    http::HeaderName,
    http::Request,
    middleware,
    routing::{get, post},
};
use busbar_api::{ApiState, routes as api_routes};
use tower_http::{
    catch_panic::CatchPanicLayer,
    request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer},
    trace::TraceLayer,
};

use crate::{
    AppState,
    middleware::{
        admin_gate, api_key_gate, cors_go_compatible, normalize_v1,
    },
    pages::{
        auth_status, health_with_state, hello, login, logout, require_login_status, static_asset, unrouted,
        totp_post, totp_status,
    },
};

pub fn engine_routes(_state: AppState) -> Router<AppState> {
    Router::new()
}

pub fn dashboard_routes(_state: AppState) -> Router<AppState> {
    Router::new()
}

pub fn admin_routes(_state: AppState) -> Router<AppState> {
    Router::new().route("/admin/health/reset", post(health_reset))
}

#[derive(serde::Deserialize)]
struct HealthResetQuery {
    #[serde(default)]
    provider: String,
    #[serde(default)]
    model: String,
}

/// Clears a provider's (and optionally one model's) lockouts; the dashboard calls it through the headroom proxy.
async fn health_reset(
    axum::extract::State(state): axum::extract::State<AppState>,
    axum::extract::Query(query): axum::extract::Query<HealthResetQuery>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    match state
        .repo
        .reset_provider_health(&query.provider, &query.model)
    {
        Ok(()) => axum::Json(serde_json::json!({"status": "ok"})).into_response(),
        Err(error) => (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            axum::Json(serde_json::json!({"error": error.to_string()})),
        )
            .into_response(),
    }
}

/// The router wrapped so the `/v1/` rewrite runs before route matching.
pub type App = tower::util::MapRequest<Router, fn(Request<Body>) -> Request<Body>>;

/// Builds the router, panicking when `MAX_JSON_BODY_SIZE_MB` is invalid; [`try_build_router`] is the
/// fallible form the binary boots through.
pub fn build_router(state: AppState) -> App {
    try_build_router(state).unwrap_or_else(|error| panic!("{error}"))
}

/// Go `ProvideRouter`: an invalid `MAX_JSON_BODY_SIZE_MB` fails the boot instead of silently serving
/// the default.
pub fn try_build_router(state: AppState) -> Result<App, String> {
    let json_limit = busbar_auth::middleware::max_body::json_body_limit_from_env()?;
    Ok(build_router_with_json_limit(state, json_limit))
}

/// The router with an explicit JSON body ceiling in bytes (media endpoints keep their own).
pub fn build_router_with_json_limit(state: AppState, json_limit: i64) -> App {
    tower::util::MapRequest::new(build_inner_router(state, json_limit), normalize_v1)
}

/// Every route the API-key gate guards, before any gate.
fn engine_group(state: &AppState, api_engine: Router<ApiState>) -> Router<AppState> {
    // Go mounts the inbound guardrail tap on the whole API-key group; the chat routes run it in
    // their own handler, which already holds the body, so only the other engine routes get the layer.
    let engine_api = api_engine
        .with_state(ApiState::from_ref(state))
        .route_layer(middleware::from_fn_with_state(
            state.chat.clone(),
            busbar_chat::lanes::guardrails::inbound_layer,
        ));
    engine_routes(state.clone())
        .merge(busbar_chat::routes().with_state(state.chat.clone()))
        .merge(engine_api)
        .merge(busbar_oauth::engine_routes(ApiState::from_ref(state)).with_state::<AppState>(()))
}

fn build_inner_router(state: AppState, json_limit: i64) -> Router {
    let idempotency_layer = middleware::from_fn_with_state(
        busbar_auth::middleware::idempotency::IdempotencyState::new({
            let db = state.db.clone();
            move || match busbar_db::settings::get_settings(&db) {
                Ok(settings) if settings.idempotency_window_ms > 0 => {
                    std::time::Duration::from_millis(settings.idempotency_window_ms.unsigned_abs())
                }
                _ => busbar_auth::middleware::idempotency::DEFAULT_WINDOW,
            }
        }),
        busbar_auth::middleware::idempotency::idempotency,
    );
    let api = api_routes();
    let api_state = ApiState::from_ref(&state);
    // Route groups no auth gate covers still refuse a client session.
    let clients_denied =
        middleware::from_fn_with_state(state.auth.clone(), busbar_auth::client_routes::deny_clients);
    let same_origin_writes =
        middleware::from_fn_with_state(state.auth.clone(), busbar_auth::refuse_cross_site);
    let public_api = api
        .public
        .with_state(api_state.clone())
        .route_layer(clients_denied.clone())
        .route_layer(same_origin_writes.clone());
    let dashboard_api = api.dashboard.with_state(api_state.clone());
    let admin_api = api.admin.with_state(api_state);
    let public = Router::new()
        .route("/health", get(health_with_state))
        .route("/api/health", get(health_with_state))
        .route("/api/hello", get(hello))
        .route("/", get(static_asset))
        .route("/login", get(static_asset))
        // Go registers PUT/PATCH /settings behind the dashboard session and GET /settings as the SPA shell.
        .route("/settings", get(static_asset))
        .route("/api/auth/status", get(auth_status))
        .route("/api/auth/login", post(login))
        .route("/api/auth/logout", post(logout))
        .route("/api/settings/require-login", get(require_login_status))
        .route_layer(same_origin_writes);
    let totp = Router::new()
        .route("/api/auth/totp", get(totp_status).post(totp_post))
        .route_layer(middleware::from_fn_with_state(
            state.auth.clone(),
            busbar_auth::require_dashboard_auth,
        ));
    // Inside authentication, outside the limiter: a replay answers before it uses a request or
    // a concurrency slot of the key.
    let rate_limits = crate::ratelimit::rate_limit_state(
        &state.repo,
        &state.db,
        state.chat.provider_limiter.clone(),
    );
    // The media meter sits innermost: a call the limits refuse is not recorded.
    let engine = engine_group(&state, api.engine)
        .route_layer(middleware::from_fn_with_state(
            ApiState::from_ref(&state),
            busbar_api::media::meter::meter,
        ))
        .route_layer(middleware::from_fn_with_state(
            (state.chat.usage_writer.clone(), crate::middleware::WRITER_PATIENCE),
            crate::middleware::wait_for_the_usage_writer,
        ))
        .route_layer(middleware::from_fn_with_state(
            rate_limits.clone(),
            busbar_auth::middleware::ratelimit::require_rate_limit,
        ))
        .route_layer(idempotency_layer.clone())
        .route_layer(middleware::from_fn_with_state(state.clone(), api_key_gate));
    let dashboard_api = dashboard_routes(state.clone())
        .merge(dashboard_api)
        .merge(busbar_oauth::dashboard_routes(ApiState::from_ref(&state)).with_state::<AppState>(()))
        .route_layer(middleware::from_fn_with_state(
            ApiState::from_ref(&state),
            busbar_api::usage::record_changes,
        ))
        .route_layer(idempotency_layer.clone())
        .route_layer(middleware::from_fn_with_state(
            (state.repo.clone(), rate_limits),
            crate::middleware::playground_limits,
        ))
        .route_layer(middleware::from_fn_with_state(
            state.auth.clone(),
            busbar_auth::require_dashboard_auth,
        ));
    let dashboard = dashboard_api.merge(crate::pages::dashboard_page_routes(state.clone()));
    let admin = admin_routes(state.clone())
        .merge(admin_api)
        .route_layer(idempotency_layer)
        .route_layer(middleware::from_fn_with_state(state.clone(), admin_gate));
    Router::new()
        .merge(public)
        .merge(public_api)
        .merge(
            busbar_oauth::public_routes(ApiState::from_ref(&state))
                .with_state::<AppState>(())
                .route_layer(clients_denied),
        )
        .merge(totp)
        .merge(engine)
        .merge(dashboard)
        .merge(admin)
        .fallback(unrouted)
        .layer(middleware::from_fn(crate::middleware::adopt_old_headers))
        .layer(middleware::from_fn_with_state(
            state.auth.clone(),
            busbar_auth::middleware::blocked_ip::enforce_blocked_ip,
        ))
        .layer(DefaultBodyLimit::disable())
        .layer(middleware::from_fn_with_state(json_limit, busbar_auth::middleware::max_body::max_body_by_path))
        .layer(middleware::from_fn(cors_go_compatible))
        .layer(middleware::from_fn(busbar_auth::middleware::logging::request_logger))
        .layer(SetRequestIdLayer::new(
            HeaderName::from_static("x-request-id"),
            MakeRequestUuid,
        ))
        .layer(PropagateRequestIdLayer::new(HeaderName::from_static(
            "x-request-id",
        )))
        .layer(middleware::from_fn(
            busbar_auth::middleware::idempotency::capture_caller_key,
        ))
        // The default span carries the whole URI, and a stream URL may carry the key in `?key=`.
        .layer(TraceLayer::new_for_http().make_span_with(|request: &axum::http::Request<axum::body::Body>| {
            tracing::debug_span!("request", method = %request.method(), path = %request.uri().path())
        }))
        .with_state(state)
        .layer(CatchPanicLayer::new())
}

#[cfg(test)]
mod tests {
    use axum::{
        Router,
        body::Body,
        http::{Request, StatusCode},
        middleware::{self, Next},
        response::Response,
        routing::get,
    };
    use tower_http::catch_panic::CatchPanicLayer;

    async fn panicking_layer(request: Request<Body>, next: Next) -> Response {
        if request.uri().path() == "/boom-layer" {
            panic!("layer panic");
        }
        next.run(request).await
    }

    /// A panic anywhere below the outermost layer must answer 500 and leave the server serving.
    #[tokio::test]
    async fn catch_panic_covers_layers_and_keeps_serving() {
        let app = Router::new()
            .route("/health", get(|| async { "ok" }))
            .route("/boom", get(|| async { panic!("handler panic") }))
            .route("/boom-layer", get(|| async { "unreachable" }))
            .layer(middleware::from_fn(panicking_layer))
            .layer(CatchPanicLayer::new());
        let call = |path: &'static str| {
            let app = app.clone();
            async move {
                app.oneshot(Request::get(path).body(Body::empty()).unwrap())
                    .await
                    .unwrap()
                    .status()
            }
        };
        assert_eq!(call("/boom").await, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(call("/boom-layer").await, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(call("/health").await, StatusCode::OK);
        assert_eq!(call("/boom").await, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(call("/health").await, StatusCode::OK);
    }
    use busbar_db::repo::CreateApiKeyParams;
    use tower::ServiceExt;

    use crate::{AppState, Config, routes::build_router};

    // go: internal/handlers/router_request_sql_test.go::TestV1ChainReadsSettingsOnceAndSkipsPerRequestKeyWrite
    #[tokio::test]
    async fn v1_chain_reads_settings_once_and_skips_per_request_key_write() {
        use axum::{middleware::from_fn_with_state, routing::post};
        use busbar_db::{ReadKind, SqlExt};

        let dir = tempfile::tempdir().expect("temp data dir");
        let state = AppState::open(Config {
            port: 0,
            data_dir: dir.path().to_owned(),
            jwt_secret: Some("test-secret".into()),
            ..Config::default()
        })
        .expect("app state");
        state
            .repo
            .create_api_key(CreateApiKeyParams {
                id: "k1".into(),
                key: "sk-chain-test".into(),
                name: Some("t".into()),
                machine_id: Some("m".into()),
                key_display: None,
                token_quota: 0,
                context_limit: 0,
            })
            .expect("active API key");
        // Counts every statement that writes the usage columns, whichever connection ran it.
        state
            .db
            .with(|conn| {
                conn.execute_batch(
                    "CREATE TABLE key_usage_updates (n INTEGER);
                     CREATE TRIGGER count_key_usage_updates AFTER UPDATE OF lastUsedAt ON apiKeys
                     BEGIN INSERT INTO key_usage_updates VALUES (1); END;",
                )
                .db()
            })
            .expect("counting trigger");
        let updates = || {
            state
                .db
                .with(|conn| {
                    conn.query_row("SELECT COUNT(*) FROM key_usage_updates", [], |row| row.get::<_, i64>(0))
                        .db()
                })
                .expect("count updates")
        };

        // The same stack `build_inner_router` mounts on the engine routes.
        let app = Router::new()
            .route("/chat/completions", post(|| async { StatusCode::OK }))
            .route_layer(from_fn_with_state(
                state.chat.clone(),
                busbar_chat::lanes::guardrails::inbound_layer,
            ))
            .route_layer(from_fn_with_state(
                crate::ratelimit::rate_limit_state(&state.repo, &state.db, state.chat.provider_limiter.clone()),
                busbar_auth::middleware::ratelimit::require_rate_limit,
            ))
            .route_layer(from_fn_with_state(state.clone(), crate::middleware::api_key_gate));

        let (settings_before, policies_before) = (
            state.db.reads(ReadKind::SettingsRow),
            state.db.reads(ReadKind::GuardrailPolicies),
        );
        for request in 0..3 {
            let policies = state.db.reads(ReadKind::GuardrailPolicies);
            let response = app
                .clone()
                .oneshot(
                    Request::post("/chat/completions")
                        .header("authorization", "Bearer sk-chain-test")
                        .header("content-type", "application/json")
                        .body(Body::from(r#"{"model":"m","messages":[{"role":"user","content":"hi"}]}"#))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "request {request}");
            // One bulk statement answers the whole scope chain (never one query per link); the
            // policy snapshot is shared, so later requests pay none.
            let ran = state.db.reads(ReadKind::GuardrailPolicies) - policies;
            assert!(ran <= 1, "request {request} ran {ran} guardrail policy queries, want at most 1");
        }
        let settings = state.db.reads(ReadKind::SettingsRow) - settings_before;
        assert_eq!(settings, 3, "3 requests read the settings row {settings} times, want 3 (one per request)");
        let policies = state.db.reads(ReadKind::GuardrailPolicies) - policies_before;
        assert!((1..=3).contains(&policies), "3 requests ran {policies} guardrail policy queries");

        // Usage is queued by a blocking task per request; give those a moment to land.
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        assert_eq!(updates(), 0, "3 authenticated requests wrote key usage inside the flush interval");
        state.repo.flush_all_api_key_usage().expect("flush");
        assert_eq!(updates(), 1, "flush after 3 requests must write one UPDATE");
        let used = state
            .db
            .with(|conn| {
                conn.query_row("SELECT COALESCE(usedCount,0) FROM apiKeys WHERE id='k1'", [], |row| row.get::<_, i64>(0))
                    .db()
            })
            .expect("usedCount");
        assert_eq!(used, 3, "deltas are additive");
    }

    /// A key with a model list or a client account may call only the engine routes that apply
    /// both rules. This walks the real engine router: a route added later fails here until it is
    /// either listed in `busbar_auth::key_routes` (after it enforces both rules) or put on the
    /// refused side below.
    #[test]
    fn every_engine_route_is_listed_for_rule_keys_or_refused() {
        const REFUSED: &[&str] = &[
            "/files",
            "/api/tags",
            "/tags",
            "/changelog",
            "/api/changelog",
            "/usage/",
            "/mcp",
            "/headroom/",
            "/cli-tools/",
            "/api/models/catalog-sync",
            "/api/modality-bridge/",
        ];
        let dir = tempfile::tempdir().expect("temp data dir");
        let state = AppState::open(Config {
            port: 0,
            data_dir: dir.path().to_owned(),
            jwt_secret: Some("test-secret".into()),
            ..Config::default()
        })
        .expect("app state");
        let engine = format!("{:?}", super::engine_group(&state, busbar_api::routes().engine));
        // The fallback router lists its own catch-all paths after the real ones.
        let engine = &engine[..engine.find("fallback_router").expect("fallback router")];
        let mut routes = Vec::new();
        // `paths: {RouteId(51): "/scrape", ...}`; the `routes:` map has no quoted values.
        for (at, found) in engine.match_indices("): \"") {
            let start = at + found.len();
            let end = start + engine[start..].find('"').expect("closing quote");
            routes.push(&engine[start..end]);
        }
        assert!(routes.len() > 60, "the walk found only {routes:?}");
        for template in routes {
            // A route `{name}` takes one segment, `{*name}` any number: probe with the smallest
            // path that can reach it.
            let mut path = String::new();
            let mut rest = template;
            while let Some(open) = rest.find('{') {
                let close = open + rest[open..].find('}').expect("closing brace");
                path.push_str(&rest[..open]);
                path.push_str(if rest[open + 1..].starts_with('*') { "x/y" } else { "x" });
                rest = &rest[close + 1..];
            }
            path.push_str(rest);
            let bare = path.strip_prefix("/v1").filter(|rest| rest.starts_with('/')).unwrap_or(&path);
            let refused = REFUSED.iter().any(|prefix| bare.starts_with(prefix));
            let listed = busbar_auth::key_routes::enforces_key_rules(&path);
            assert!(
                listed != refused,
                "{template}: {}",
                if listed { "is both listed and refused" } else { "is neither listed in busbar_auth::key_routes nor refused here" }
            );
        }
    }

    /// Every route of the real router, asked with a client cookie and no API key: a session may
    /// reach the allowlist and what needs no session; everything else is refused. A route added
    /// later fails here until it is listed in `busbar_auth::client_routes`.
    #[tokio::test]
    async fn a_client_cookie_on_every_other_route_answers_403() {
        use axum::http::{Method, header};
        const OPEN: &[&str] = &[
            "/api/auth/status",
            "/api/auth/login",
            "/api/auth/logout",
            "/api/auth/oidc/start",
            "/api/auth/oidc/callback",
            "/api/auth/saml/start",
            "/api/auth/saml/acs",
            "/api/auth/saml/metadata",
            "/api/version",
            "/api/version/status",
            "/api/version/check",
            "/api/health",
            "/api/hello",
            "/api/settings/require-login",
        ];
        let dir = tempfile::tempdir().expect("temp data dir");
        let state = AppState::open(Config {
            port: 0,
            data_dir: dir.path().to_owned(),
            jwt_secret: Some("test-secret".into()),
            ..Config::default()
        })
        .expect("app state");
        state
            .repo
            .create_api_key(CreateApiKeyParams {
                id: "walk-client".into(),
                key: "sk-walk".into(),
                name: Some("walk".into()),
                machine_id: None,
                key_display: None,
                token_quota: 0,
                context_limit: 0,
            })
            .expect("key");
        let row = state.repo.get_api_key_by_id("walk-client").unwrap().unwrap();
        let token = busbar_auth::sign_client_session(
            "test-secret",
            std::time::SystemTime::now(),
            std::time::Duration::from_secs(600),
            0,
            &row,
        )
        .unwrap();
        let paths = |router: String| {
            let router = &router[..router.find("fallback_router").expect("fallback router")];
            router
                .match_indices("): \"")
                .map(|(at, found)| {
                    let start = at + found.len();
                    let template = &router[start..start + router[start..].find('"').unwrap()];
                    template
                        .split('/')
                        .map(|part| if part.starts_with('{') { "x" } else { part })
                        .collect::<Vec<_>>()
                        .join("/")
                })
                .collect::<std::collections::BTreeSet<_>>()
        };
        // Listed routes have their own two-client tests (`tests/busbar_client_data.rs`).
        let listed = |method: &Method, path: &str| {
            busbar_auth::client_routes::CLIENT_ROUTES.iter().any(|route| {
                route.method == *method
                    && route
                        .path
                        .split('/')
                        .map(|part| if part.starts_with('{') { "x" } else { part })
                        .eq(path.split('/'))
            })
        };
        let engine = paths(format!("{:?}", super::engine_group(&state, busbar_api::routes().engine)));
        let app = super::build_inner_router(state.clone(), 1 << 20);
        let all = paths(format!("{app:?}"));
        let gated: Vec<&String> = all
            .iter()
            .filter(|path| path.starts_with("/api/") || path.starts_with("/admin/") || *path == "/settings")
            .filter(|path| !engine.contains(*path) && !OPEN.contains(&path.as_str()))
            .collect();
        assert!(gated.len() > 100, "the walk found only {gated:?}");
        for path in gated {
            for method in [Method::GET, Method::POST, Method::PUT, Method::PATCH, Method::DELETE] {
                if listed(&method, path) {
                    continue;
                }
                let request = Request::builder()
                    .method(method.clone())
                    .uri(path.as_str())
                    .header(header::COOKIE, format!("auth_token={token}"))
                    .body(Body::empty())
                    .unwrap();
                let status = app.clone().oneshot(request).await.unwrap().status();
                // 405: the route has no such method. GET /settings is the page shell.
                let shell = path == "/settings" && method == Method::GET;
                assert!(
                    status == StatusCode::FORBIDDEN || status == StatusCode::METHOD_NOT_ALLOWED || shell,
                    "{method} {path} answered {status}"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_client_key_never_reads_the_dashboard_usage_stats() {
        let dir = tempfile::tempdir().expect("temp data dir");
        let state = AppState::open(Config {
            port: 0,
            data_dir: dir.path().to_owned(),
            jwt_secret: Some("test-secret".into()),
            initial_password: Some("password-long-enough".into()),
            ..Config::default()
        })
        .expect("app state");
        state
            .repo
            .create_api_key(CreateApiKeyParams {
                id: "integration-key".into(),
                key: "sk-integration-usage".into(),
                name: Some("integration".into()),
                machine_id: None,
                key_display: None,
                token_quota: 0,
                context_limit: 0,
            })
            .expect("active API key");

        let response = build_router(state)
            .oneshot(
                Request::get("/api/usage/stats")
                    .header("authorization", "Bearer sk-integration-usage")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("router response");

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
}
