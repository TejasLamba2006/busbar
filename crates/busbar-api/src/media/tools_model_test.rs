use axum::{
    Json, Router,
    body::{Body, Bytes, to_bytes},
    extract::State,
    http::{Request, StatusCode, header},
    response::IntoResponse,
    routing::post,
};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use tower::ServiceExt;

use crate::ApiState;

#[path = "tools_model_probe.rs"]
mod probe;
use probe::{ProbeResult, is_probe_kind, read_probe_result};

fn refusal(status: StatusCode, message: impl Into<String>) -> axum::response::Response {
    (
        status,
        Json(ProbeResult { error: message.into(), ..ProbeResult::default() }.to_json(0)),
    )
        .into_response()
}
#[derive(serde::Deserialize)]
struct TestRequest {
    model: String,
    #[serde(default)]
    kind: String,
}

async fn test_model(State(state): State<ApiState>, body: Bytes) -> axum::response::Response {
    let Ok(input) = serde_json::from_slice::<TestRequest>(&body) else {
        return refusal(StatusCode::BAD_REQUEST, "Model required");
    };
    let model = input.model.trim();
    if model.is_empty() {
        return refusal(StatusCode::BAD_REQUEST, "Model required");
    }
    if !is_probe_kind(&input.kind) {
        return refusal(
            StatusCode::BAD_REQUEST,
            format!("unsupported model kind: {}", input.kind),
        );
    }
    let started = Instant::now();
    let (path, probe_body) = probe_for(&input.kind, model);
    let request = Request::builder()
        .method("POST")
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(probe_body));
    let Ok(request) = request else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":"failed to build probe"})),
        )
            .into_response();
    };
    let app = crate::media::engine_routes()
        .with_state(state.clone())
        .merge(busbar_chat::routes().with_state(state.chat.clone()));
    let result = tokio::time::timeout(
        Duration::from_secs(45),
        crate::media::PROBE.scope(true, busbar_chat::probe::scope(app.oneshot(request))),
    )
    .await;
    let Ok(Ok(response)) = result else {
        return Json(
            json!({"ok":false,"latencyMs":started.elapsed().as_millis(),"error":"probe timed out"}),
        )
        .into_response();
    };
    let status = response.status();
    let bytes = match to_bytes(response.into_body(), 8 << 20).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return Json(json!({"ok":false,"latencyMs":started.elapsed().as_millis(),"status":status.as_u16(),"error":"probe response too large"})).into_response();
        }
    };
    Json(read_probe_result(&input.kind, status.as_u16(), &bytes).to_json(started.elapsed().as_millis()))
        .into_response()
}

/// Go `ProbeModelForHealth`: the dashboard Test button's chat probe, reduced to a verdict.
pub(crate) async fn probe_for_health(
    state: &ApiState,
    model: &str,
) -> busbar_resilience::modelhealth::Verdict {
    let body = Bytes::from(json!({"model": model}).to_string());
    let response = test_model(State(state.clone()), body).await;
    let bytes = to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap_or_default();
    let out: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let text = |key: &str| {
        out.get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    busbar_resilience::modelhealth::Verdict {
        ok: out.get("ok").and_then(Value::as_bool).unwrap_or(false),
        error: text("error"),
        blocked: out.get("blocked").and_then(Value::as_bool).unwrap_or(false),
        reset_at: text("resetAt"),
    }
}

fn probe_for(kind: &str, model: &str) -> (&'static str, Vec<u8>) {
    let path = match kind {
        "embedding" => "/v1/embeddings",
        "image" => "/v1/images/generations",
        "tts" => "/v1/audio/speech",
        "stt" => "/v1/audio/transcriptions",
        "video" => "/v1/videos/generations",
        "systemone" => "/v1/systemone",
        _ => "/chat/completions",
    };
    let mut request = json!({"model":model});
    match kind {
        "embedding" => request["input"] = json!("test"),
        "image" | "video" => request["prompt"] = json!("test"),
        "tts" => {
            request["input"] = json!("Hello, this is a probe.");
            request["voice"] = json!("alloy");
        }
        "stt" => {
            request["file"] = json!(
                "data:audio/wav;base64,UklGRiQAAABXQVZFZm10IBAAAAABAAEAQB8AAIA+AAACABAAZGF0YQAAAAA="
            );
        }
        "systemone" => {
            let shape = model
                .split_once('/')
                .map_or("questions", |(provider, name)| {
                    if busbar_providers::models::provider_model_payload_shape(provider, name)
                        == "fields"
                    {
                        "fields"
                    } else {
                        "questions"
                    }
                });
            request["state"] = json!("Customer: I was charged twice for my order this morning.");
            request[shape] = if shape == "fields" {
                json!({"probe":{"type":"text","instructions":"Extract the billing issue reported by the customer."}})
            } else {
                json!({"probe":{"type":"noul","instructions":"Is the customer reporting a billing problem?"}})
            };
        }
        _ => {
            request["messages"] = json!([{"role":"user","content":"hi"}]);
            request["max_tokens"] = json!(1024);
            request["stream"] = json!(false);
        }
    }
    (path, serde_json::to_vec(&request).unwrap_or_default())
}

pub(super) fn routes() -> Router<crate::ApiState> {
    Router::new().route("/api/models/test", post(test_model))
}


#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use axum::{extract::Request, response::IntoResponse};

    use super::*;
    use crate::media::test_support::{post as post_to, seed_connection, serve, state};

    // go: internal/handlers/media/model_test_ping_test.go::TestProbeContextFlag
    #[tokio::test]
    async fn probe_context_flag() {
        assert!(!crate::media::is_probe(), "a plain context is not a probe context");
        let inside = crate::media::PROBE
            .scope(true, async { crate::media::is_probe() })
            .await;
        assert!(inside, "a probe context reports true");
    }

    // go: internal/handlers/media/model_test_ping_kind_test.go::TestHandleTestModelLLMProbeKind
    #[tokio::test]
    async fn llm_probe_kind_reaches_the_chat_lane() {
        let chat_calls = Arc::new(AtomicUsize::new(0));
        let counter = chat_calls.clone();
        let address = serve(Router::new().fallback(move |request: Request| {
            let counter = counter.clone();
            async move {
                let path = request.uri().path().to_owned();
                if !path.contains("chat") {
                    return (
                        StatusCode::NOT_FOUND,
                        Json(json!({"error":{"message":format!("unexpected probe lane: {path}")}})),
                    )
                        .into_response();
                }
                counter.fetch_add(1, Ordering::SeqCst);
                Json(json!({"choices":[{"message":{"content":"hello"}}]})).into_response()
            }
        }))
        .await;
        let (_dir, state) = state();
        seed_connection(
            &state,
            "conn-llm-kind",
            "openai",
            "apikey",
            1,
            json!({"apiKey":"sk-test","baseUrl":format!("http://{address}")}),
        );
        // (name, body, wantStatus, wantOK, wantErrPart)
        let cases = [
            ("dashboard default llm kind", r#"{"model":"openai/gpt-6.2-sol","kind":"llm"}"#, StatusCode::OK, true, ""),
            ("empty kind keeps working", r#"{"model":"openai/gpt-6.2-sol"}"#, StatusCode::OK, true, ""),
            ("unknown kind is still rejected", r#"{"model":"openai/gpt-6.2-sol","kind":"bogus"}"#, StatusCode::BAD_REQUEST, false, "unsupported model kind: bogus"),
        ];
        for (name, body, want_status, want_ok, want_error) in cases {
            let (status, _, bytes) = post_to(
                routes(),
                &state,
                "/api/models/test",
                "application/json",
                body.as_bytes().to_vec(),
                &[],
            )
            .await;
            let result: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(status, want_status, "{name}: {result}");
            assert_eq!(result["ok"], want_ok, "{name}: {result}");
            assert!(
                result["error"].as_str().unwrap_or_default().contains(want_error),
                "{name}: error {:?} should contain {want_error:?}",
                result["error"]
            );
        }
        assert_eq!(chat_calls.load(Ordering::SeqCst), 2, "chat probe calls (llm and empty kind)");
    }
}
