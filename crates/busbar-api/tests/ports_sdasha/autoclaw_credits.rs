use axum::http::StatusCode;

use crate::support::{call_raw, send, state};

// go: internal/handlers/dashboard/autoclaw_credits_test.go::TestHandleGetAutoClawCreditsServesSnapshot
// go: internal/handlers/dashboard/autoclaw_credits_test.go::TestHandleGetAutoClawCreditsMissingFileIs404
// One test: AUTOCLAW_SNAPSHOT is process-wide, so the two Go cases run in sequence.
#[tokio::test]
async fn autoclaw_credits_serve_the_snapshot_and_404_without_one() {
    let (_file, state) = state();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("autoclaw-credits.json");
    std::fs::write(
        &path,
        r#"{
	  "total": 1118,
	  "rewardPoints": 1118,
	  "ledger": [{"description":"AutoClaw GLM-5.3-Flash model usage","date":"12/06/2026, 11:12","amount":-1}],
	  "capturedAt": "2026-12-06T03:35:46.000Z",
	  "source": "autoclaw-credits-panel"
	}"#,
    )
    .unwrap();
    unsafe { std::env::set_var("AUTOCLAW_SNAPSHOT", &path) };
    let request = axum::http::Request::get("/api/usage/autoclaw-credits")
        .body(axum::body::Body::empty())
        .unwrap();
    let (status, headers, body) = send(&state, request).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(headers.get("cache-control").unwrap(), "no-store");
    let body = String::from_utf8(body.to_vec()).unwrap();
    for want in [r#""total":1118"#, "GLM-5.3-Flash", r#""rewardPoints":1118"#] {
        assert!(body.contains(want), "body missing {want}: {body}");
    }

    unsafe { std::env::set_var("AUTOCLAW_SNAPSHOT", dir.path().join("nope.json")) };
    let (status, body) = call_raw(&state, "GET", "/api/usage/autoclaw-credits", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body:?}");
}
