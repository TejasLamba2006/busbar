use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::super::test_support::test_state;

async fn backup(
    state: &crate::ApiState,
    method: &str,
    uri: &str,
    body: Option<Value>,
    password: Option<&str>,
) -> (StatusCode, axum::http::HeaderMap, bytes::Bytes) {
    backup_with_cli(state, method, uri, body, password, true).await
}

async fn backup_with_cli(
    state: &crate::ApiState,
    method: &str,
    uri: &str,
    body: Option<Value>,
    password: Option<&str>,
    include_cli: bool,
) -> (StatusCode, axum::http::HeaderMap, bytes::Bytes) {
    let mut request = Request::builder().method(method).uri(uri);
    if include_cli {
        request = request.header(busbar_auth::CLI_TOKEN_HEADER, state.auth.cli_token.as_ref());
    }
    if let Some(password) = password {
        request = request.header("x-9r-password", password);
    }
    let body = match body {
        Some(value) => {
            request = request.header("content-type", "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let response = crate::routes()
        .dashboard
        .with_state(state.clone())
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, headers, bytes)
}

fn body(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap()
}

// go: internal/handlers/dashboard/settings_test.go::TestHandleExportDatabase_RequiresPassword
#[tokio::test]
async fn database_export_requires_auth_and_accepts_cli_token() {
    let (_file, state) = test_state();
    let app = crate::routes().dashboard.with_state(state.clone());
    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/settings/database")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let (status, _, bytes) = backup(&state, "GET", "/api/settings/database", None, None).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    assert!(body(&bytes).get("settings").is_some());
}

// go: internal/handlers/dashboard/settings_test.go::TestHandleExportImportDatabase_RoundTrip
#[tokio::test]
async fn database_export_import_round_trip_restores_settings() {
    let (_file, state) = test_state();
    state.db.with(|conn| {
        conn.execute_batch(
            r#"INSERT INTO providerConnections (id, provider, authType, name, email, priority, isActive, data, createdAt, updatedAt)
                 VALUES ('conn-1', 'openai', 'apikey', 'Primary', 'a@b.c', 1, 1, '{"apiKey":"sk-test","model":"gpt"}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
               INSERT INTO combos (id, name, kind, models, createdAt, updatedAt)
                 VALUES ('combo-1', 'fast', 'fallback', '["gpt","gemini"]', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
               INSERT INTO apiKeys (id, key, name, machineId, isActive, createdAt)
                 VALUES ('key-1', 'sk-cli-1', 'cli', 'm1', 1, '2026-01-01T00:00:00Z');
               INSERT INTO kv (scope, key, value) VALUES ('pricing', 'openai', '{"gpt":1.0}');
               INSERT INTO providerNodes (id, type, name, data, createdAt, updatedAt)
                 VALUES ('node-1', 'custom', 'local', '{"baseUrl":"http://x"}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
               INSERT INTO proxyPools (id, isActive, testStatus, data, createdAt, updatedAt)
                 VALUES ('pool-1', 1, 'passed', '{"type":"http","proxyUrl":"http://127.0.0.1:8080"}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');"#,
        )
        .map_err(|error| busbar_core::Error::Db(error.to_string()))
    })
    .unwrap();
    let (status, _, exported) = backup(&state, "GET", "/api/settings/database", None, None).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&exported));
    let payload = body(&exported);
    let connections = payload["providerConnections"].as_array().unwrap();
    assert_eq!(connections.len(), 1);
    assert_eq!(connections[0]["provider"], "openai");
    assert!(connections[0].get("apiKey").is_some(), "data blob fields are merged into the exported row");
    assert!(connections[0].get("data").is_none(), "the raw data column does not survive the merge");
    assert_eq!(connections[0]["isActive"], true, "isActive exports as a boolean");
    assert_eq!(payload["combos"].as_array().unwrap().len(), 1);
    assert!(payload["pricing"].get("openai").is_some());

    state.db.with(|conn| {
        conn.execute_batch(
            "DELETE FROM providerConnections; DELETE FROM combos; DELETE FROM apiKeys; DELETE FROM providerNodes; DELETE FROM proxyPools; DELETE FROM kv;",
        )
        .map_err(|error| busbar_core::Error::Db(error.to_string()))
    })
    .unwrap();
    let (status, _, imported) = backup(&state, "POST", "/api/settings/database", Some(payload), None).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&imported));
    let (conns, combo_models, pricing, api_key) = state
        .db
        .with(|conn| {
            let query = |sql: &str| -> busbar_core::Result<Vec<String>> {
                let mut statement = conn.prepare(sql).map_err(|error| busbar_core::Error::Db(error.to_string()))?;
                let rows = statement
                    .query_map([], |row| row.get::<_, String>(0))
                    .map_err(|error| busbar_core::Error::Db(error.to_string()))?;
                rows.collect::<Result<_, _>>().map_err(|error| busbar_core::Error::Db(error.to_string()))
            };
            Ok((
                query("SELECT data FROM providerConnections")?,
                query("SELECT models FROM combos")?,
                query("SELECT value FROM kv WHERE scope='pricing' AND key='openai'")?,
                query("SELECT key FROM apiKeys")?,
            ))
        })
        .unwrap();
    assert_eq!(conns.len(), 1, "restored connections: {conns:?}");
    assert!(conns[0].contains("sk-test") && conns[0].contains(r#""model":"gpt""#), "restored data blob lost fields: {}", conns[0]);
    assert_eq!(combo_models.len(), 1);
    assert!(combo_models[0].contains("gemini"), "restored combo models wrong: {}", combo_models[0]);
    assert_eq!(pricing.len(), 1);
    assert!(pricing[0].contains('1'), "restored pricing wrong: {}", pricing[0]);
    assert_eq!(api_key, ["sk-cli-1"]);
}

// go: internal/handlers/dashboard/settings_test.go::TestHandleExportDatabase_PrettyJSON
#[tokio::test]
async fn database_export_is_downloadable_json() {
    let (_file, state) = test_state();
    let (status, headers, bytes) =
        backup(&state, "GET", "/api/settings/database", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        headers
            .get("content-disposition")
            .unwrap()
            .to_str()
            .unwrap()
            .contains(".json")
    );
    assert!(
        headers
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap()
            .contains("application/json")
    );
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    assert!(
        text.contains("\n  \"settings\""),
        "backup should be pretty JSON: {text}"
    );
}

// go: internal/handlers/dashboard/settings_export_router_test.go::TestHandleExportDatabase_PasswordHeaderReachesTheRealRoute
#[tokio::test]
async fn database_export_real_route_accepts_password_and_refuses_bad_credential() {
    let (_file, state) = test_state();
    busbar_auth::write_password(&state.auth, "correct-horse".into()).await.unwrap();
    let (status, headers, bytes) = backup_with_cli(
        &state,
        "GET",
        "/api/settings/database",
        None,
        Some("correct-horse"),
        false,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    assert!(
        headers
            .get("content-disposition")
            .unwrap()
            .to_str()
            .unwrap()
            .contains(".json")
    );
    let (status, _, _) = backup_with_cli(
        &state,
        "GET",
        "/api/settings/database",
        None,
        Some("wrong-password"),
        false,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

// go: internal/handlers/dashboard/settings_export_auth_test.go::TestHandleExportDatabase_DashboardSessionAuthorizes
#[tokio::test]
async fn database_export_accepts_valid_dashboard_session_cookie() {
    let (_file, state) = test_state();
    let password = "$2a$10$BI.8Ja5GPfZ36AD1n.UFtuUuoh9CDUyIhpzyzpnIFYMesO.fbe.fe";
    state.repo.update_settings_raw(json!({"password":password,"requireLogin":true}).as_object().unwrap()).unwrap();
    let ttl = std::time::Duration::from_secs(3600);
    let token = busbar_auth::sign_session(state.auth.jwt_secret.as_ref(), std::time::SystemTime::now(), ttl, 0, password).unwrap();
    let request = Request::builder().uri("/api/settings/database").header("cookie", busbar_auth::session_cookie(&token, ttl, false)).body(Body::empty()).unwrap();
    let response = crate::routes().dashboard.with_state(state).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.headers().get("content-disposition").unwrap().to_str().unwrap().contains(".json"));
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert!(body(&bytes).get("providerConnections").is_some());
}

// go: internal/handlers/dashboard/settings_test.go::TestHandleExportDatabase_StripsSecrets
#[tokio::test]
async fn database_export_omits_authentication_secrets() {
    let (_file, state) = test_state();
    let password_hash = "$2a$10$BI.8Ja5GPfZ36AD1n.UFtuUuoh9CDUyIhpzyzpnIFYMesO.fbe.fe";
    let oidc_secret = "super-secret-idp-client-value";
    state
        .repo
        .update_settings_raw(
            json!({"password":password_hash,"oidcClientSecret":oidc_secret,"oidcIssuerUrl":"https://idp.example.com","requireLogin":true})
                .as_object()
                .unwrap(),
        )
        .unwrap();
    let (status, _, bytes) = backup(&state, "GET", "/api/settings/database", None, None).await;
    assert_eq!(status, StatusCode::OK);
    let exported = body(&bytes);
    let settings = exported["settings"].as_object().expect("a settings object in the backup");
    for key in ["password", "oidcClientSecret"] {
        assert!(!settings.contains_key(key), "{key} must not be written to the backup file");
    }
    assert!(!settings.contains_key("hasPassword"), "backup must not carry the derived hasPassword field");
    assert_eq!(settings["oidcIssuerUrl"], "https://idp.example.com", "non-secret settings must survive");
    assert_eq!(settings["requireLogin"], true);
    let text = String::from_utf8_lossy(&bytes);
    assert!(!text.contains(password_hash), "password hash leaked into the backup bytes");
    assert!(!text.contains(oidc_secret), "oidc client secret leaked into the backup bytes");
}

// go: internal/handlers/dashboard/settings_test.go::TestHandleImportDatabase_ClientContract
#[tokio::test]
async fn database_import_requires_raw_json_payload() {
    let (_file, state) = test_state();
    let payload = json!({"settings":{"requireLogin":false},"providerConnections":[],"customModels":[]});
    // Multipart uploads (the pre-fix client) are rejected, not silently ignored.
    let multipart = "--x\r\nContent-Disposition: form-data; name=\"file\"; filename=\"backup.json\"\r\nContent-Type: application/json\r\n\r\n{}\r\n--x--\r\n"
        .replace("{}", &payload.to_string());
    let response = crate::routes()
        .dashboard
        .with_state(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/settings/database")
                .header("content-type", "multipart/form-data; boundary=x")
                .body(Body::from(multipart))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert!(String::from_utf8_lossy(&bytes).contains("Invalid database payload"), "{}", String::from_utf8_lossy(&bytes));

    // Raw JSON restores the data.
    let (status, _, bytes) = backup(&state, "POST", "/api/settings/database", Some(payload.clone()), None).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&bytes));

    // Once a password is set, the x-9r-password header must authorize too.
    busbar_auth::write_password(&state.auth, "s3cret-pass".into()).await.unwrap();
    let (status, _, bytes) = backup_with_cli(&state, "POST", "/api/settings/database", Some(payload.clone()), Some("s3cret-pass"), false).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&bytes));

    // The authorized import wiped the settings row, so the stored hash is gone: re-arm it, otherwise
    // the negative cases would be answered by the default-password fallback instead of by the hash.
    busbar_auth::write_password(&state.auth, "s3cret-pass".into()).await.unwrap();
    for password in ["wrong", "123456"] {
        let (status, _, bytes) = backup_with_cli(&state, "POST", "/api/settings/database", Some(payload.clone()), Some(password), false).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{password:?}: {}", String::from_utf8_lossy(&bytes));
    }
}

/// Go `seedScopedBackup`: two providers, so a provider-scoped download can be told apart from a full one.
fn seed_scoped_backup(state: &crate::ApiState) {
    state
        .db
        .with(|conn| {
            conn.execute_batch(
                r#"INSERT INTO providerConnections (id, provider, authType, name, email, priority, isActive, data, createdAt, updatedAt)
                     VALUES ('conn-openai', 'openai', 'apikey', 'OpenAI', 'a@b.c', 1, 1, '{"apiKey":"***"}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
                   INSERT INTO providerConnections (id, provider, authType, name, email, priority, isActive, data, createdAt, updatedAt)
                     VALUES ('conn-anthropic', 'anthropic', 'apikey', 'Anthropic', 'd@e.f', 1, 1, '{"apiKey":"***"}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
                   INSERT INTO providerNodes (id, type, name, data, createdAt, updatedAt)
                     VALUES ('openai', 'custom', 'OpenAI node', '{"baseUrl":"https://api.openai.com/v1"}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
                   INSERT INTO combos (id, name, kind, models, createdAt, updatedAt)
                     VALUES ('combo-1', 'fast', 'fallback', '["gpt"]', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
                   INSERT INTO apiKeys (id, key, name, machineId, isActive, createdAt)
                     VALUES ('key-1', 'sk-cli-1', 'cli', 'm1', 1, '2026-01-01T00:00:00Z');
                   INSERT INTO proxyPools (id, isActive, testStatus, data, createdAt, updatedAt)
                     VALUES ('pool-1', 1, 'passed', '{"type":"http","proxyUrl":"http://127.0.0.1:8080"}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');"#,
            )
            .map_err(|error| busbar_core::Error::Db(error.to_string()))
        })
        .unwrap();
}

fn connection_ids(state: &crate::ApiState) -> Vec<String> {
    state
        .db
        .with(|conn| {
            let mut statement = conn
                .prepare("SELECT id FROM providerConnections ORDER BY id")
                .map_err(|error| busbar_core::Error::Db(error.to_string()))?;
            let rows = statement
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|error| busbar_core::Error::Db(error.to_string()))?;
            rows.collect::<Result<_, _>>().map_err(|error| busbar_core::Error::Db(error.to_string()))
        })
        .unwrap()
}

// go: internal/handlers/dashboard/settings_database_scope_test.go::TestExportDatabase_ScopeSections
#[tokio::test]
async fn database_export_limits_requested_sections() {
    let (_file, state) = test_state();
    seed_scoped_backup(&state);
    let (status, _, bytes) = backup(&state, "GET", "/api/settings/database?scope=apiKeys,combos", None, None).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&bytes));
    let exported = body(&bytes);
    assert!(exported.get("providerConnections").and_then(Value::as_array).is_none_or(Vec::is_empty), "unscoped providerConnections survived: {exported}");
    assert_eq!(exported["apiKeys"].as_array().map(Vec::len), Some(1), "{exported}");
    assert_eq!(exported["combos"].as_array().map(Vec::len), Some(1), "{exported}");
    assert_eq!(exported["scope"]["sections"].as_array().map(Vec::len), Some(2), "{exported}");
}

// go: internal/handlers/dashboard/settings_database_scope_test.go::TestExportDatabase_UnknownScopeSectionRefused
#[tokio::test]
async fn database_export_rejects_unknown_scope_section() {
    let (_file, state) = test_state();
    let (status, _, bytes) = backup(
        &state,
        "GET",
        "/api/settings/database?scope=providerz",
        None,
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
}

// go: internal/handlers/dashboard/settings_database_scope_test.go::TestImportDatabase_ScopedRestoreLeavesOtherSectionsAlone
#[tokio::test]
async fn scoped_database_restore_preserves_unselected_sections() {
    let (_file, state) = test_state();
    seed_scoped_backup(&state);
    let (status, _, bytes) = backup(&state, "GET", "/api/settings/database?scope=providers&provider=anthropic", None, None).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&bytes));
    let scoped = body(&bytes);
    assert_eq!(connection_ids(&state).len(), 2, "the live database still holds both connections");
    // Mutate the live row so a full wipe would be visible: the openai row must survive the scoped import as it stands.
    state
        .db
        .with(|conn| {
            conn.execute("UPDATE providerConnections SET name='Renamed OpenAI' WHERE id='conn-openai'", [])
                .map_err(|error| busbar_core::Error::Db(error.to_string()))
        })
        .unwrap();
    let (status, _, bytes) = backup(&state, "POST", "/api/settings/database", Some(scoped), None).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&bytes));
    assert_eq!(connection_ids(&state).len(), 2, "scoped import disturbed the other sections");
    let openai = state.repo.get_provider_connection_by_id("conn-openai").unwrap().unwrap();
    assert_eq!(openai.name.as_deref(), Some("Renamed OpenAI"), "the openai row must be the untouched live row");
}

// go: internal/handlers/dashboard/settings_database_scope_test.go::TestImportDatabase_ScopedPayloadDropsUnscopedKeys
#[tokio::test]
async fn scoped_database_restore_ignores_unselected_payload_sections() {
    let (_file, state) = test_state();
    seed_scoped_backup(&state);
    state
        .db
        .with(|conn| {
            conn.execute("DELETE FROM providerConnections WHERE id='conn-anthropic'", [])
                .map_err(|error| busbar_core::Error::Db(error.to_string()))
        })
        .unwrap();
    // Claims scope apiKeys but carries provider rows: the restore must not touch providerConnections.
    let hostile = json!({
        "scope": {"sections": ["apiKeys"]},
        "apiKeys": [{"id": "key-1", "key": "sk-cli-1", "name": "cli", "isActive": true}],
        "providerConnections": [{"id": "conn-anthropic", "provider": "anthropic", "authType": "apikey", "name": "Injected", "isActive": true}],
    });
    let (status, _, bytes) = backup(&state, "POST", "/api/settings/database", Some(hostile), None).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&bytes));
    assert_eq!(connection_ids(&state), ["conn-openai"], "provider rows disturbed by a scoped import");
}
