//! Two signed-in clients and an owner over one database, through the production router: a client
//! sees and changes only what belongs to its own key (docs/BUSBAR_DASHBOARD_GAP.md 1.4 and 1.6).

#[path = "it/common.rs"]
mod common;

use axum::http::Method;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use common::{Env, Res, Upstream, chat_completion};
use hmac::{Hmac, Mac};
use busbar_db::{
    repo::{CreateApiKeyParams, KeyLimits, KeyRules},
    usage::UsageHistoryWrite,
};
use serde_json::{Value, json};
use sha2::Sha256;
use std::sync::atomic::{AtomicUsize, Ordering};

/// What client A must never read: anything that is client B's or the owner's.
const NOT_A: [&str; 10] = [
    "client-b", "beta.test", "conn-b", "conn-owner", "Owner Secret", "gpt-b-only", "gpt-owner-only",
    "sk-client-b", "sk-up-b", "Integration Suite",
];
const NODE: &str = "openai-compatible-test";

struct World {
    env: Env,
    up: Upstream,
    a: String,
    b: String,
    owner: String,
    key_a: String,
    key_b: String,
}

fn cookie(env: &Env, claims: Value) -> String {
    let part = |value: &Value| URL_SAFE_NO_PAD.encode(value.to_string());
    let mut full = json!({"authenticated": true, "exp": 4_000_000_000_u64});
    full.as_object_mut().unwrap().extend(claims.as_object().unwrap().clone());
    let input = format!("{}.{}", part(&json!({"alg": "HS256", "typ": "JWT"})), part(&full));
    let mut mac = Hmac::<Sha256>::new_from_slice(env.state.auth.jwt_secret.as_bytes()).unwrap();
    mac.update(input.as_bytes());
    format!("auth_token={input}.{}", URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes()))
}

fn add_key(env: &Env, id: &str, key: &str, email: Option<&str>) {
    env.repo
        .create_api_key(CreateApiKeyParams {
            id: id.into(),
            key: key.into(),
            name: Some(id.into()),
            machine_id: None,
            key_display: None,
            token_quota: 0,
            context_limit: 0,
        })
        .unwrap();
    if let Some(email) = email {
        let rules = KeyRules { client_email: Some(Some(email.into())), ..KeyRules::default() };
        env.repo.set_api_key_rules(id, &rules).unwrap();
    }
}

async fn world() -> World {
    let env = Env::with_config(|config| config.initial_password = Some("owner-password".into()));
    let up = env.upstream(|_| chat_completion()).await;
    static WORLDS: AtomicUsize = AtomicUsize::new(0);
    // The engine caches verified keys process-wide, by key: every world needs its own.
    let n = WORLDS.fetch_add(1, Ordering::Relaxed);
    let (key_a, key_b) = (format!("sk-client-a-{n}"), format!("sk-client-b-{n}"));
    add_key(&env, "client-a", &key_a, Some("a@acme.test"));
    add_key(&env, "client-b", &key_b, Some("b@beta.test"));
    env.add_node(NODE, "openai-compatible", "Test node", json!({"prefix": "tst", "apiType": "chat", "baseUrl": up.url}));
    let psd = |owner: Option<(&str, &str)>| {
        let mut psd = json!({"prefix": "tst", "apiType": "chat", "baseUrl": up.url, "nodeName": "Test node"});
        if let Some((id, email)) = owner {
            psd["ownerKeyId"] = json!(id);
            psd["ownerEmail"] = json!(email);
            psd["clientActive"] = json!(true);
            psd["proxyPoolId"] = json!("");
        }
        psd
    };
    for (id, name, key, owner) in [
        ("conn-a", "Client: a@acme.test - mine", "sk-up-a-secret-0001", Some(("client-a", "a@acme.test"))),
        ("conn-b", "Client: b@beta.test - theirs", "sk-up-b-secret-0002", Some(("client-b", "b@beta.test"))),
        ("conn-owner", "Owner Secret Account", "sk-up-owner-secret-0003", None),
    ] {
        env.add_connection_data(id, NODE, name, json!({"apiKey": key, "providerSpecificData": psd(owner)}));
    }
    let a = cookie(&env, json!({"role": "client", "apiKeyId": "client-a"}));
    let b = cookie(&env, json!({"role": "client", "apiKeyId": "client-b"}));
    let owner = cookie(&env, json!({"role": "master"}));
    World { env, up, a, b, owner, key_a, key_b }
}

impl World {
    async fn call(&self, method: Method, path: &str, cookie: &str, body: Option<Value>) -> Res {
        let mut request = self.env.req(method, path).no_auth().header("cookie", cookie);
        if let Some(body) = body {
            request = request.json(&body);
        }
        request.send().await
    }

    async fn get(&self, path: &str, cookie: &str) -> Res {
        self.call(Method::GET, path, cookie, None).await
    }

    /// A 200 answer of client A that names nothing of anyone else.
    async fn a_sees(&self, path: &str) -> Value {
        let res = self.get(path, &self.a).await;
        assert_eq!(res.status, 200, "{path}: {}", res.text());
        no_leak(path, &res);
        res.json()
    }

    async fn chat(&self, key: &str, model: &str) -> Res {
        self.env
            .req(Method::POST, "/v1/chat/completions")
            .api_key(key)
            .json(&json!({"model": model, "messages": [{"role": "user", "content": "hi"}]}))
            .send()
            .await
    }

    fn row(&self, id: &str) -> (i64, Value) {
        let row = self.env.repo.get_provider_connection_by_id(id).unwrap().expect("connection");
        (row.is_active, serde_json::from_str(&row.data).unwrap())
    }
}

fn no_leak(path: &str, res: &Res) {
    let text = res.text();
    for needle in NOT_A {
        assert!(!text.contains(needle), "{path} shows {needle}: {text}");
    }
}

#[tokio::test]
async fn connections_listed_are_only_the_clients_own() {
    let w = world().await;
    let list = w.a_sees("/api/connections").await;
    assert_eq!(list.as_array().unwrap().len(), 1, "{list}");
    assert_eq!(list[0]["id"], "conn-a");
    assert!(!list.to_string().contains("sk-up-a-secret-0001"), "secret shown: {list}");
    assert!(list[0]["providerSpecificData"].get("proxyPoolId").is_none());

    let root = w.a_sees("/api/providers").await;
    assert_eq!(root["isClientSession"], true);
    assert_eq!(root["connections"].as_array().unwrap().len(), 1);
    for query in ["", "?page=1&pageSize=1", "?page=9&pageSize=1", "?accountStatus=inactive", "?provider=all"] {
        let page = w.a_sees(&format!("/api/providers/client{query}")).await;
        assert!(page["pagination"]["total"].as_i64().unwrap() <= 1, "{query}: {page}");
        assert!(page["totals"]["eligibleConnections"].as_i64().unwrap() <= 1, "{query}: {page}");
    }
    w.env.repo.set_api_key_rules("client-a", &KeyRules { access: Some(Some(vec!["tst/*".into()])), ..KeyRules::default() }).unwrap();
    assert!(!w.a_sees("/api/providers").await.to_string().contains("tst/*"), "the granted models are listed");

    // The owner sees every connection and whose it is.
    let all = w.get("/api/connections", &w.owner).await.json();
    assert_eq!(all.as_array().unwrap().len(), 3);
    let owner_of = |id: &str| all.as_array().unwrap().iter().find(|c| c["id"] == id).unwrap()["owner"].clone();
    assert_eq!(owner_of("conn-b"), json!({"keyId": "client-b", "email": "b@beta.test"}));
    assert_eq!(owner_of("conn-owner"), Value::Null);
}

#[tokio::test]
async fn a_connection_of_anyone_else_is_not_found() {
    let w = world().await;
    for id in ["conn-b", "conn-owner", "nope"] {
        let before = (id != "nope").then(|| w.row(id));
        for prefix in ["providers", "connections"] {
            for (method, suffix, body) in [
                (Method::GET, "", None),
                (Method::PUT, "", Some(json!({"name": "stolen", "isActive": false, "apiKey": "sk-evil"}))),
                (Method::DELETE, "", None),
                (Method::POST, "/test", Some(json!({}))),
            ] {
                let path = format!("/api/{prefix}/{id}{suffix}");
                let res = w.call(method.clone(), &path, &w.a, body).await;
                assert_eq!(res.status, 404, "{method} {path}: {}", res.text());
                assert_eq!(res.json(), json!({"error": "Connection not found"}));
            }
        }
        if let Some(before) = before {
            assert_eq!(w.row(id), before, "{id} changed");
        }
    }
    assert_eq!(w.up.requests().len(), 0, "a probe ran on a connection the client does not own");
}

#[tokio::test]
async fn a_client_changes_and_tests_its_own_connection_within_limits() {
    let w = world().await;
    let res = w.call(Method::PUT, "/api/providers/conn-a", &w.a, Some(json!({
        "name": "renamed", "isActive": false,
        "providerSpecificData": {"ownerKeyId": "client-b", "baseUrl": "http://10.0.0.1", "region": "eu-1"},
    }))).await;
    assert_eq!(res.status, 200, "{}", res.text());
    assert_eq!(res.json()["isActive"], false);
    let (active, data) = w.row("conn-a");
    assert_eq!(active, 1, "a client update changed isActive");
    let psd = &data["providerSpecificData"];
    assert_eq!(psd["clientActive"], false);
    assert_eq!(psd["ownerKeyId"], "client-a");
    assert_eq!(psd["baseUrl"], w.up.url.as_str());
    assert_eq!(psd["region"], "eu-1");
    assert_eq!(w.a_sees("/api/connections/conn-a").await["connection"]["isActive"], 0);

    let evil = w.env.upstream(|_| chat_completion()).await;
    let tested = w.call(Method::POST, "/api/providers/conn-a/test", &w.a, Some(json!({"providerSpecificData": {"baseUrl": evil.url}}))).await;
    assert_eq!(tested.status, 200, "{}", tested.text());
    assert_eq!(evil.requests().len(), 0, "the probe followed a URL from the body");
    assert_eq!(w.up.requests().len(), 1);

    assert_eq!(w.call(Method::DELETE, "/api/providers/conn-a", &w.a, None).await.status, 200);
    assert_eq!(w.get("/api/connections", &w.owner).await.json().as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn a_client_creates_only_its_own_inactive_connection() {
    let w = world().await;
    // The owner already has this key and this name: neither may be told apart from a free one.
    w.env.add_connection_data("conn-owner-openai", "openai", "Owner Secret openai", json!({"apiKey": "sk-shared"}));
    let body = json!({
        "id": "conn-owner-openai", "provider": "openai", "apiKey": "sk-shared", "name": "Owner Secret openai",
        "isActive": true, "data": {"baseUrl": "http://10.0.0.1"}, "proxyPoolId": "p",
        "providerSpecificData": {"ownerKeyId": "client-b", "profile": "default", "connectionProxyUrl": "http://10.0.0.2"},
    });
    let res = w.call(Method::POST, "/api/providers", &w.a, Some(body.clone())).await;
    assert_eq!(res.status, 200, "{}", res.text());
    let id = res.json()["id"].as_str().unwrap().to_owned();
    assert_ne!(id, "conn-owner-openai");
    let (active, data) = w.row(&id);
    assert_eq!(active, 0);
    assert_eq!(data["providerSpecificData"], json!({"ownerKeyId": "client-a", "ownerEmail": "a@acme.test", "clientActive": true}));
    assert!(data.get("baseUrl").is_none() && data.get("proxyPoolId").is_none());
    assert_eq!(w.row("conn-owner-openai").1["apiKey"], "sk-shared");
    let name = w.env.repo.get_provider_connection_by_id(&id).unwrap().unwrap().name.unwrap();
    assert_eq!(name, "Client: a@acme.test - Owner Secret openai");
    let again = w.call(Method::POST, "/api/connections", &w.a, Some(body)).await;
    assert_eq!(again.status, 409, "{}", again.text());
    assert_eq!(again.json()["existingId"], id.as_str());

    for (refused, want) in [
        (json!({"provider": NODE, "apiKey": "k"}), "Invalid provider"),
        (json!({"provider": "ollama-local", "apiKey": "k"}), "Invalid provider"),
        (json!({"provider": "openai"}), "API Key is required"),
        (json!({"provider": "azure", "apiKey": "k", "providerSpecificData": {"azureEndpoint": "http://127.0.0.1"}}), "Invalid azureEndpoint"),
    ] {
        for path in ["/api/providers", "/api/providers/validate"] {
            if want.ends_with("required") && path.ends_with("validate") {
                continue;
            }
            let res = w.call(Method::POST, path, &w.a, Some(refused.clone())).await;
            assert_eq!(res.status, 400, "{path} {refused}: {}", res.text());
            no_leak(path, &res);
        }
    }
    let catalog = w.get("/api/providers/catalog", &w.a).await;
    assert_eq!(catalog.status, 200);
}

/// Ledger and request-detail rows of the three callers, plus the rows Busbar wrote for A and B.
fn seed_usage(w: &World) {
    let env = &w.env;
    for (key_id, api_key, conn, model, tokens) in [
        ("client-a", "sk-u***0001", "conn-a", "gpt-a-only", 10),
        ("", w.key_a.as_str(), "conn-a", "gpt-a-legacy", 20),
        ("client-b", "sk-u***0002", "conn-b", "gpt-b-only", 1000),
        ("", w.key_b.as_str(), "conn-b", "gpt-b-only", 2000),
        ("integration-key", "sk-u***0003", "conn-owner", "gpt-owner-only", 5000),
    ] {
        env.repo
            .insert_usage_history(&UsageHistoryWrite {
                provider: "openai".into(),
                model: model.into(),
                connection_id: conn.into(),
                api_key: api_key.into(),
                api_key_id: key_id.into(),
                endpoint: "/v1/chat/completions".into(),
                prompt_tokens: tokens,
                completion_tokens: 1,
                cost: tokens as f64 / 1000.0,
                status: "success".into(),
                tokens: "{}".into(),
                meta: "{}".into(),
                ..UsageHistoryWrite::default()
            })
            .unwrap();
    }
    for (id, conn, model, status) in [
        ("detail-a", "conn-a", "gpt-a-only", "success"),
        ("detail-a-err", "conn-a", "gpt-a-only", "error"),
        ("detail-b", "conn-b", "gpt-b-only", "error"),
        ("detail-owner", "conn-owner", "gpt-owner-only", "error"),
    ] {
        env.repo
            .insert_request_detail(id, "openai", model, conn, status, r#"{"request":{"messages":["private"]}}"#)
            .unwrap();
    }
}

#[tokio::test]
async fn usage_figures_count_only_the_clients_own_rows() {
    let w = world().await;
    seed_usage(&w);
    for period in ["today", "24h", "7d", "30d", "60d", "all"] {
        let stats = w.a_sees(&format!("/api/usage/stats?period={period}")).await;
        assert_eq!(stats["totalPromptTokens"], 30, "{period}: {stats}");
        assert_eq!(stats["totalRequests"], 3, "{period}: two served, one failed: {stats}");
        assert_eq!(stats["recentRequests"], json!([]), "{stats}");
        assert_eq!(stats["activeRequests"], json!([]), "{stats}");
        assert_eq!(stats["isClientSession"], true);
        let chart = w.a_sees(&format!("/api/usage/chart?period={period}")).await;
        let tokens: i64 = chart.as_array().unwrap().iter().map(|b| b["tokens"].as_i64().unwrap()).sum();
        assert_eq!(tokens, 32, "{period}: {chart}");
    }
    assert_eq!(w.a_sees("/api/usage/history").await["totalPromptTokens"], 30);
    let providers = w.a_sees("/api/usage/providers").await;
    assert_eq!(providers["providers"].as_array().unwrap().len(), 1);
    assert_eq!(providers["mostKeysProvider"]["activeKeys"], 1);

    for (query, rows) in [("", 2), ("?limit=1", 1), ("?limit=1&offset=1", 1), ("?offset=2", 0), ("?period=all", 2)] {
        let page = w.a_sees(&format!("/api/usage/request-details{query}")).await;
        assert_eq!(page["total"], 2, "{query}: {page}");
        assert_eq!(page["details"].as_array().unwrap().len(), rows, "{query}: {page}");
        assert!(!page.to_string().contains("private"), "a body is shown: {page}");
    }
    for id in ["detail-a", "detail-b"] {
        let res = w.get(&format!("/api/usage/request-details/{id}"), &w.a).await;
        assert_eq!(res.status, 403, "{}", res.text());
    }
    for path in ["/api/usage/stream", "/api/usage/export", "/api/usage/errors", "/api/usage/logs", "/api/usage/request-logs", "/api/usage/request-log", "/api/usage/request-timeline", "/api/usage/activity", "/api/usage/proxy-logs", "/api/usage/dashboard", "/api/usage/api-keys"] {
        assert_eq!(w.get(path, &w.a).await.status, 403, "{path}");
    }
    // The owner still reads everything.
    let all = w.get("/api/usage/stats?period=all", &w.owner).await.json();
    assert!(all.to_string().contains("gpt-b-only"), "{all}");
    assert_eq!(w.get("/api/usage/request-details", &w.owner).await.json()["total"], 4);
}

#[tokio::test]
async fn quota_and_reset_credits_need_an_owned_connection() {
    let w = world().await;
    for id in ["conn-b", "conn-owner"] {
        for (method, suffix) in [
            (Method::GET, ""),
            (Method::GET, "/reset-credits"),
            (Method::POST, "/reset-credits/consume"),
            (Method::GET, "/claude-reset-credits"),
            (Method::POST, "/claude-reset-credits/consume"),
        ] {
            let path = format!("/api/usage/{id}{suffix}");
            let res = w.call(method, &path, &w.a, None).await;
            assert_eq!(res.status, 404, "{path}: {}", res.text());
        }
    }
    let own = w.get("/api/usage/conn-a", &w.a).await;
    assert_eq!(own.status, 200, "{}", own.text());
    // The row switch is the operator's: an unapproved client connection still reads its quota.
    let data = w.row("conn-a").1.as_object().unwrap().clone();
    w.env.repo.update_provider_connection("conn-a", "x", Some(1), false, &data).unwrap();
    assert_eq!(w.get("/api/usage/conn-a", &w.a).await.status, 200);
}

#[tokio::test]
async fn an_engine_request_is_counted_for_the_key_that_made_it() {
    let w = world().await;
    let res = w.chat(&w.key_a, "tst/m1").await;
    assert_eq!(res.status, 200, "{}", res.text());
    w.env.flush_usage().await;
    assert_eq!(w.a_sees("/api/usage/stats?period=today").await["totalRequests"], 1);
    assert_eq!(w.get("/api/usage/stats?period=today", &w.b).await.json()["totalRequests"], 0);
}

#[tokio::test]
async fn a_client_reads_and_writes_only_its_own_token_saver_settings() {
    let w = world().await;
    let limits = KeyLimits::normalize(&json!({"maxRequestsPerMinute": 99}));
    w.env.repo.set_api_key_rules("client-a", &KeyRules { limits: Some(limits), ..KeyRules::default() }).unwrap();
    w.env.patch_settings(json!({"headroomUrl": "http://owner.internal:8787", "rtkEnabled": true}));
    let before = w.env.repo.get_settings_raw().unwrap();

    let res = w.call(Method::PATCH, "/api/settings", &w.a, Some(json!({
        "cavemanEnabled": true, "cavemanLevel": "ultra",
        "_limits": {"maxRequestsPerMinute": 100000}, "headroomUrl": "http://10.0.0.1", "requireLogin": false,
    }))).await;
    assert_eq!(res.status, 200, "{}", res.text());
    let mine = w.a_sees("/api/settings").await;
    assert_eq!(mine["cavemanLevel"], "ultra");
    assert_eq!(mine["rtkEnabled"], true);
    for hidden in ["headroomUrl", "password", "requireLogin", "_limits"] {
        assert!(mine.get(hidden).is_none(), "{hidden}: {mine}");
    }
    let key = w.env.repo.get_api_key_by_id("client-a").unwrap().unwrap();
    assert_eq!(key.busbar_limits().max_requests_per_minute, Some(99));
    assert_eq!(w.env.repo.get_settings_raw().unwrap(), before, "global settings changed");
    assert_eq!(w.get("/api/settings", &w.b).await.json()["cavemanEnabled"], false);
    let bad = w.call(Method::PATCH, "/api/settings", &w.a, Some(json!({"cavemanEnabled": "yes"}))).await;
    assert_eq!(bad.status, 400);
    assert_eq!(w.call(Method::PUT, "/api/settings", &w.a, Some(json!({}))).await.status, 403);

    // The engine applies them to A's requests and to nobody else's.
    for (key, system) in [(&w.key_a, true), (&w.key_b, false), (&w.key_a, true)] {
        assert_eq!(w.chat(key, "tst/m1").await.status, 200);
        let sent = w.up.last().json();
        assert_eq!(sent["messages"][0]["role"] == "system", system, "{key}: {sent}");
    }
}

#[tokio::test]
async fn disabled_models_are_each_clients_own_and_the_engine_keeps_them() {
    let w = world().await;
    add_key(&w.env, "plain", "sk-plain", None);
    let hide = |provider: &str| format!("/api/models/disabled/{provider}");
    assert_eq!(w.call(Method::PUT, &hide("tst"), &w.owner, Some(json!(["owner-hidden"]))).await.status, 200);
    assert_eq!(w.call(Method::PUT, &hide("tst"), &w.a, Some(json!(["m1"]))).await.status, 200);
    assert_eq!(w.call(Method::POST, "/api/models/disabled", &w.a, Some(json!({"providerAlias": "tst", "ids": ["m2"]}))).await.status, 200);
    assert_eq!(w.a_sees("/api/models/disabled").await, json!({"tst": ["m1", "m2"]}));
    assert_eq!(w.get("/api/models/disabled", &w.b).await.json(), json!({}));
    assert_eq!(w.get("/api/models/disabled", &w.owner).await.json(), json!({"tst": ["owner-hidden"]}));

    assert_eq!(w.chat(&w.key_a, "tst/m1").await.status, 409);
    assert_eq!(w.chat(&w.key_b, "tst/m1").await.status, 200);
    assert_eq!(w.call(Method::DELETE, "/api/models/disabled?providerAlias=tst&id=m1", &w.a, None).await.status, 200);
    assert_eq!(w.chat(&w.key_a, "tst/m1").await.status, 200);
    assert_eq!(w.chat(&w.key_a, "tst/m2").await.status, 409);

    // A key without a client account keeps the switches its session set, and only those.
    let plain = cookie(&w.env, json!({"role": "client", "apiKeyId": "plain"}));
    assert_eq!(w.chat("sk-plain", "tst/m1").await.status, 200);
    assert_eq!(w.call(Method::PUT, &hide("tst"), &plain, Some(json!(["m1"]))).await.status, 200);
    assert_eq!(w.chat("sk-plain", "tst/m1").await.status, 409);
    assert_eq!(w.chat(&w.env.api_key, "tst/m1").await.status, 200);
}

#[tokio::test]
async fn a_client_playground_runs_on_the_clients_key_and_its_limits() {
    let w = world().await;
    let turn = |model: &str, key_id: Option<&str>| {
        let mut body = json!({"model": model, "messages": [{"role": "user", "content": "hi"}]});
        if let Some(id) = key_id {
            body["keyId"] = json!(id);
        }
        Some(body)
    };
    for other in ["client-b", "integration-key", "nope"] {
        let res = w.call(Method::POST, "/api/playground/chat", &w.a, turn("tst/m1", Some(other))).await;
        assert_eq!(res.status, 403, "{other}: {}", res.text());
        no_leak("playground", &res);
    }
    assert_eq!(w.up.requests().len(), 0);
    for key_id in [None, Some("client-a")] {
        let res = w.call(Method::POST, "/api/playground/chat", &w.a, turn("tst/m1", key_id)).await;
        assert_eq!(res.status, 200, "{}", res.text());
        assert_eq!(w.up.last().headers["authorization"], "Bearer sk-up-a-secret-0001");
    }

    let rules = KeyRules {
        access: Some(Some(vec!["tst/m1".into()])),
        limits: Some(KeyLimits::normalize(&json!({"maxRequestsPerMinute": 2}))),
        ..KeyRules::default()
    };
    w.env.repo.set_api_key_rules("client-a", &rules).unwrap();
    let res = w.call(Method::POST, "/api/playground/chat", &w.a, turn("tst/m2", None)).await;
    assert_eq!(res.status, 403, "model restriction: {}", res.text());
    let mut limited = 0;
    for _ in 0..4 {
        let res = w.call(Method::POST, "/api/playground/chat", &w.a, turn("tst/m1", None)).await;
        limited += i32::from(res.status == 429);
    }
    assert!(limited >= 2, "the rate limit of the key was not applied: {limited}");
}

#[tokio::test]
async fn a_granted_model_works_and_shows_only_under_usage() {
    let w = world().await;
    w.env.keep_request_details();
    let up = w.env.upstream(|_| chat_completion()).await;
    let node = "openai-compatible-granted";
    w.env.add_node(node, "openai-compatible", "Owner Secret node", json!({"prefix": "personal", "apiType": "chat", "baseUrl": up.url}));
    w.env.add_connection_data(
        "conn-owner-personal",
        node,
        "Owner Secret personal",
        json!({"apiKey": "sk-owner-personal", "providerSpecificData": {"prefix": "personal", "apiType": "chat", "baseUrl": up.url}}),
    );
    // A client that was given nothing reaches none of it.
    assert_ne!(w.chat(&w.key_b, "personal/gpt-6-luna").await.status, 200);
    let access = Some(Some(vec!["personal/gpt-6-luna".into(), "tst/m1".into()]));
    w.env.repo.set_api_key_rules("client-a", &KeyRules { access, ..KeyRules::default() }).unwrap();
    busbar_auth::invalidate_api_key("client-a");

    let granted = w.chat(&w.key_a, "personal/gpt-6-luna").await;
    assert_eq!(granted.status, 200, "{}", granted.text());
    assert_eq!(up.last().header("authorization"), "Bearer sk-owner-personal");
    assert_eq!(granted.header("x-busbar-provider"), "personal", "the node id is in the reply");
    assert_eq!(w.chat(&w.key_a, "personal/other").await.status, 403);
    assert_eq!(up.count(), 1);
    // Its own account goes before the owner's of the same provider, and the list holds there too.
    assert_eq!(w.chat(&w.key_a, "tst/m2").await.status, 403);
    let own = w.chat(&w.key_a, "tst/m1").await;
    assert_eq!(own.status, 200, "{}", own.text());
    assert_eq!(w.up.last().header("authorization"), "Bearer sk-up-a-secret-0001");
    w.env.flush_usage().await;

    let secrets = [node, up.url.as_str(), "sk-owner", "Owner Secret", "conn-owner"];
    for path in ["/api/providers", "/api/providers/client", "/api/connections", "/api/usage/providers"] {
        let text = w.a_sees(path).await.to_string();
        assert!(!text.contains("personal"), "{path}: {text}");
        assert!(secrets.iter().all(|secret| !text.contains(secret)), "{path}: {text}");
    }
    let stats = w.a_sees("/api/usage/stats?period=today").await;
    assert_eq!(stats["totalRequests"], 2, "{stats}");
    let details = w.a_sees("/api/usage/request-details").await;
    assert_eq!(details["total"], 2, "{details}");
    for shown in [stats.to_string(), details.to_string()] {
        assert!(shown.contains("gpt-6-luna"), "{shown}");
        assert!(secrets.iter().all(|secret| !shown.contains(secret)), "{shown}");
    }
    let all = w.get("/api/usage/stats?period=today", &w.owner).await.json();
    assert!(all.to_string().contains("gpt-6-luna"), "the owner sees the use: {all}");
    // A refusal names a custom node by its prefix.
    let video = w.env.req(Method::POST, "/v1/videos/generations").api_key(&w.key_a).json(&json!({"model": "personal/gpt-6-luna", "prompt": "a cat"})).send().await;
    let live = w.env.req(Method::GET, "/v1/audio/speech/stream?model=personal/gpt-6-luna").api_key(&w.key_a).send().await;
    for res in [video, live] {
        let text = res.text();
        assert!(text.contains("personal") && !text.contains(node), "{text}");
    }
}

#[tokio::test]
async fn the_owner_uses_a_clients_connection_only_after_switching_it_on() {
    let w = world().await;
    w.env.repo.delete_provider_connection("conn-owner").unwrap();
    for id in ["conn-a", "conn-b"] {
        let res = w.call(Method::PUT, &format!("/api/connections/{id}"), &w.owner, Some(json!({"isActive": false}))).await;
        assert_eq!(res.status, 200, "{}", res.text());
    }
    let ask = async || {
        w.env.post("/v1/chat/completions", &json!({"model": "tst/m1", "messages": [{"role": "user", "content": "hi"}]})).await
    };
    assert_ne!(ask().await.status, 200);
    assert_eq!(w.up.count(), 0);
    let res = w.call(Method::PUT, "/api/connections/conn-b", &w.owner, Some(json!({"isActive": true}))).await;
    assert_eq!(res.status, 200, "{}", res.text());
    let served = ask().await;
    assert_eq!(served.status, 200, "{}", served.text());
    assert_eq!(w.up.last().header("authorization"), "Bearer sk-up-b-secret-0002");
    // The owner's switch says nothing about the client's own use.
    assert_eq!(w.chat(&w.key_a, "tst/m1").await.status, 200);
    assert_eq!(w.up.last().header("authorization"), "Bearer sk-up-a-secret-0001");
}
