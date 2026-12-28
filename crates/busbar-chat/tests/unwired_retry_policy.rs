mod common;

use common::{Reply, call, chat, fixture, spawn_mock};

// Go `attachProviderRetryPolicy`: providerOverrides.<id>.retryPolicy replaces the built-in transient retry
// (503 = 3 retries at 2s); here one retry after 1ms.
#[tokio::test]
async fn provider_retry_policy_override_bounds_transient_retries() {
    let stalled =
        spawn_mock(|_, _| Reply::json(503, r#"{"error":{"message":"service unavailable"}}"#)).await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-ds", 0, &stalled.url);
    f.raw_settings(r#"{"providerOverrides":{"deepseek":{"retryPolicy":{"attempts":1,"delayMs":1}}}}"#);
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("deepseek/deepseek-chat")).await;
    assert_eq!(status.as_u16(), 503, "{body}");
    assert_eq!(stalled.hits(), 2, "one initial attempt and one configured retry");
}
