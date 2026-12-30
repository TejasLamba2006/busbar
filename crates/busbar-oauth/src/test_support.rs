//! Shared fixtures for busbar-oauth tests.

use axum::Router;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use busbar_api::ApiState;
use serde_json::Value;
use std::sync::Arc;

/// An `ApiState` over a fresh temporary SQLite file; keep the directory alive for the test.
pub(crate) fn test_state() -> (ApiState, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("temp dir");
    let db = busbar_db::Db::open(dir.path().join("oauth.sqlite")).expect("open db");
    busbar_db::schema::ensure_core_schema(&db).expect("schema");
    let repo = Arc::new(busbar_db::repo::Repo::new(db.clone()));
    let chat_repo = repo.clone();
    let chat_db = db.clone();
    (
        ApiState::from(busbar_api::ApiParts {
            config: Arc::new(busbar_core::config::Config::isolated()),
            db,
            repo,
            auth: busbar_auth::AuthState {
                repo: chat_repo.clone(),
                jwt_secret: Arc::from("test"),
                cli_token: Arc::from("test"),
                initial_password: None,
            },
            http: reqwest::Client::new(),
            token_refresher: Arc::new(busbar_auth::token_refresh::NoRefresher),
            chat: busbar_chat::ChatState::new(chat_db, chat_repo),
            console_log: busbar_api::system::install_console_log(),
            shutdown: tokio::sync::broadcast::channel(1).0,
            draining: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            process_runner: busbar_api::system::process::default_runner(),
        }),
        dir,
    )
}

/// Serves `router` on an ephemeral loopback port and returns its base URL.
pub(crate) async fn serve(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("http://{addr}")
}

/// Unsigned JWT whose payload is `claims`; only the payload is ever decoded.
pub(crate) fn make_id_token(claims: &Value) -> String {
    let encode = |bytes: &[u8]| URL_SAFE_NO_PAD.encode(bytes);
    format!(
        "{}.{}.sig",
        encode(br#"{"alg":"none","typ":"JWT"}"#),
        encode(claims.to_string().as_bytes())
    )
}

/// Seals new connection payloads through a vault, as a server started with a master key does.
pub(crate) fn with_vault(state: &ApiState) {
    let vault = busbar_auth::vault::Vault::new(b"01234567890123456789012345678901").expect("vault");
    state
        .repo
        .set_vault(Some(Arc::new(busbar_auth::vault::RepoVault(vault))));
}

/// Go `assertConnectionRedactedAndHydrated`: the secrets are gone from the stored column, the
/// repo reader hydrates them back, and the row got a default priority.
pub(crate) fn assert_sealed(state: &ApiState, id: &str, secrets: &[&str]) {
    let raw = raw_data(state, id);
    for secret in secrets {
        assert!(
            !raw.contains(secret),
            "credentials not redacted at rest for {id}: {raw}"
        );
    }
    let hydrated = state
        .repo
        .get_provider_connection_by_id(id)
        .unwrap()
        .expect("connection row");
    for secret in secrets {
        assert!(
            hydrated.data.contains(secret),
            "hydrated {id} lost a credential"
        );
    }
    assert!(
        hydrated.priority.is_some(),
        "expected a default priority for {id}"
    );
}

/// The `data` column of a connection exactly as stored (sealed fields redacted).
pub(crate) fn raw_data(state: &ApiState, id: &str) -> String {
    let id = id.to_owned();
    state
        .db
        .with(move |conn| {
            conn.query_row(
                "SELECT data FROM providerConnections WHERE id = ?",
                [&id],
                |row| row.get(0),
            )
            .map_err(|error| busbar_db::Error::Internal(error.to_string()))
        })
        .expect("raw data")
}

/// Runs a request against `router` and returns the status with the body parsed as JSON
/// (`Null` when it is not JSON).
pub(crate) async fn call(
    router: Router,
    request: axum::http::Request<axum::body::Body>,
) -> (axum::http::StatusCode, Value) {
    use tower::ServiceExt;
    let response = router.oneshot(request).await.expect("response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 4 << 20)
        .await
        .expect("body");
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// A JSON `method` request to `uri`.
pub(crate) fn json_request(
    method: &str,
    uri: &str,
    body: &str,
) -> axum::http::Request<axum::body::Body> {
    axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_owned()))
        .expect("request")
}

