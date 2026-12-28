#[path = "it/common.rs"]
mod common;

use common::{Env, Reply, Upstream, chat_body};
use serde_json::{Map, Value, json};

async fn muse_upstream(env: &Env) -> Upstream {
    let upstream = env
        .upstream(|_| Reply::sse(
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"ok\"}\n\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"status\":\"completed\",\"output\":[]}}\n\n",
        ))
        .await;
    let mut data = Map::new();
    data.insert("apiKey".into(), json!("sk-muse"));
    data.insert(
        "baseUrl".into(),
        json!(format!("{}/chat/completions", upstream.url)),
    );
    env.repo
        .create_provider_connection("conn-muse", "muse", "apikey", "Muse", Some(1), &data)
        .expect("create Muse connection");
    upstream
}

fn assert_muse_reasoning(body: &Value, effort: &str) {
    assert_eq!(body["reasoning"]["effort"], effort, "wire body: {body}");
    assert!(
        body.get("reasoning_effort").is_none(),
        "disable dialect survived: {body}"
    );
}

// go: internal/integration/muse_reasoning_clamp_test.go::TestMuseResponsesLaneClampsDisabledReasoning
#[tokio::test]
async fn muse_responses_lane_clamps_disabled_reasoning() {
    let env = Env::new();
    let upstream = muse_upstream(&env).await;
    let mut body = chat_body("muse/muse-spark-1.3-contributor", false);
    body["reasoning_effort"] = json!("none");
    env.post("/v1/chat/completions", &body)
        .await
        .assert_status(200);
    assert_muse_reasoning(&upstream.last().json(), "minimal");
}

// go: internal/integration/muse_reasoning_clamp_test.go::TestMuseResponsesLaneClampsTheResponsesDialectDisable
#[tokio::test]
async fn muse_responses_lane_clamps_the_responses_dialect_disable() {
    let env = Env::new();
    let upstream = muse_upstream(&env).await;
    let mut body = chat_body("muse/muse-spark-1.3-contributor", false);
    body["reasoning"] = json!({"effort":"none"});
    env.post("/v1/chat/completions", &body)
        .await
        .assert_status(200);
    assert_muse_reasoning(&upstream.last().json(), "minimal");
}

// go: internal/integration/muse_reasoning_clamp_test.go::TestMuseResponsesLaneAppliesTheModelSuffix
#[tokio::test]
async fn muse_responses_lane_applies_the_model_suffix() {
    let env = Env::new();
    let upstream = muse_upstream(&env).await;
    env.post(
        "/v1/chat/completions",
        &chat_body("muse/muse-spark-1.3-contributor(high)", false),
    )
    .await
    .assert_status(200);
    let request = upstream.last();
    assert_eq!(request.model(), "muse-spark-1.3-contributor");
    assert_muse_reasoning(&request.json(), "high");
}
