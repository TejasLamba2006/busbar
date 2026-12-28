use crate::dashboard_routes;
use crate::test_support::{assert_sealed, call, json_request, test_state, with_vault};
use axum::http::StatusCode;

// go: internal/handlers/oauth/remaining_seal_test.go::TestHandleOAuthGrokCliBulkImport_SealsCredentials
#[tokio::test]
async fn grok_bulk_import_seals_credentials() {
    let (access, refresh) = ("grok-bulk-at-secret", "grok-bulk-rt-secret");
    let (state, _dir) = test_state();
    with_vault(&state);
    let body = format!(
        r#"[{{"accessToken":"{access}","refreshToken":"{refresh}","email":"grok@example.com","name":"Grok Bulk"}}]"#
    );
    let (status, out) = call(
        dashboard_routes(state.clone()),
        json_request("POST", "/api/oauth/grok-cli/bulk-import", &body),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["success"], 1, "{out}");
    let id = out["results"][0]["id"].as_str().expect("imported connection id");
    assert_sealed(&state, id, &[access, refresh]);
}

// go: internal/handlers/oauth/remaining_seal_test.go::TestHandleOAuthImportKiroSocialAndCodexBulk_SealsCredentials
#[tokio::test]
async fn pasted_credentials_and_codex_bulk_tokens_are_sealed_at_rest() {
    // HandleOAuthImport
    let (api_key, refresh) = ("import-secret-ak", "import-secret-rt");
    let (state, _dir) = test_state();
    with_vault(&state);
    let body = format!(r#"{{"apiKey":"{api_key}","refreshToken":"{refresh}","name":"Imported Codex"}}"#);
    let (status, out) = call(
        dashboard_routes(state.clone()),
        json_request("POST", "/api/oauth/codex/import", &body),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let id = out["id"].as_str().expect("import id");
    assert_sealed(&state, id, &[api_key, refresh]);

    // HandleOAuthCodexBulkImport
    let access = "codex-bulk-at-secret";
    let (state, _dir) = test_state();
    with_vault(&state);
    let body = format!(r#"{{"tokens":[{{"accessToken":"{access}","name":"Bulk Codex"}}]}}"#);
    let (status, out) = call(
        dashboard_routes(state.clone()),
        json_request("POST", "/api/oauth/codex/bulk-import", &body),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let imported = out["imported"].as_array().expect("imported ids");
    assert_eq!(imported.len(), 1, "{out}");
    assert_sealed(&state, imported[0].as_str().unwrap(), &[access]);
}
