use crate::common::*;
use serde_json::{Value, json};

const CATALOG_MODEL: &str = "ds/deepseek-v4-pro";
const DENIED_MODEL: &str = "deepseek/deepseek-chat";

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn same_patterns(got: &[String], want: &[&str]) -> bool {
    got.len() == want.len() && want.iter().all(|w| got.iter().any(|g| g == w))
}

async fn access_of_key(env: &Env, id: &str) -> Value {
    let res = env.get("/api/keys").await;
    res.assert_status(200);
    res.json()
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["id"] == id))
        .unwrap_or_else(|| panic!("api key {id} is not in GET /api/keys"))["access"]
        .clone()
}

async fn models_of_key(env: &Env, id: &str) -> Value {
    let res = env.get(&format!("/api/keys/{id}/models")).await;
    res.assert_status(200);
    res.json()
}

async fn put_access(env: &Env, id: &str, access: Value) {
    env.put(&format!("/api/keys/{id}"), &json!({"access": access}))
        .await
        .assert_status(200);
}

async fn put_access_status(env: &Env, id: &str, access: Value) -> u16 {
    env.put(&format!("/api/keys/{id}"), &json!({"access": access}))
        .await
        .status
}

async fn restrict_test_key(env: &Env, patterns: &[&str]) {
    env.put(
        "/api/keys/integration-key/models",
        &json!({"models": patterns}),
    )
    .await
    .assert_status(200);
}

async fn list_ids(env: &Env) -> Vec<String> {
    let res = env.get("/v1/models").await;
    res.assert_status(200);
    res.json()["data"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|m| m["id"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn assert_access_denial_code(res: &Res) {
    let body = res.json();
    assert_eq!(
        body["error"]["type"],
        "permission_error",
        "body: {}",
        res.trunc()
    );
    assert_eq!(
        body["error"]["code"],
        "insufficient_quota",
        "body: {}",
        res.trunc()
    );
}

// go: internal/integration/keys_access_test.go::TestKeyAccessShapeIsTheSamePolicyAsModels
#[tokio::test]
async fn key_access_shape_is_the_same_policy_as_models() {
    let env = Env::new();
    let (id, _) = env.create_key("access-a").await;
    let want = ["cc/claude-opus-5", "gpt-4o"];
    put_access(&env, &id, json!({"restricted": true, "allow": want})).await;

    let got = models_of_key(&env, &id).await;
    assert!(
        strings(&got["models"]).is_empty(),
        "GET /models = {got}"
    );
    assert_eq!(got["access"]["restricted"], true);
    assert!(
        same_patterns(&strings(&got["access"]["allow"]), &want),
        "access.allow = {got}"
    );
}

// go: internal/integration/keys_access_test.go::TestKeyModelsShapeIsTheSamePolicyAsAccess
#[tokio::test]
async fn key_models_shape_is_the_same_policy_as_access() {
    let env = Env::new();
    let (id, _) = env.create_key("access-b").await;
    let exact = ["claude/claude-opus-5", "openai/gpt-4o"];
    env.put(&format!("/api/keys/{id}/models"), &json!({"models": exact}))
        .await
        .assert_status(200);
    let got = access_of_key(&env, &id).await;
    assert_eq!(
        got["restricted"], true,
        "access.restricted false after writing an allowlist"
    );
    assert!(
        same_patterns(&strings(&got["allow"]), &exact),
        "access.allow = {got}"
    );

    let patterns = ["claude/*", "oc/*"];
    env.put(
        &format!("/api/keys/{id}/models"),
        &json!({"models": patterns}),
    )
    .await
    .assert_status(200);
    let got = access_of_key(&env, &id).await;
    assert_eq!(
        got["restricted"], true,
        "a constrained key was reported open"
    );
    assert!(
        strings(&got["allow"]).is_empty(),
        "access.allow = {got} for a pattern-only allowlist, want empty"
    );
    assert!(same_patterns(
        &strings(&models_of_key(&env, &id).await["models"]),
        &patterns
    ));
}

// go: internal/integration/keys_access_test.go::TestKeyAccessRestrictedEmptyDeniesEverything
#[tokio::test]
async fn key_access_restricted_empty_denies_everything() {
    let env = Env::new();
    let (id, _) = env.create_key("access-c").await;
    put_access(&env, &id, json!({"restricted": true, "allow": []})).await;
    let got = access_of_key(&env, &id).await;
    assert_eq!(got["restricted"], true);
    assert!(strings(&got["allow"]).is_empty());

    put_access(&env, &id, json!({"restricted": false, "allow": []})).await;
    assert_eq!(access_of_key(&env, &id).await["restricted"], false);
    assert!(strings(&models_of_key(&env, &id).await["models"]).is_empty());
}

// go: internal/integration/keys_access_test.go::TestKeyAccessReportsThePlanUnion
#[tokio::test]
async fn key_access_reports_the_plan_union() {
    let env = Env::new();
    let (id, _) = env.create_key("access-f").await;
    let res = env
        .post(
            "/api/plans",
            &json!({"name": "access-union-plan", "allowedModels": ["cc/claude-opus-5"]}),
        )
        .await;
    res.assert_status(200);
    let plan_id = res.json()["id"].as_str().unwrap_or_default().to_owned();
    assert!(!plan_id.is_empty(), "plan create returned no id");
    env.put(&format!("/api/keys/{id}"), &json!({"planId": plan_id}))
        .await
        .assert_status(200);
    put_access(&env, &id, json!({"restricted": true, "allow": ["gpt-4o"]})).await;

    let want = ["gpt-4o", "cc/claude-opus-5"];
    let got = models_of_key(&env, &id).await;
    assert_eq!(got["access"]["restricted"], true);
    assert!(
        same_patterns(&strings(&got["access"]["allow"]), &want),
        "access.allow = {got}"
    );
    assert!(
        strings(&got["models"]).is_empty(),
        "/models must hold only the key's own native rows: {got}"
    );
    assert!(same_patterns(
        &strings(&access_of_key(&env, &id).await["allow"]),
        &want
    ));
}

// go: internal/integration/keys_access_test.go::TestKeyAccessCorruptPayloadKeepsRestriction
#[tokio::test]
async fn key_access_corrupt_payload_keeps_restriction() {
    let env = Env::new();
    let (id, _) = env.create_key("access-d").await;
    let seed = ["cc/claude-opus-5"];
    put_access(&env, &id, json!({"restricted": true, "allow": seed})).await;
    for (name, body) in [
        (
            "allow is not an array",
            json!({"restricted": true, "allow": "gpt-4o"}),
        ),
        (
            "allow holds a non-string",
            json!({"restricted": true, "allow": ["ok", 42]}),
        ),
        ("restricted flag is missing", json!({"allow": ["gpt-4o"]})),
        (
            "restricted is not a boolean",
            json!({"restricted": "yes", "allow": ["gpt-4o"]}),
        ),
    ] {
        assert_eq!(put_access_status(&env, &id, body).await, 400, "{name}");
    }
    let got = access_of_key(&env, &id).await;
    assert_eq!(got["restricted"], true, "the key was widened");
    assert!(same_patterns(&strings(&got["allow"]), &seed));
}

fn media_endpoints() -> Vec<(&'static str, &'static str, Value)> {
    vec![
        (
            "embeddings",
            "/v1/embeddings",
            json!({"model": "denied-model", "input": "hi"}),
        ),
        (
            "images",
            "/v1/images/generations",
            json!({"model": "denied-model", "prompt": "a cat"}),
        ),
        (
            "tts",
            "/v1/audio/speech",
            json!({"model": "denied-model", "input": "hi", "voice": "alloy"}),
        ),
        (
            "stt",
            "/v1/audio/transcriptions",
            json!({"model": "denied-model"}),
        ),
        (
            "systemone",
            "/v1/systemone",
            json!({"model": "denied-model", "state": "s", "questions": {}}),
        ),
        (
            "video generations",
            "/v1/videos/generations",
            json!({"model": "denied-model", "prompt": "a cat"}),
        ),
        (
            "video edits",
            "/v1/videos/edits",
            json!({"model": "denied-model", "prompt": "a cat"}),
        ),
        (
            "video extensions",
            "/v1/videos/extensions",
            json!({"model": "denied-model", "prompt": "a cat"}),
        ),
        (
            "search",
            "/v1/search",
            json!({"model": "denied-model", "query": "hi"}),
        ),
        (
            "scrape",
            "/v1/scrape",
            json!({"model": "denied-model", "url": "https://example.com"}),
        ),
    ]
}

// go: internal/integration/key_access_media_test.go::TestRestrictedKeyDeniedOnEveryMediaEndpoint
#[tokio::test]
async fn restricted_key_denied_on_every_media_endpoint() {
    let env = Env::new();
    restrict_test_key(&env, &["only-this-model"]).await;
    for (name, path, body) in media_endpoints() {
        let res = env.post(path, &body).await;
        assert_eq!(res.status, 403, "{name}: POST {path} body: {}", res.trunc());
        assert_eq!(
            res.error_message(),
            r#"This API key is not allowed to use model "denied-model""#,
            "{name}"
        );
    }
}

// go: internal/integration/key_access_media_test.go::TestRestrictedKeyStillDeniedOnChatLanes
#[tokio::test]
async fn restricted_key_still_denied_on_chat_lanes() {
    let env = Env::new();
    restrict_test_key(&env, &["only-this-model"]).await;
    let lanes = [
        ("/v1/chat/completions", chat_body("denied-model", false)),
        (
            "/v1/messages",
            json!({"model": "denied-model", "max_tokens": 16, "messages": [{"role": "user", "content": "hi"}]}),
        ),
        (
            "/v1/responses",
            json!({"model": "denied-model", "input": "hi"}),
        ),
    ];
    for (path, body) in lanes {
        env.post(path, &body).await.assert_status(403);
    }
}

// go: internal/integration/key_access_media_test.go::TestUnrestrictedKeyReachesEveryMediaEndpoint
#[tokio::test]
async fn unrestricted_key_reaches_every_media_endpoint() {
    let env = Env::new();
    for (name, path, body) in media_endpoints() {
        let res = env.post(path, &body).await;
        assert_ne!(
            res.status,
            403,
            "{name}: POST {path} = 403 for a key with no allowlist: {}",
            res.trunc()
        );
    }
}

// go: internal/integration/key_access_media_test.go::TestMediaGateIgnoresUnresolvableModels
#[tokio::test]
async fn media_gate_ignores_unresolvable_models() {
    let env = Env::new();
    restrict_test_key(&env, &["gpt-4o"]).await;
    env.post(
        "/v1/embeddings",
        &json!({"model": "no-such-model-anywhere", "input": "hi"}),
    )
    .await
    .assert_status(403);
}

fn seeded_key_id(env: &Env) -> String {
    env.repo
        .get_api_key_by_key(&env.api_key)
        .expect("GetApiKeyByKey")
        .expect("seeded api key not found")
        .id
}

// go: internal/integration/key_model_access_test.go::TestReSellerKeyRestrictionEndToEnd
#[tokio::test]
async fn re_seller_key_restriction_end_to_end() {
    let (env, upstream) = Env::provider().await;
    env.repo
        .set_allowed_models(&seeded_key_id(&env), &[CATALOG_MODEL.to_owned()])
        .expect("SetAllowedModels");
    let before = upstream.count();

    env.post("/v1/chat/completions", &chat_body(DENIED_MODEL, false))
        .await
        .assert_status(403);
    assert_eq!(
        upstream.count(),
        before,
        "the denied call must not leave the gateway"
    );

    env.post("/v1/chat/completions", &chat_body(CATALOG_MODEL, false))
        .await
        .assert_status(200);
    assert_eq!(upstream.count(), before + 1);
    assert_eq!(
        upstream.last().model(),
        "deepseek-v4-pro",
        "the prefix must be stripped"
    );
}

// go: internal/integration/key_model_access_test.go::TestReSellerKeyRestrictionListMustAgreeWithDispatch
#[tokio::test]
async fn re_seller_key_restriction_list_must_agree_with_dispatch() {
    let (env, _up) = Env::provider().await;
    let key_id = seeded_key_id(&env);
    env.repo
        .set_allowed_models(&key_id, &[CATALOG_MODEL.to_owned()])
        .expect("SetAllowedModels");
    let listed = list_ids(&env).await;
    assert!(
        listed.iter().any(|id| id == CATALOG_MODEL),
        "listing must not hide the key's own model: {listed:?}"
    );
    assert!(
        !listed.iter().any(|id| id == DENIED_MODEL),
        "listing must not disclose a model the key cannot call"
    );

    env.repo
        .set_allowed_models(&key_id, &[DENIED_MODEL.to_owned()])
        .expect("SetAllowedModels");
    let listed = list_ids(&env).await;
    assert!(
        listed.is_empty(),
        "want 0 models for a key restricted to an unlisted model: {listed:?}"
    );
}

async fn deny_all_key(env: &Env) {
    env.repo
        .set_allowed_models("integration-key", &["!*".to_owned()])
        .expect("set deny-all allowlist");
}

// go: internal/integration/key_policy_routing_test.go::TestDenyAllKeyIsRefusedOnEveryInferenceLane
#[tokio::test]
async fn deny_all_key_is_refused_on_every_inference_lane() {
    let env = Env::new();
    env.add_combo("combo-1", "resilient", &["deepseek/deepseek-chat"]);
    deny_all_key(&env).await;
    let lanes = [
        (
            "chat completions",
            "/v1/chat/completions",
            chat_body("ds/deepseek-chat", false),
        ),
        (
            "messages",
            "/v1/messages",
            claude_messages_body("ds/deepseek-chat", false),
        ),
        (
            "responses",
            "/v1/responses",
            json!({"model": "ds/deepseek-chat", "input": "hi"}),
        ),
        (
            "combo",
            "/v1/chat/completions",
            chat_body("resilient", false),
        ),
        (
            "embeddings",
            "/v1/embeddings",
            json!({"model": "ds/deepseek-chat", "input": "hi"}),
        ),
        (
            "images",
            "/v1/images/generations",
            json!({"model": "ds/deepseek-chat", "prompt": "a cat"}),
        ),
    ];
    for (name, path, body) in lanes {
        let res = env.post(path, &body).await;
        assert_eq!(res.status, 403, "{name}: POST {path} body: {}", res.trunc());
        assert_access_denial_code(&res);
    }
}

// go: internal/integration/key_policy_routing_test.go::TestDenyAllKeySeesNoModels
#[tokio::test]
async fn deny_all_key_sees_no_models() {
    let (env, _up) = Env::provider().await;
    deny_all_key(&env).await;
    assert!(
        list_ids(&env).await.is_empty(),
        "want an empty list for a deny-all key"
    );
    let res = env.get("/v1/models/embedding").await;
    res.assert_status(200);
    assert!(
        res.json()["data"].as_array().is_some_and(Vec::is_empty),
        "kind listing = {}",
        res.trunc()
    );
}

// go: internal/integration/key_policy_routing_test.go::TestAllowlistedKeyListsExactlyItsModels
#[tokio::test]
async fn allowlisted_key_lists_exactly_its_models() {
    let (env, _up) = Env::provider().await;
    restrict_test_key(&env, &["ds/deepseek-chat"]).await;
    let ids = list_ids(&env).await;
    assert!(
        !ids.is_empty(),
        "/v1/models is empty for a key allowed exactly one connected model"
    );
    assert!(
        ids.iter().all(|id| id == "ds/deepseek-chat"),
        "/v1/models = {ids:?}"
    );
    env.post(
        "/v1/chat/completions",
        &chat_body("ds/deepseek-chat", false),
    )
    .await
    .assert_status(200);
}

// go: internal/integration/key_policy_routing_test.go::TestComboGrantDoesNotGrantDirectLeafAccess
#[tokio::test]
async fn combo_grant_does_not_grant_direct_leaf_access() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-ds", "deepseek", "DeepSeek", &upstream, "sk-upstream")
        .await;
    env.add_combo("combo-1", "resilient", &["deepseek/deepseek-chat"]);
    restrict_test_key(&env, &["resilient"]).await;
    env.post("/v1/chat/completions", &chat_body("resilient", false))
        .await
        .assert_status(200);
    let res = env
        .post(
            "/v1/chat/completions",
            &chat_body("ds/deepseek-chat", false),
        )
        .await;
    res.assert_status(403);
    assert_access_denial_code(&res);
}

// go: internal/integration/key_policy_routing_test.go::TestDeniedModelIsNotDescribedByModelsInfo
#[tokio::test]
async fn denied_model_is_not_described_by_models_info() {
    let env = Env::new();
    restrict_test_key(&env, &["only-this-model"]).await;
    let res = env.get("/v1/models/info?id=ds/deepseek-chat").await;
    res.assert_status(403);
    assert_access_denial_code(&res);
}

// go: internal/integration/key_policy_routing_test.go::TestAllowlistFollowsTheAliasTheCallerUsed
#[tokio::test]
async fn allowlist_follows_the_alias_the_caller_used() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-ds", "deepseek", "DeepSeek", &upstream, "sk-upstream")
        .await;
    env.repo
        .set_kv("modelAliases", "team-fast", r#""deepseek/deepseek-chat""#)
        .expect("set model alias");
    restrict_test_key(&env, &["team-fast"]).await;
    env.post("/v1/chat/completions", &chat_body("team-fast", false))
        .await
        .assert_status(200);
    restrict_test_key(&env, &["team-fast"]).await;
    let direct = env
        .post(
            "/v1/chat/completions",
            &chat_body("ds/deepseek-chat", false),
        )
        .await;
    direct.assert_status(403);
    assert_access_denial_code(&direct);
}

// go: internal/integration/key_policy_routing_test.go::TestStrictProxyRefusalIsABadGateway
#[tokio::test]
async fn strict_proxy_refusal_is_a_bad_gateway() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-ds", "deepseek", "DeepSeek", &upstream, "sk-upstream")
        .await;
    let proxy = env
        .upstream(|_| Reply::json(502, "proxy refuses to tunnel"))
        .await;
    let pool_id = env
        .repo
        .insert_proxy_pool_data(&busbar_db::repo::ProxyPoolData {
            name: "pool-strict".into(),
            proxy_url: proxy.url.clone(),
            r#type: "http".into(),
            no_proxy: String::new(),
            strict_proxy: true,
            last_tested_at: None,
            last_error: None,
            is_active: None,
        })
        .expect("create strict pool")["id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    env.put(
        "/api/connections/conn-ds",
        &json!({"proxyPoolId": pool_id, "providerSpecificData": {"proxyPoolId": pool_id}}),
    )
    .await
    .assert_status(200);
    let res = env
        .post(
            "/v1/chat/completions",
            &chat_body("ds/deepseek-chat", false),
        )
        .await;
    res.assert_status(502);
    assert_eq!(
        upstream.count(),
        0,
        "strict traffic escaped over the real IP"
    );
}

#[tokio::test]
async fn a_plan_list_and_a_deny_entry_bind_media_and_the_model_list() {
    let (env, _up) = Env::provider().await;
    let plan = env
        .post("/api/plans", &json!({"name": "media-plan", "allowedModels": ["only-this-model"]}))
        .await;
    plan.assert_status(200);
    let plan_id = plan.json()["id"].as_str().expect("plan id").to_owned();
    env.put(&format!("/api/keys/{}", seeded_key_id(&env)), &json!({"planId": plan_id}))
        .await
        .assert_status(200);
    for (name, path, body) in media_endpoints() {
        let res = env.post(path, &body).await;
        assert_eq!(res.status, 403, "{name}: {}", res.trunc());
    }
    let ids = list_ids(&env).await;
    assert!(ids.is_empty(), "/v1/models shows what the plan does not allow: {ids:?}");

    let env = Env::new();
    env.repo
        .set_allowed_models(&seeded_key_id(&env), &["!openai/gpt-image-1".to_owned()])
        .expect("SetAllowedModels");
    env.post("/v1/images/generations", &json!({"model": "gpt-image-1", "prompt": "a cat"}))
        .await
        .assert_status(403);
}

#[tokio::test]
async fn a_plain_key_uses_the_account_it_added() {
    let (env, up) = Env::provider().await;
    env.add_connection_data(
        "conn-own",
        "deepseek",
        "own",
        json!({
            "apiKey": "sk-own",
            "baseUrl": format!("{}/chat/completions", up.url),
            "providerSpecificData": {"ownerKeyId": seeded_key_id(&env), "clientActive": true},
        }),
    );
    env.post("/v1/chat/completions", &chat_body("ds/deepseek-chat", false))
        .await
        .assert_status(200);
    assert_eq!(up.last().header("authorization"), "Bearer sk-own");
}
