use super::super::{
    exec::exec,
    support::{Reply, mock},
};
use busbar_core::ClientFormat;
use busbar_providers::registry::ProviderFormat;
use serde_json::json;

// go: internal/proxy/executor/zz_google_ai_plan_gap_test.go::TestGoogleAiPlanHasAnExecutor
#[tokio::test]
async fn google_ai_plan_executor_is_registered() {
    // Without its own executor a google-ai-plan request falls through to the generic passthrough
    // and is answered 404 by the upstream: the Interactions endpoint must be the one called.
    let upstream = mock(|_, _| Reply::new(200, "data: [DONE]\n\n").header("content-type", "text/event-stream")).await;
    let base = upstream.url.trim_end_matches('/').to_owned();
    let mut request = exec(
        "google-ai-plan",
        "gemini-3.1-pro-preview",
        &base,
        ProviderFormat::OpenAi,
        ClientFormat::Chat,
        json!({"model":"gemini-3.1-pro-preview","messages":[{"role":"user","content":"hi"}]}),
        false,
    );
    request.conn_data.insert("baseUrl".into(), json!(format!("{base}/v1beta")));
    let _ = crate::registry::executor_for("google-ai-plan").execute(request).await;
    let paths: Vec<String> = upstream.requests().into_iter().map(|seen| seen.path).collect();
    assert_eq!(paths, ["/v1beta/interactions:createPerUserQuota"], "the Interactions endpoint was not called");
}
