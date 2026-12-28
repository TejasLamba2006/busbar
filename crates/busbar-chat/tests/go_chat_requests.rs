use std::sync::Arc;

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use busbar_chat::{ChatState, routes};
use busbar_db::{Db, repo::Repo, schema::ensure_core_schema};
use tempfile::NamedTempFile;
use tower::ServiceExt;

fn app() -> (NamedTempFile, axum::Router) {
    let file = NamedTempFile::new().expect("temp db");
    let db = Db::open(file.path()).expect("open db");
    ensure_core_schema(&db).expect("schema");
    let repo = Arc::new(Repo::new(db.clone()));
    (file, routes().with_state(ChatState::new(db, repo)))
}

async fn post(app: axum::Router, path: &str, body: &str) -> StatusCode {
    app.oneshot(
        Request::builder()
            .method("POST")
            .uri(path)
            .header("content-type", "application/json")
            .body(Body::from(body.to_owned()))
            .expect("request"),
    )
    .await
    .expect("route")
    .status()
}

// go: internal/handlers/chat/chat_test.go::TestHandleChatCompletions_MissingModel
// go: internal/handlers/chat/chat_test.go::TestHandleChatCompletions_InvalidJSON
// go: internal/handlers/chat/chat_test.go::TestHandleChatCompletions_NilBody
#[tokio::test]
async fn invalid_chat_completion_bodies_return_bad_request() {
    let (_file, app) = app();
    for body in [
        r#"{"messages":[{"role":"user","content":"hello"}]}"#,
        "not json",
        "",
    ] {
        assert_eq!(
            post(app.clone(), "/chat/completions", body).await,
            StatusCode::BAD_REQUEST
        );
    }
}

// go: internal/handlers/chat/chat_test.go::TestHandleMessages_MissingModel
// go: internal/handlers/chat/chat_test.go::TestHandleMessages_InvalidJSON
#[tokio::test]
async fn invalid_messages_bodies_return_bad_request() {
    let (_file, app) = app();
    for body in [
        r#"{"messages":[{"role":"user","content":"hello"}]}"#,
        "not json",
    ] {
        assert_eq!(
            post(app.clone(), "/messages", body).await,
            StatusCode::BAD_REQUEST
        );
    }
}

// go: internal/handlers/chat/chat_test.go::TestHandleChatCompletions_NoConnection
// go: internal/handlers/chat/chat_test.go::TestHandleMessages_NoConnection
#[tokio::test]
async fn requests_without_provider_connection_fail() {
    let (_file, app) = app();
    let chat = r#"{"model":"deepseek/deepseek-chat","messages":[{"role":"user","content":"hi"}]}"#;
    let messages = r#"{"model":"deepseek/deepseek-chat","messages":[{"role":"user","content":"hi"}],"max_tokens":100}"#;
    assert_eq!(
        post(app.clone(), "/chat/completions", chat).await,
        StatusCode::BAD_GATEWAY
    );
    assert_eq!(
        post(app, "/messages", messages).await,
        StatusCode::BAD_GATEWAY
    );
}
