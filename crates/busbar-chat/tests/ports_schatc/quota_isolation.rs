//! Go `model_quota_isolation_test.go`: a refusal that names one model parks that model, not the account.

use busbar_chat::connections::SelectCtx;
use busbar_chat::fallback::is_model_scoped_error;
use busbar_db::repo::connection_cooldown_until;
use serde_json::{Value, json};

use crate::common::{Fixture, Reply, call, chat, fixture, spawn_mock};

fn locked(f: &Fixture, id: &str, model: &str) -> bool {
    f.repo.is_connection_model_locked(id, model).expect("lock check")
}

fn select(f: &Fixture, provider: &str, model: &str) -> Result<String, String> {
    f.state
        .get_best_connection(provider, "", &[], model, &SelectCtx::default())
        .map(|selected| selected.conn.id)
        .map_err(|error| error.to_string())
}

fn antigravity(f: &Fixture, id: &str, url: &str, project: &str) {
    let data = json!({"apiKey": "tok-ag", "accessToken": "tok-ag", "baseUrl": url,
        "allowPrivateNetworking": true, "projectId": project,
        "providerSpecificData": {"projectId": project}});
    f.insert_conn("antigravity", id, 1, &data.to_string());
}

fn zen(f: &Fixture, url: &str) {
    f.upstream_conn("opencode-zen", "conn-zen", 1, url);
}

// go: internal/handlers/chat/model_quota_isolation_test.go::TestModelScoped429_DoesNotBlockUnrelatedModelsOnSameAccount
#[tokio::test]
async fn a_model_scoped_429_does_not_block_unrelated_models() {
    let up = spawn_mock(|_, _| {
        Reply::json(
            429,
            r#"{"error":{"message":"Resource has been exhausted (e.g. check quota).","status":"RESOURCE_EXHAUSTED","details":[{"reason":"QUOTA_EXHAUSTED"}]}}"#,
        )
    })
    .await;
    let f = fixture();
    antigravity(&f, "conn-multi", &up.url, "test-proj-429");
    let _ = call(&f.app(), "/chat/completions", &chat("antigravity/claude-sonnet-4-6")).await;

    assert!(locked(&f, "conn-multi", "claude-sonnet-4-6"), "claude-sonnet-4-6 must be locked");
    let data = f.connection_data("conn-multi");
    assert!(
        connection_cooldown_until(&data).is_none(),
        "rateLimitedUntil must not be set for a model-scoped 429: {data}"
    );
    // The dashboard still sees what happened.
    let parsed: Value = serde_json::from_str(&data).expect("data");
    assert_eq!(parsed["status"], "error", "{data}");
    assert!(!parsed["lastError"].is_null(), "lastError must be recorded: {data}");
    assert_eq!(
        select(&f, "antigravity", "gemini-3.8-flash-high").as_deref(),
        Ok("conn-multi"),
        "another model must still select the account"
    );
}

// go: internal/handlers/chat/model_quota_isolation_test.go::TestAccountScoped401_BlocksAllModelsOnSameAccount
#[tokio::test]
async fn an_account_scoped_401_blocks_every_model() {
    let up = spawn_mock(|_, _| {
        Reply::json(401, r#"{"error":{"message":"Invalid OAuth credentials","status":"UNAUTHENTICATED"}}"#)
    })
    .await;
    let f = fixture();
    antigravity(&f, "conn-multi", &up.url, "test-proj-401");
    let _ = call(&f.app(), "/chat/completions", &chat("antigravity/claude-sonnet-4-6")).await;

    let data = f.connection_data("conn-multi");
    let until = connection_cooldown_until(&data);
    assert!(
        until.is_some_and(|until| until > chrono::Utc::now()),
        "rateLimitedUntil must be set for an account-scoped 401: {data}"
    );
    assert!(
        select(&f, "antigravity", "gemini-3.8-flash-high").is_err(),
        "the account is cooling down for every model"
    );
}

// go: internal/handlers/chat/model_quota_isolation_test.go::TestModelScoped402_FundsRequiredDoesNotBlockFreeModels
#[tokio::test]
async fn a_model_scoped_402_does_not_block_free_models() {
    let up = spawn_mock(|_, _| {
        Reply::json(402, r#"{"error":{"message":"Insufficient account funds","type":"insufficient_funds"}}"#)
    })
    .await;
    let f = fixture();
    zen(&f, &up.url);
    let _ = call(&f.app(), "/chat/completions", &chat("opencode-zen/claude-3-7-sonnet")).await;

    assert!(locked(&f, "conn-zen", "claude-3-7-sonnet"), "the paid model must be locked");
    let data = f.connection_data("conn-zen");
    assert!(
        connection_cooldown_until(&data).is_none(),
        "rateLimitedUntil must not be set for a model-scoped 402: {data}"
    );
    assert_eq!(select(&f, "opencode-zen", "space-bunny-free").as_deref(), Ok("conn-zen"));
}

// go: internal/handlers/chat/model_quota_isolation_test.go::TestModelScoped401_UnsupportedModelDoesNotBlockAccount
#[tokio::test]
async fn a_model_scoped_401_unsupported_model_does_not_block_the_account() {
    let up = spawn_mock(|_, _| {
        Reply::json(401, r#"{"error":{"message":"Model mimo-v2.5-free is not supported"}}"#)
    })
    .await;
    let f = fixture();
    zen(&f, &up.url);
    let _ = call(&f.app(), "/chat/completions", &chat("opencode-zen/mimo-v2.5-free")).await;

    assert!(locked(&f, "conn-zen", "mimo-v2.5-free"), "the unsupported model must be locked");
    let data = f.connection_data("conn-zen");
    assert!(
        connection_cooldown_until(&data).is_none(),
        "rateLimitedUntil must not be set for a model-scoped 401: {data}"
    );
    assert_eq!(select(&f, "opencode-zen", "space-bunny-free").as_deref(), Ok("conn-zen"));
}

// go: internal/handlers/chat/model_quota_isolation_test.go::TestModelScopedError_NegativeAuthTestsPinAccountCooldown
#[test]
fn only_a_refusal_naming_the_model_is_model_scoped() {
    let cases = [
        ("401 incorrect api key", 401, "Incorrect API key provided", "claude-3-7-sonnet", false),
        ("401 token type not supported", 401, "Token type is not supported", "claude-3-7-sonnet", false),
        ("401 organization not supported", 401, "Your organization is not supported", "claude-3-7-sonnet", false),
        ("402 Grok credits exhausted", 402, "Grok Build credits are exhausted. Add credits to continue.", "grok-2", false),
        ("500 streaming not supported node error", 500, "streaming is not supported by this node", "claude-3-7-sonnet", false),
        ("503 organization not supported", 503, "Your organization is not supported on this endpoint", "claude-3-7-sonnet", false),
        ("401 unsupported model with model named", 401, "Model mimo-v2.5-free is not supported", "mimo-v2.5-free", true),
        ("402 zen insufficient account funds", 402, "Insufficient account funds", "claude-3-7-sonnet", true),
        ("403 bedrock model without its region", 403, "zai.glm-5.3 is not available for this account. You can explore other available models on Amazon Bedrock.", "global.zai.glm-5.3", true),
        ("403 bedrock names another model", 403, "zai.glm-5.3 is not available for this account.", "global.xai.grok-4.7", false),
        (
            "403 qoder pricingUrl is model scoped",
            403,
            r#"{"code":"112","message":"{\"pricingUrl\":\"https://qoder.com/pricing?client=qoder\"}"}"#,
            "dmodel",
            true,
        ),
        (
            "503 qoder queue timeout is model scoped",
            503,
            r#"qoder model "dfmodel" is still queued after 30s (queueType=p3); retry shortly"#,
            "dfmodel",
            true,
        ),
    ];
    for (name, status, text, model, want) in cases {
        assert_eq!(is_model_scoped_error(status, text, model, &[]), want, "{name}");
    }
}

#[test]
fn an_openrouter_429_for_one_full_upstream_spares_the_account() {
    let text = "Provider returned error";
    let full = br#"{"error":{"message":"Provider returned error","code":429,"metadata":{"raw":"z-ai/glm-5.3:free is temporarily rate-limited upstream. Please retry shortly"}}}"#;
    assert!(is_model_scoped_error(429, text, "z-ai/glm-5.3:free", &[full.as_slice()]));

    let account = br#"{"error":{"message":"Rate limit exceeded: free-models-per-day","code":429}}"#;
    assert!(!is_model_scoped_error(
        429,
        "Rate limit exceeded: free-models-per-day",
        "z-ai/glm-5.3:free",
        &[account.as_slice()],
    ));
}
