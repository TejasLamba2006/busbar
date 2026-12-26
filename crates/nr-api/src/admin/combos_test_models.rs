//! POST /api/combos/{id}/test-models: probe every member of a combo.

use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Path, State},
    http::{Request, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::ApiState;
use crate::media::error_json::json_error;

pub(super) fn routes() -> Router<ApiState> {
    Router::new().route("/api/combos/{id}/test-models", post(test_models))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct TestRequest {
    models: Vec<String>,
    kind: String,
}

/// Runs the same single-model probe the dashboard's model tester uses.
async fn probe(state: &ApiState, model: &str, kind: &str) -> Value {
    let body = json!({"model": model, "kind": kind}).to_string();
    let request = Request::builder()
        .method("POST")
        .uri("/api/models/test")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .expect("static probe request is valid");
    let response = crate::media::dashboard_routes()
        .with_state(state.clone())
        .oneshot(request)
        .await
        .expect("infallible probe router");
    let bytes = to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap_or_default();
    serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({"ok": false}))
}

async fn test_models(
    State(state): State<ApiState>,
    Path(combo_id): Path<String>,
    request: axum::extract::Request,
) -> Response {
    let Ok(bytes) = to_bytes(request.into_body(), 1 << 20).await else {
        return json_error(StatusCode::BAD_REQUEST, "failed to read body");
    };
    let req: TestRequest = serde_json::from_slice(&bytes).unwrap_or_default();
    let mut kind = if req.kind.is_empty() {
        "llm".to_owned()
    } else {
        req.kind
    };
    let mut models = req.models;
    if models.is_empty() && !combo_id.is_empty() && combo_id != "draft" {
        let combo = match state.repo.get_combo_by_id(&combo_id) {
            Ok(Some(combo)) => combo,
            _ => return json_error(StatusCode::NOT_FOUND, "Combo not found"),
        };
        if !combo.models.is_empty() {
            models = serde_json::from_str(&combo.models).unwrap_or_default();
        }
        if let Some(combo_kind) = combo.kind.filter(|k| !k.is_empty()) {
            kind = combo_kind;
        }
    }
    if models.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "No models in combo to test");
    }
    let mut results = Vec::with_capacity(models.len());
    for model in &models {
        let clean = model.trim();
        if clean.is_empty() {
            continue;
        }
        let verdict = probe(&state, clean, &kind).await;
        let mut item = json!({
            "model": clean,
            "ok": verdict["ok"].as_bool().unwrap_or(false),
            "latencyMs": verdict["latencyMs"].as_i64().unwrap_or(0),
        });
        if let Some(error) = verdict["error"].as_str().filter(|e| !e.is_empty()) {
            item["error"] = json!(error);
        }
        if let Some(status) = verdict["status"].as_i64().filter(|s| *s != 0) {
            item["status"] = json!(status);
        }
        results.push(item);
    }
    let alive = results.iter().filter(|r| r["ok"] == true).count();
    (
        StatusCode::OK,
        Json(json!({
            "comboId": combo_id,
            "summary": {"total": results.len(), "alive": alive, "dead": results.len() - alive},
            "results": results,
        })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use axum::{Router, body::Bytes, routing::any};
    use serde_json::{Value, json};

    use super::super::test_support::{call, test_state};

    /// Go's mock: 200 `pong` for any model, 500 when the body names `bad-model`.
    async fn upstream() -> String {
        let app = Router::new().fallback(any(|body: Bytes| async move {
            if String::from_utf8_lossy(&body).contains("bad-model") {
                (
                    axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                    [("content-type", "application/json")],
                    r#"{"error":{"message":"Model failed"}}"#,
                )
            } else {
                (
                    axum::http::StatusCode::OK,
                    [("content-type", "application/json")],
                    r#"{"choices":[{"message":{"content":"pong"}}]}"#,
                )
            }
        }));
        format!("http://{}", crate::media::test_support::serve(app).await)
    }

    // go: internal/handlers/media/combo_test_models_test.go::TestHandleComboTestModels
    #[tokio::test]
    async fn combo_test_models_reports_alive_and_dead_members() {
        let base = upstream().await;
        let (_file, state) = test_state();
        state
            .repo
            .update_settings_raw(json!({"requireLogin": false}).as_object().unwrap())
            .unwrap();
        crate::media::test_support::seed_connection(
            &state,
            "conn-1",
            "testprov",
            "apikey",
            1,
            json!({"apiKey":"sk-1","baseUrl":base}),
        );
        state
            .repo
            .create_combo(
                "test-combo",
                "test-combo",
                Some("llm"),
                r#"["testprov/good-model", "testprov/bad-model"]"#,
                "",
                "fallback",
            )
            .unwrap();

        // tests models for an existing combo and computes the dead/alive summary
        let (status, resp) = call(&state, "POST", "/api/combos/test-combo/test-models", Some("{}")).await;
        assert_eq!(status, 200, "{resp}");
        assert_eq!(resp["summary"]["total"], 2);
        assert_eq!(resp["summary"]["alive"], 1);
        assert_eq!(resp["summary"]["dead"], 1);
        let results = resp["results"].as_array().unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0]["ok"], true, "first model: {}", results[0]["error"]);
        assert_eq!(results[1]["ok"], false, "second model must fail");

        // supports draft testing by providing the models in the body
        let body = r#"{"models":["testprov/good-model"],"kind":"llm"}"#;
        let (status, resp) = call(&state, "POST", "/api/combos/draft/test-models", Some(body)).await;
        assert_eq!(status, 200, "{resp}");
        assert_eq!(resp["summary"]["alive"], 1);
        assert_eq!(resp["summary"]["dead"], 0);

        // 404 when the combo is not found and no draft models are given
        let (status, _) = call(&state, "POST", "/api/combos/non-existent/test-models", Some("{}")).await;
        assert_eq!(status, 404);

        // 400 when neither the request nor the combo carries models
        state
            .repo
            .create_combo("empty-combo", "empty-combo", Some("llm"), "[]", "", "fallback")
            .unwrap();
        let (status, resp): (_, Value) = call(&state, "POST", "/api/combos/empty-combo/test-models", Some("{}")).await;
        assert_eq!(status, 400, "{resp}");
    }
}
