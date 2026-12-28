// Single test in its own binary: it changes the process working directory.
mod common;

use axum::http::{Request, StatusCode};
use tower::ServiceExt;

// go: internal/handlers/chat/version_test.go::TestHandleChangelog
#[tokio::test]
async fn changelog_serves_released_file_with_fragments() {
    let f = common::fixture();
    let app = f.app();
    let root = tempfile::tempdir().expect("temp root");
    std::fs::write(
        root.path().join("CHANGELOG.md"),
        "# Changelog\n\n## [Unreleased]\n\n## [1.0.0]\n- shipped thing\n",
    )
    .expect("changelog");
    std::fs::create_dir(root.path().join(".changes")).expect("fragments dir");
    std::fs::write(root.path().join(".changes/7-pending.md"), "- pending thing\n")
        .expect("fragment");
    let deep = root.path().join("a/b");
    std::fs::create_dir_all(&deep).expect("cwd");
    std::env::set_current_dir(&deep).expect("chdir");

    for uri in ["/changelog", "/api/changelog"] {
        let response = app
            .clone()
            .oneshot(Request::builder().uri(uri).body(axum::body::Body::empty()).expect("request"))
            .await
            .expect("route");
        assert_eq!(response.status(), StatusCode::OK, "{uri}");
        assert_eq!(
            response.headers()["content-type"],
            "text/markdown; charset=utf-8"
        );
        let body = axum::body::to_bytes(response.into_body(), 1 << 20).await.expect("body");
        let text = String::from_utf8(body.to_vec()).expect("utf8");
        assert!(text.contains("Changelog"), "{text}");
        assert!(text.contains("shipped thing"), "{text}");
        assert!(text.contains("pending thing"), "{text}");
    }
}
