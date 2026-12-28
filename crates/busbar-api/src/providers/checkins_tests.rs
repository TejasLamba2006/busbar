use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use serde_json::Value;
use tower::ServiceExt;

use super::tests::test_state;
use crate::providers;

#[tokio::test]
async fn checkin_ledgers_use_provider_specific_response_shapes() {
    let (file, mut state) = test_state();
    std::sync::Arc::make_mut(&mut state.config).data_dir = file.path().parent().unwrap().to_owned();
    std::fs::create_dir_all(&state.config.data_dir).unwrap();
    std::fs::write(state.config.data_dir.join("qoder-checkin.json"), r#"{"qoder\u0000conn-1":{"provider":"qoder","account":"work","accountId":"conn-1","outcome":"claimed","checkedAt":"2026-12-19T00:00:00Z","credit":12}}"#).unwrap();
    std::fs::write(state.config.data_dir.join("minimax-checkin.json"), r#"{"minimax-code\u0000conn-2":{"provider":"minimax-code","account":"work","accountId":"conn-2","outcome":"done","checkedAt":"2026-12-19T00:00:00Z","credit":0,"streak":2}}"#).unwrap();
    let qoder = providers::dashboard_routes()
        .with_state(state.clone())
        .oneshot(
            Request::builder()
                .uri("/api/qoder/checkins")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(qoder.status(), StatusCode::OK);
    let payload: Value =
        serde_json::from_slice(&to_bytes(qoder.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(payload["checkins"][0]["accountId"], "conn-1");
    let minimax = providers::dashboard_routes()
        .with_state(state)
        .oneshot(
            Request::builder()
                .uri("/api/minimax/checkins")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(minimax.status(), StatusCode::OK);
    let payload: Value =
        serde_json::from_slice(&to_bytes(minimax.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(payload["checkins"]["conn-2"]["streak"], 2);
}
