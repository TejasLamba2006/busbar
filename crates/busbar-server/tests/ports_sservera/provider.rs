//! Provider share links (`/add`, bulk keys) and `require_parameters` steering.
use axum::http::Method;
use serde_json::{Value, json};

use crate::common::*;

async fn spa(env: &Env, path: &str) -> Res {
    let res = env.req(Method::GET, path).no_auth().send().await;
    res.assert_status(200);
    res
}

fn is_spa_document(res: &Res) -> bool {
    let body = res.text().to_lowercase();
    body.contains("<html") || body.contains("<!doctype")
}

// go: internal/integration/provider_share_url_test.go::TestV1AddServesTheSPA
#[tokio::test]
async fn v1_add_serves_the_spa() {
    let env = Env::new();
    let res = spa(&env, "/v1/add").await;
    assert!(is_spa_document(&res), "GET /v1/add did not serve the SPA document: {}", res.trunc());
}

// go: internal/integration/provider_share_url_test.go::TestAddServesTheSPAAlias
#[tokio::test]
async fn add_serves_the_spa_alias() {
    let env = Env::new();
    let res = spa(&env, "/add").await;
    assert!(is_spa_document(&res), "GET /add did not serve the SPA document: {}", res.trunc());
}

// go: internal/integration/provider_share_url_test.go::TestV1AddFragmentNeverReachesTheServer
#[tokio::test]
async fn v1_add_fragment_never_reaches_the_server() {
    let env = Env::new();
    let res = spa(&env, "/v1/add").await;
    assert!(!res.text().contains("sk-integration"), "server-rendered body leaked a credential");
}

fn models_upstream(models: &'static str) -> impl Fn(&UpReq) -> Reply + Send + Sync + 'static {
    move |req| {
        if req.path.ends_with("/models") {
            Reply::json(200, models)
        } else {
            chat_completion()
        }
    }
}

async fn create_shared_node(env: &Env, up: &Upstream, name: &str, prefix: &str) -> Res {
    let res = env
        .post(
            "/api/provider-nodes",
            &json!({
                "name": name, "prefix": prefix, "apiType": "chat",
                "baseUrl": format!("{}/v1", up.url), "type": "openai-compatible", "urlSuffix": prefix,
            }),
        )
        .await;
    assert_eq!(res.status, 201, "create node: {}", res.trunc());
    res
}

// go: internal/integration/provider_share_url_test.go::TestProviderShareLinkBulkBlockWritesEveryKey
#[tokio::test]
async fn provider_share_link_bulk_block_writes_every_key() {
    let env = Env::new();
    let up = env
        .upstream(models_upstream(r#"{"object":"list","data":[{"id":"m-1"}]}"#))
        .await;
    let provider = "openai-compatible-chat-bulkme";
    create_shared_node(&env, &up, "Bulk Me", "bulkme").await;
    for (i, key) in ["sk-a", "sk-b", "sk-c"].into_iter().enumerate() {
        let res = env
            .post(
                "/api/connections",
                &json!({
                    "provider": provider, "authType": "compatible", "apiKey": key,
                    "name": format!("Bulk Key {}", i + 1), "priority": i + 1,
                }),
            )
            .await;
        assert!(matches!(res.status, 200 | 201), "create connection {}: {}", i + 1, res.trunc());
    }
    let conns = env.repo.get_provider_connections(provider, false).expect("read connections");
    assert_eq!(conns.len(), 3, "connection count");
    let seen: Vec<String> = conns
        .iter()
        .map(|c| {
            serde_json::from_str::<Value>(&c.data).map_or(String::new(), |d| {
                d["apiKey"].as_str().unwrap_or_default().to_owned()
            })
        })
        .collect();
    for want in ["sk-a", "sk-b", "sk-c"] {
        assert!(seen.iter().any(|k| k == want), "no connection carries {want:?}; got {seen:?}");
    }
}

// go: internal/integration/provider_share_url_test.go::TestProviderShareLinkAddsNodeConnectionAndModels
#[tokio::test]
async fn provider_share_link_adds_node_connection_and_models() {
    let env = Env::new();
    let up = env
        .upstream(models_upstream(r#"{"object":"list","data":[{"id":"m-1"},{"id":"m-2"}]}"#))
        .await;
    let provider = "openai-compatible-chat-shareme";
    let node = create_shared_node(&env, &up, "Share Me", "shareme").await;
    assert_eq!(node.json()["node"]["id"], provider, "{}", node.trunc());

    let conn = env
        .post(
            "/api/connections",
            &json!({"provider": provider, "authType": "compatible", "apiKey": "sk-shared", "name": "Share Me Key"}),
        )
        .await;
    assert!(matches!(conn.status, 200 | 201), "create connection: {}", conn.trunc());
    let id = conn.json()["id"].as_str().unwrap_or_default().to_owned();
    assert!(!id.is_empty(), "create connection returned no id: {}", conn.trunc());

    env.get(&format!("/api/providers/{id}/models")).await.assert_status(200);
    let chat = env
        .post("/v1/chat/completions", &chat_body(&format!("{provider}/m-1"), false))
        .await;
    chat.assert_status(200);
    assert_eq!(up.last().path, "/v1/chat/completions");
}

fn tools_prefs() -> Value {
    json!({"require_parameters": true})
}

fn tools_body(model: &str, prefs: Value) -> Value {
    json!({
        "model": model,
        "messages": [{"role": "user", "content": "Summarize the Go memory model."}],
        "tools": [{"type": "function", "function": {"name": "lookup", "parameters": {"type": "object"}}}],
        "stream": false,
        "provider": prefs,
    })
}

// go: internal/integration/provider_require_parameters_test.go::TestRequireParametersRemovesTheCombosUnsupportedMember
#[tokio::test]
async fn require_parameters_removes_the_combos_unsupported_member() {
    let env = Env::new();
    let supporting = env
        .upstream(|_| Reply::json(503, r#"{"error":{"message":"supporting member down","type":"server_error"}}"#))
        .await;
    let unsupporting = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-deepseek", "deepseek", "DeepSeek Account", &supporting, "sk-deepseek")
        .await;
    env.add_connection("conn-openai", "openai", "OpenAI Account", &unsupporting, "sk-openai")
        .await;
    env.add_combo("combo-1", "resilient", &["deepseek/deepseek-chat", "openai/text-embedding-3-large"]);

    let res = env
        .post("/v1/chat/completions", &tools_body("resilient", Value::Null))
        .await;
    assert_eq!(res.status, 200, "unsteered request must be served by the fallback member: {}", res.trunc());
    assert_eq!(unsupporting.count(), 1, "unsteered fallback member requests");

    let res = env
        .post("/v1/chat/completions", &tools_body("resilient", tools_prefs()))
        .await;
    assert_ne!(
        res.status, 200,
        "steered request was served: the unsupporting member was demoted, not removed: {}",
        res.trunc()
    );
    assert_eq!(
        unsupporting.count(),
        1,
        "the steer must remove the unsupporting member, not demote it"
    );
}

// go: internal/integration/provider_require_parameters_test.go::TestRequireParametersRejectsAnUnsupportedSingleModel
#[tokio::test]
async fn require_parameters_rejects_an_unsupported_single_model() {
    let env = Env::new();
    let up = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-openai", "openai", "OpenAI Account", &up, "sk-openai")
        .await;
    let res = env
        .post(
            "/v1/chat/completions",
            &tools_body("openai/text-embedding-3-large", tools_prefs()),
        )
        .await;
    assert_eq!(res.status, 400, "{}", res.trunc());
    let message = res.error_message();
    assert!(message.contains("tools"), "error message {message:?} does not name the parameter the model lacks");
    assert_eq!(up.count(), 0, "unsupported upstream must not be dialed");
}

// go: internal/integration/provider_require_parameters_test.go::TestRequireParametersAcceptsASupportingSingleModel
#[tokio::test]
async fn require_parameters_accepts_a_supporting_single_model() {
    let env = Env::new();
    let up = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-deepseek", "deepseek", "DeepSeek Account", &up, "sk-deepseek")
        .await;
    env.post(
        "/v1/chat/completions",
        &tools_body("deepseek/deepseek-chat", tools_prefs()),
    )
    .await
    .assert_status(200);
    assert_eq!(up.count(), 1);
    assert_eq!(up.last().model(), "deepseek-chat");
}

// go: internal/integration/provider_require_parameters_test.go::TestRequireParametersAbsentLeavesTheRequestAlone
#[tokio::test]
async fn require_parameters_absent_leaves_the_request_alone() {
    let env = Env::new();
    let up = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-groq", "groq", "Groq Account", &up, "sk-groq").await;
    let model = "groq/llama-3.3-70b-versatile";
    env.post("/v1/chat/completions", &tools_body(model, Value::Null))
        .await
        .assert_status(200);
    assert_eq!(up.count(), 1, "unsteered upstream requests");
    env.post(
        "/v1/chat/completions",
        &tools_body(model, json!({"require_parameters": false})),
    )
    .await
    .assert_status(200);
    assert_eq!(up.count(), 2, "an unarmed steer must not filter anything");
}

fn anthropic_tools_body(model: &str, prefs: Value) -> Value {
    let mut body = claude_messages_body(model, false);
    body["tools"] = json!([{
        "name": "lookup",
        "description": "Look up a doc",
        "input_schema": {"type": "object", "properties": {"q": {"type": "string"}}},
    }]);
    body["provider"] = prefs;
    body
}

// go: internal/integration/provider_require_parameters_test.go::TestRequireParametersCoversNativeAnthropicTools
#[tokio::test]
async fn require_parameters_covers_native_anthropic_tools() {
    let env = Env::new();
    let unsupporting = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-openai", "openai", "OpenAI Account", &unsupporting, "sk-openai")
        .await;
    let res = env
        .post(
            "/v1/messages",
            &anthropic_tools_body("openai/text-embedding-3-large", tools_prefs()),
        )
        .await;
    assert_eq!(res.status, 400, "{}", res.trunc());
    let message = res.error_message();
    assert!(message.contains("tools"), "error message {message:?} does not name the parameter the model lacks");
    assert_eq!(
        unsupporting.count(),
        0,
        "the steer did not filter on the Anthropic surface"
    );

    let supporting = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-deepseek", "deepseek", "DeepSeek Account", &supporting, "sk-deepseek")
        .await;
    env.post(
        "/v1/messages",
        &anthropic_tools_body("deepseek/deepseek-chat", tools_prefs()),
    )
    .await
    .assert_status(200);
    assert_eq!(supporting.count(), 1);
}
