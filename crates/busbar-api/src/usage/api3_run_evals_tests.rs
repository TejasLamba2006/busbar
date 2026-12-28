use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::{evals, parity_tests::state};

fn upstream() -> (String, std::sync::Arc<std::sync::Mutex<Vec<Value>>>) {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let capture = seen.clone();
    let app = axum::Router::new().route("/v1/chat/completions", axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
        let capture = capture.clone();
        async move {
            capture.lock().unwrap().push(body);
            axum::Json(json!({"id":"resp-1","choices":[{"message":{"content":"The answer is 4."}}],"usage":{"prompt_tokens":1,"completion_tokens":1}}))
        }
    }));
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            tx.send(format!("http://{}", listener.local_addr().unwrap()))
                .unwrap();
            axum::serve(listener, app).await.unwrap();
        });
    });
    (rx.recv().unwrap(), seen)
}

fn seed_suite(state: &crate::ApiState, id: &str) {
    let suite = busbar_db::usage::EvalSuite {
        id: id.into(),
        name: id.into(),
        source: "custom".into(),
        cases: if id == "model-suite" {
            vec![busbar_db::usage::EvalCase {
                id: "pass-1".into(),
                name: "Contains answer".into(),
                model: "unknown-provider/no-model".into(),
                input: busbar_db::usage::EvalCaseInput {
                    messages: vec![busbar_db::usage::EvalMessage {
                        role: "user".into(),
                        content: "What is 2+2?".into(),
                    }],
                    max_tokens: 0,
                },
                expected: busbar_db::usage::EvalCaseExpected {
                    strategy: "contains".into(),
                    value: "answer".into(),
                },
                ..Default::default()
            }]
        } else {
            vec![
                busbar_db::usage::EvalCase {
                    id: "pass-1".into(),
                    name: "Contains answer".into(),
                    model: String::new(),
                    input: busbar_db::usage::EvalCaseInput {
                        messages: vec![busbar_db::usage::EvalMessage {
                            role: "user".into(),
                            content: "What is 2+2?".into(),
                        }],
                        max_tokens: 0,
                    },
                    expected: busbar_db::usage::EvalCaseExpected {
                        strategy: "contains".into(),
                        value: "answer".into(),
                    },
                    ..Default::default()
                },
                busbar_db::usage::EvalCase {
                    id: "fail-1".into(),
                    name: "Exact miss".into(),
                    model: String::new(),
                    input: busbar_db::usage::EvalCaseInput {
                        messages: vec![busbar_db::usage::EvalMessage {
                            role: "user".into(),
                            content: "What is 3+3?".into(),
                        }],
                        max_tokens: 0,
                    },
                    expected: busbar_db::usage::EvalCaseExpected {
                        strategy: "exact".into(),
                        value: "nope".into(),
                    },
                    ..Default::default()
                },
            ]
        },
        ..Default::default()
    };
    state.repo.save_custom_eval_suite(suite).unwrap();
}

async fn execute(state: &crate::ApiState, body: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("POST")
        .uri("/api/evals/run")
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let response = evals::run_evals_for_test(state.clone(), request).await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

// go: internal/handlers/dashboard/evals_test.go::TestHandleRunEvalSuite_ThroughChatDispatch
#[tokio::test]
async fn eval_run_dispatches_each_case_and_persists_results() {
    let (_dir, state) = state();
    let (base, seen) = upstream();
    let mut data = busbar_db::repo::Obj::new();
    data.insert("apiKey".into(), json!("sk-test-key"));
    data.insert("baseUrl".into(), json!(base));
    state
        .chat
        .repo
        .create_provider_connection(
            "eval-connection",
            "openai",
            "apikey",
            "fixture",
            None,
            &data,
        )
        .unwrap();
    seed_suite(&state, "run-suite");
    let (status, run) = execute(&state, r#"{"suiteId":"run-suite"}"#).await;
    assert_eq!(status, StatusCode::OK, "{run}");
    assert_eq!(run["summary"]["total"], 2);
    assert_eq!(run["summary"]["passed"], 1);
    assert_eq!(run["summary"]["failed"], 1);
    assert_eq!(run["results"][0]["caseId"], "pass-1");
    assert_eq!(run["results"][1]["caseId"], "fail-1");
    assert_eq!(seen.lock().unwrap().len(), 2);
    let list = evals::dashboard_routes()
        .with_state(state.clone())
        .oneshot(
            Request::builder()
                .uri("/api/evals")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let payload: Value =
        serde_json::from_slice(&to_bytes(list.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(payload["recentRuns"][0]["suiteId"], "run-suite");
    assert_eq!(payload["recentRuns"][0]["passed"], 1);
    assert_eq!(payload["recentRuns"][0]["failed"], 1);
}

// go: internal/handlers/dashboard/evals_test.go::TestHandleRunEvalSuite_ModelTargetOverridesCaseModel
#[tokio::test]
async fn eval_run_target_overrides_unroutable_case_model() {
    let (_dir, state) = state();
    let (base, seen) = upstream();
    let mut data = busbar_db::repo::Obj::new();
    data.insert("apiKey".into(), json!("sk-test-key"));
    data.insert("baseUrl".into(), json!(base));
    state
        .chat
        .repo
        .create_provider_connection(
            "eval-connection",
            "openai",
            "apikey",
            "fixture",
            None,
            &data,
        )
        .unwrap();
    seed_suite(&state, "model-suite");
    let (status, baseline) = execute(&state, r#"{"suiteId":"model-suite"}"#).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(baseline["summary"]["passed"], 0);
    assert_eq!(baseline["results"].as_array().unwrap().len(), 1);
    assert_eq!(seen.lock().unwrap().len(), 0);
    let (status, targeted) = execute(
        &state,
        r#"{"suiteId":"model-suite","target":{"type":"model","id":"openai/gpt-4o"}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{targeted}");
    assert_eq!(targeted["targetType"], "model");
    assert_eq!(targeted["targetId"], "openai/gpt-4o");
    assert_eq!(targeted["targetLabel"], "Model: openai/gpt-4o");
    assert_eq!(targeted["summary"]["passed"], 1, "{targeted}");
    assert_eq!(targeted["summary"]["failed"], 0);
    assert_eq!(seen.lock().unwrap().len(), 1);
}
