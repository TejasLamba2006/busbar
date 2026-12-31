//! API keys written by Busbar keep their rules. The database comes from
//! `scripts/busbar_key_fixture.mjs`: keys, combos, aliases, the operator's connections and the
//! connections client accounts own, all written by Busbar's own code.

#[path = "it/common.rs"]
mod common;

use axum::http::Method;
use common::{Env, Reply, Upstream, chat_body, chat_completion};
use busbar_db::SqlExt;
use serde_json::json;

const CHAT: &str = "/v1/chat/completions";

fn key_of(env: &Env, name: &str) -> String {
    env.repo
        .db()
        .with(|conn| {
            conn.query_row("SELECT key FROM apiKeys WHERE name=?", [name], |row| {
                row.get(0)
            })
            .db()
        })
        .expect("fixture key")
}

fn connection_id(env: &Env, name: &str) -> String {
    env.repo
        .db()
        .with(|conn| {
            conn.query_row(
                "SELECT id FROM providerConnections WHERE name=?",
                [name],
                |row| row.get(0),
            )
            .db()
        })
        .expect("fixture connection")
}

fn point_at(env: &Env, name: &str, upstream: &Upstream) {
    let url = format!("{}/chat/completions", upstream.url);
    env.repo
        .db()
        .with(|conn| {
            conn.execute(
                "UPDATE providerConnections SET data=json_set(data,'$.providerSpecificData.baseUrl',?) WHERE name=?",
                [url.as_str(), name],
            )
            .db()
        })
        .expect("point the connection at the fake upstream");
}

/// The fixture database with every connection pointed at one of three fake upstreams: the
/// operator's, the `client` account's, and another client's.
struct World {
    env: Env,
    operator: Upstream,
    client: Upstream,
    other: Upstream,
}

async fn fixture(
    operator: impl Fn() -> Reply + Send + Sync + 'static,
    client: impl Fn() -> Reply + Send + Sync + 'static,
) -> World {
    let env = Env::with_config(|config| {
        let dir = config.data_dir.join("db");
        std::fs::create_dir_all(&dir).unwrap();
        rusqlite::Connection::open(dir.join("data.sqlite"))
            .unwrap()
            .execute_batch(include_str!("fixtures/busbar_keys.sql"))
            .unwrap();
    });
    let operator = env.upstream(move |_| operator()).await;
    let client = env.upstream(move |_| client()).await;
    let other = env.upstream(|_| chat_completion()).await;
    for name in ["op-deepseek", "op-openai"] {
        point_at(&env, name, &operator);
    }
    for name in ["client-deepseek", "client-off-deepseek", "client-listed-deepseek"] {
        point_at(&env, name, &client);
    }
    point_at(&env, "other-deepseek", &other);
    World {
        env,
        operator,
        client,
        other,
    }
}

async fn healthy() -> World {
    fixture(chat_completion, chat_completion).await
}

fn boom() -> Reply {
    Reply::json(500, r#"{"error":{"message":"boom","type":"server_error"}}"#)
}

async fn call(world: &World, key: &str, model: &str) -> (u16, String) {
    call_via(world, key, model, &[]).await
}

async fn call_via(world: &World, key: &str, model: &str, headers: &[(&str, &str)]) -> (u16, String) {
    let mut request = world
        .env
        .req(Method::POST, CHAT)
        .api_key(&key_of(&world.env, key))
        .json(&chat_body(model, false));
    for (name, value) in headers {
        request = request.header(name, value);
    }
    let res = request.send().await;
    let code = res.json()["error"]["code"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    (res.status, code)
}

async fn listed(world: &World, key: &str) -> Vec<String> {
    let res = world
        .env
        .req(Method::GET, "/v1/models")
        .api_key(&key_of(&world.env, key))
        .send()
        .await;
    assert_eq!(res.status, 200, "{}", res.text());
    res.json()["data"]
        .as_array()
        .expect("model list")
        .iter()
        .map(|model| model["id"].as_str().unwrap_or_default().to_owned())
        .collect()
}

#[tokio::test]
async fn keys_from_a_busbar_database_keep_their_rules() {
    let world = healthy().await;
    for (name, path, status, code) in [
        ("plain", CHAT, 200, ""),
        ("endpoints", CHAT, 200, ""),
        ("endpoints", "/v1/messages", 403, "endpoint_not_allowed"),
        ("endpoints", "/v1/v1/messages", 403, "endpoint_not_allowed"),
        ("models", CHAT, 200, ""),
        ("client", CHAT, 200, ""),
        ("budget-zero", CHAT, 403, "key_rule_refused"),
        ("budget-left", CHAT, 200, ""),
        ("rpm", CHAT, 200, ""),
        ("rpm", CHAT, 200, ""),
        ("rpm", CHAT, 429, "rate_limit_exceeded"),
        // Busbar answers 429 here; 402 is the server's own answer to a spent budget.
        ("budget-spent", CHAT, 402, "payment_required"),
    ] {
        let key = key_of(&world.env, name);
        let res = world
            .env
            .req(Method::POST, path)
            .api_key(&key)
            .json(&chat_body("deepseek/deepseek-chat", false))
            .send()
            .await;
        let got = (
            res.status,
            res.json()["error"]["code"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        );
        assert_eq!(got, (status, code.to_owned()), "{name} on {path}");
    }
    assert_eq!(
        world.operator.count(),
        6,
        "a refused key reaches no provider"
    );
    assert_eq!(world.client.count(), 1, "the client account has its own");
    assert_eq!(world.other.count(), 0);
}

#[tokio::test]
async fn the_model_list_matches_what_a_request_resolves_to() {
    let world = healthy().await;
    let mut refused = 0;
    for (key, model, status) in [
        // Another spelling of the listed model is the same target.
        ("models", "deepseek/deepseek-chat", 200),
        ("models", "fast", 200),
        ("models", "deepseek/DeepSeek-Chat", 200),
        ("models", "deepseek/deepseek-reasoner", 403),
        // An alias that points at a forbidden model is that model.
        ("models", "slow", 403),
        // A combo is allowed by its own name only, and then grants its members.
        ("models", "Mix", 403),
        ("access-mix", "Mix", 200),
        ("access-mix", "deepseek/deepseek-chat", 403),
        ("access-mix", "fast", 403),
        // The combo lookup is exact: another case does not name the combo, it names a model.
        ("access-mix", "MIX", 403),
        ("access-mix", "mix", 403),
        ("access-case", "gpt-4o", 200),
        ("access-case", "GPT-4O", 403),
        ("access-empty", "deepseek/deepseek-chat", 403),
        ("access-empty", "Mix", 403),
        ("access-empty", "fast", 403),
    ] {
        let got = call(&world, key, model).await;
        assert_eq!(got.0, status, "{key} asking for {model}");
        refused += usize::from(status == 403);
    }
    assert_eq!(
        world.operator.count(),
        16 - refused,
        "a refused request reaches no provider"
    );

    assert_eq!(listed(&world, "access-mix").await, ["Mix"]);
    assert!(listed(&world, "access-empty").await.is_empty());
    let models = listed(&world, "models").await;
    // The list publishes the provider under its short alias; it is the same target.
    assert_eq!(models, ["ds/deepseek-chat"]);
    for hidden in ["ds/deepseek-reasoner", "Mix", "gpt-4o"] {
        assert!(!models.contains(&hidden.to_owned()), "{hidden} in {models:?}");
    }
    assert!(listed(&world, "plain").await.contains(&"Mix".to_owned()));
}

#[tokio::test]
async fn the_access_list_holds_on_every_endpoint_that_names_a_model() {
    let world = healthy().await;
    let key = key_of(&world.env, "access-empty");
    for (path, body) in [
        ("/v1/embeddings", json!({"model": "deepseek/deepseek-chat", "input": "x"})),
        ("/v1/images/generations", json!({"model": "deepseek/deepseek-chat", "prompt": "x"})),
        ("/v1/audio/speech", json!({"model": "deepseek/deepseek-chat", "input": "x"})),
        ("/v1/rerank", json!({"model": "deepseek/deepseek-chat", "query": "x", "documents": ["y"]})),
        ("/v1/search", json!({"model": "deepseek", "query": "x"})),
        ("/v1/web/fetch", json!({"model": "deepseek", "url": "https://example.com"})),
    ] {
        let res = world
            .env
            .req(Method::POST, path)
            .api_key(&key)
            .json(&body)
            .send()
            .await;
        assert_eq!(res.status, 403, "{path}: {}", res.text());
    }
    // A narrow list closes the other endpoints for a model it does not name.
    let narrow = key_of(&world.env, "models");
    let res = world
        .env
        .req(Method::POST, "/v1/embeddings")
        .api_key(&narrow)
        .json(&json!({"model": "deepseek/deepseek-reasoner", "input": "x"}))
        .send()
        .await;
    assert_eq!(res.status, 403, "{}", res.text());
    assert_eq!(world.operator.count(), 0, "a refused request reaches no provider");
}

#[tokio::test]
async fn a_client_key_uses_its_own_connections_and_no_one_elses() {
    let world = healthy().await;
    assert_eq!(call(&world, "client", "deepseek/deepseek-chat").await.0, 200);
    assert_eq!(
        (world.client.count(), world.operator.count(), world.other.count()),
        (1, 0, 0),
        "the client's turn goes to the client's account"
    );
    assert_eq!(call(&world, "plain", "deepseek/deepseek-chat").await.0, 200);
    assert_eq!(
        (world.client.count(), world.operator.count(), world.other.count()),
        (1, 1, 0),
        "the operator's key never reaches a client's account"
    );
    assert_eq!(call(&world, "client-other", "deepseek/deepseek-chat").await.0, 200);
    assert_eq!(
        (world.client.count(), world.operator.count(), world.other.count()),
        (1, 1, 1)
    );

    // The operator has an OpenAI account, the client has none: the client gets no answer.
    let (status, _) = call(&world, "client", "openai/gpt-4o").await;
    assert_ne!(status, 200);
    // A client who switched its own connection off has none left.
    let (status, _) = call(&world, "client-off", "deepseek/deepseek-chat").await;
    assert_ne!(status, 200);
    assert_eq!(
        (world.client.count(), world.operator.count(), world.other.count()),
        (1, 1, 1),
        "no refused turn fell back to anyone's account"
    );

    // A pinned connection header cannot cross over either way.
    let operator_pin = connection_id(&world.env, "op-deepseek");
    let client_pin = connection_id(&world.env, "client-deepseek");
    let pinned = call_via(&world, "client", "deepseek/deepseek-chat", &[("x-connection-id", &operator_pin)]).await;
    assert_eq!(pinned.0, 200);
    assert_eq!((world.client.count(), world.operator.count()), (2, 1));
    let pinned = call_via(&world, "plain", "deepseek/deepseek-chat", &[("x-connection-id", &client_pin)]).await;
    assert_eq!(pinned.0, 200);
    assert_eq!((world.client.count(), world.operator.count()), (2, 2));
}

#[tokio::test]
async fn a_client_sees_its_own_models_and_its_own_disabled_ones() {
    let world = healthy().await;
    let client = listed(&world, "client").await;
    assert!(client.iter().any(|id| id.starts_with("ds/")), "{client:?}");
    assert!(
        !client.iter().any(|id| id.starts_with("openai/")),
        "the operator's OpenAI account is not the client's: {client:?}"
    );
    assert!(
        !client.contains(&"ds/deepseek-reasoner".to_owned()),
        "the client disabled it: {client:?}"
    );
    let operator = listed(&world, "plain").await;
    assert!(operator.iter().any(|id| id.starts_with("openai/")), "{operator:?}");
    assert!(operator.contains(&"ds/deepseek-reasoner".to_owned()));
    assert!(
        !listed(&world, "client-off").await.iter().any(|id| id.starts_with("ds/")),
        "a switched-off account lists nothing"
    );

    let (status, code) = call(&world, "client", "deepseek/deepseek-reasoner").await;
    assert_eq!((status, code.as_str()), (409, "model_disabled"));
    assert_eq!(call(&world, "plain", "deepseek/deepseek-reasoner").await.0, 200);
    // The client's own list and its own account apply together.
    assert_eq!(call(&world, "client-listed", "deepseek/deepseek-chat").await.0, 200);
    assert_eq!(call(&world, "client-listed", "deepseek/deepseek-reasoner").await.0, 403);
    assert_eq!((world.client.count(), world.operator.count()), (1, 1));
}

#[tokio::test]
async fn a_failed_first_attempt_never_falls_back_to_another_account() {
    // The client's account is down: its turns fail, and the operator's account stays untouched.
    let world = fixture(chat_completion, boom).await;
    for model in ["deepseek/deepseek-chat", "Mix"] {
        let (status, _) = call(&world, "client", model).await;
        assert_ne!(status, 200, "{model}");
    }
    assert!(world.client.count() >= 1);
    assert_eq!(world.operator.count(), 0);
    assert_eq!(world.other.count(), 0);

    // The operator's account is down: its turns fail, and no client's account is borrowed.
    let world = fixture(boom, chat_completion).await;
    for model in ["deepseek/deepseek-chat", "Mix"] {
        let (status, _) = call(&world, "plain", model).await;
        assert_ne!(status, 200, "{model}");
    }
    assert!(world.operator.count() >= 1);
    assert_eq!(world.client.count(), 0);
    assert_eq!(world.other.count(), 0);
}

// ---- isolation: no route, helper call or cache lets a rule key reach what it may not ----

/// A key written beside the fixture's: `models` restricts it to a list, `client` gives it an
/// account. Returns its secret.
fn add_key(world: &World, name: &str, models: Option<&[&str]>, client: Option<&str>) -> String {
    let secret = format!("sk-isolation-{name}");
    let list = models.map(|models| serde_json::to_string(models).unwrap());
    world
        .env
        .repo
        .db()
        .with(|conn| {
            conn.execute(
                "INSERT INTO apiKeys(id,key,name,machineId,isActive,createdAt,accessRestricted,accessAllow,allowedEndpoints,clientEmail,tokenSaverSettings) VALUES(?,?,?, 'machine-1',1,'2026-12-26T00:00:00.000Z',?,?, '[]',?,'{}')",
                rusqlite::params![
                    format!("id-{name}"),
                    secret,
                    name,
                    i64::from(models.is_some()),
                    list.unwrap_or_else(|| "[]".into()),
                    client
                ],
            )
            .db()
        })
        .expect("insert key");
    secret
}

fn operator_account(world: &World, provider: &str, upstream: &Upstream) -> String {
    let id = format!("op-{provider}-extra");
    world.env.add_connection_data(
        &id,
        provider,
        &id,
        json!({"apiKey": format!("sk-operator-{provider}"), "baseUrl": upstream.url}),
    );
    id
}

fn code_of(res: &common::Res) -> String {
    res.json()["error"]["code"].as_str().unwrap_or_default().to_owned()
}

#[tokio::test]
async fn a_key_with_rules_reaches_only_the_routes_that_apply_them() {
    let world = healthy().await;
    let refused = [
        (Method::GET, "/v1/files"),
        (Method::POST, "/v1/files"),
        (Method::GET, "/v1/files/f1/content"),
        (Method::POST, "/mcp"),
        (Method::GET, "/v1/usage/stats"),
        (Method::GET, "/v1/usage/chart"),
        (Method::GET, "/v1/usage/stream"),
        (Method::GET, "/v1/headroom/status"),
        (Method::POST, "/v1/headroom/start"),
        (Method::GET, "/v1/cli-tools/all-statuses"),
        (Method::GET, "/api/tags"),
        (Method::GET, "/v1/tags"),
        (Method::POST, "/api/models/catalog-sync"),
        (Method::GET, "/v1/changelog"),
    ];
    for name in ["models", "access-empty", "client", "client-listed"] {
        let key = key_of(&world.env, name);
        for (method, path) in &refused {
            let res = world
                .env
                .req(method.clone(), path)
                .api_key(&key)
                .json(&json!({}))
                .send()
                .await;
            assert_eq!(
                (res.status, code_of(&res)),
                (403, "endpoint_not_allowed".to_owned()),
                "{name} on {method} {path}: {}",
                res.text()
            );
        }
    }
    // Gateway-wide routes are refused to every key, rules or not.
    let plain = key_of(&world.env, "plain");
    for path in ["/v1/files", "/v1/usage/stats"] {
        let res = world.env.req(Method::GET, path).api_key(&plain).send().await;
        assert_eq!((res.status, code_of(&res)), (403, "endpoint_not_allowed".to_owned()), "plain on {path}: {}", res.text());
    }
    // Batches never run here, and every key is told so.
    for name in ["plain", "models", "client"] {
        let res = world.env.req(Method::POST, "/v1/batches").api_key(&key_of(&world.env, name)).json(&json!({})).send().await;
        assert_eq!((res.status, code_of(&res)), (501, "batches_not_supported".to_owned()), "{name}: {}", res.text());
    }
    assert_eq!((world.operator.count(), world.client.count()), (0, 0));
}

#[tokio::test]
async fn an_idempotent_replay_is_never_answered_before_or_across_keys() {
    let world = healthy().await;
    let send = |key: Option<String>, id: &'static str, path: &'static str| {
        let world = &world;
        async move {
            let mut request = world
                .env
                .req(Method::POST, path)
                .json(&chat_body("deepseek/deepseek-chat", false))
                .header("idempotency-key", id);
            request = match key {
                Some(key) => request.api_key(&key),
                None => request.no_auth(),
            };
            request.send().await
        }
    };
    let plain = key_of(&world.env, "plain");
    let first = send(Some(plain.clone()), "shared-id", CHAT).await;
    assert_eq!(first.status, 200);
    assert_eq!(world.operator.count(), 1);
    // Another caller who knows the id gets no stored answer: not without a key ...
    let anonymous = send(None, "shared-id", CHAT).await;
    assert_eq!(anonymous.status, 401, "{}", anonymous.text());
    assert_ne!(anonymous.header("idempotent-replay"), "true");
    // ... not with another key ...
    let other = send(Some(key_of(&world.env, "budget-left")), "shared-id", CHAT).await;
    assert_eq!(other.status, 200);
    assert_ne!(other.header("idempotent-replay"), "true");
    assert_eq!(world.operator.count(), 2);
    // ... and not on another path.
    let elsewhere = send(Some(plain.clone()), "shared-id", "/v1/embeddings").await;
    assert_ne!(elsewhere.header("idempotent-replay"), "true");
    // The same key still gets its own answer back.
    let again = send(Some(plain), "shared-id", CHAT).await;
    assert_eq!(again.header("idempotent-replay"), "true");
    assert_eq!(again.text(), first.text());
}

#[tokio::test]
async fn music_and_sound_generation_are_gated_and_scoped() {
    let world = healthy().await;
    operator_account(&world, "elevenlabs", &world.operator);
    for (name, path, body) in [
        ("access-empty", "/v1/audio/music", json!({"prompt": "x"})),
        ("access-empty", "/v1/audio/sound-generation", json!({"text": "x"})),
        ("models", "/v1/audio/music", json!({"prompt": "x", "model": "elevenlabs/music"})),
        ("client", "/v1/audio/music", json!({"prompt": "x"})),
        ("client", "/v1/audio/sound-generation", json!({"text": "x"})),
    ] {
        let res = world
            .env
            .req(Method::POST, path)
            .api_key(&key_of(&world.env, name))
            .json(&body)
            .send()
            .await;
        assert_ne!(res.status, 200, "{name} on {path}");
        assert_eq!(world.operator.count(), 0, "{name} on {path} reached the operator's account");
    }
    // The operator's own key still uses the account.
    let res = world
        .env
        .req(Method::POST, "/v1/audio/music")
        .api_key(&key_of(&world.env, "plain"))
        .json(&json!({"prompt": "x"}))
        .send()
        .await;
    assert_ne!(res.status, 403, "{}", res.text());
    assert_eq!(world.operator.count(), 1);
}

#[tokio::test]
async fn the_voices_route_that_is_reached_uses_the_callers_account() {
    let world = healthy().await;
    operator_account(&world, "elevenlabs", &world.operator);
    // Through the `/v1` rewrite: the client has no ElevenLabs account, so it lists nothing. The
    // operator's credential is never sent (it would go to the real provider).
    let res = world
        .env
        .req(Method::GET, "/v1/audio/voices?provider=elevenlabs")
        .api_key(&key_of(&world.env, "client"))
        .send()
        .await;
    assert_eq!(res.status, 502, "{}", res.text());
    assert!(res.text().contains("API key required"), "{}", res.text());
    let res = world
        .env
        .req(Method::GET, "/v1/audio/voices?provider=elevenlabs")
        .api_key(&key_of(&world.env, "access-empty"))
        .send()
        .await;
    assert_ne!(res.status, 200, "{}", res.text());
}

fn multipart(parts: &[(&str, Option<&str>, &str)]) -> (String, Vec<u8>) {
    let boundary = "isolation-boundary";
    let mut body = Vec::new();
    for (name, filename, value) in parts {
        let file = filename.map_or(String::new(), |file| format!("; filename=\"{file}\""));
        body.extend_from_slice(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"{file}\r\n\r\n{value}\r\n")
                .as_bytes(),
        );
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

async fn send_multipart(world: &World, key: &str, path: &str, parts: &[(&str, Option<&str>, &str)]) -> common::Res {
    let (content_type, body) = multipart(parts);
    let request = axum::http::Request::builder()
        .method(Method::POST)
        .uri(path)
        .header("content-type", content_type)
        .header("authorization", format!("Bearer {}", key_of(&world.env, key)))
        .body(axum::body::Body::from(body))
        .unwrap();
    world.env.send(request).await
}

#[tokio::test]
async fn a_transcription_names_one_model_for_the_gate_and_the_lane() {
    let world = healthy().await;
    operator_account(&world, "gemini", &world.operator);
    let audio = ("file", Some("a.wav"), "RIFFxxxx");
    // An allowed model first, the operator's Gemini second: refused, never dispatched.
    let res = send_multipart(
        &world,
        "models",
        "/v1/audio/transcriptions",
        &[("model", None, "deepseek/deepseek-chat"), ("model", None, "gemini/gemini-2.5-flash"), audio],
    )
    .await;
    assert_eq!(res.status, 400, "{}", res.text());
    // A file named `model` is not the model field.
    let res = send_multipart(
        &world,
        "models",
        "/v1/audio/transcriptions",
        &[("model", None, "gemini/gemini-2.5-flash"), ("file", Some("model"), "deepseek/deepseek-chat")],
    )
    .await;
    assert_eq!(res.status, 403, "{}", res.text());
    assert_eq!(world.operator.count(), 0);
}

#[tokio::test]
async fn a_multipart_request_naming_a_combo_ends() {
    let world = healthy().await;
    let call = send_multipart(
        &world,
        "plain",
        "/v1/videos/generations",
        &[("model", None, "Mix"), ("prompt", None, "x")],
    );
    let res = tokio::time::timeout(std::time::Duration::from_secs(20), call)
        .await
        .expect("the combo's members are tried once each, not forever");
    assert!(res.status >= 400, "{}", res.text());
    // A multipart body with a repeated model reaches the upstream with the resolved one only.
    let res = send_multipart(
        &world,
        "models",
        "/v1/videos/generations",
        &[
            ("model", None, "deepseek/deepseek-chat"),
            ("model", None, "deepseek/deepseek-reasoner"),
            ("prompt", None, "x"),
        ],
    )
    .await;
    assert!(res.status >= 400);
    for request in world.operator.requests() {
        assert!(!request.text().contains("deepseek-reasoner"), "{}", request.text());
    }
}

fn set_combo(world: &World, id: &str, name: &str, members: &[&str], strategy: &str) {
    let encoded = serde_json::to_string(members).unwrap();
    world
        .env
        .repo
        .create_combo(id, name, Some("llm"), &encoded, "", strategy)
        .expect("combo");
}

#[tokio::test]
async fn failover_stays_inside_what_the_key_may_use() {
    let world = fixture(boom, chat_completion).await;
    set_combo(&world, "c-main", "Main", &["deepseek/deepseek-chat"], "fallback");
    set_combo(&world, "c-prem", "Premium", &["openai/gpt-4o"], "fallback");
    world.env.patch_settings(json!({"comboStrategies": {
        "Main": {"strategy": "fallback", "fallbackCombos": ["Premium"]},
    }}));
    let main_only = add_key(&world, "main-only", Some(&["Main"]), None);
    let models = |world: &World| -> Vec<String> {
        world.operator.requests().iter().map(common::UpReq::model).collect()
    };

    let res = world
        .env
        .req(Method::POST, CHAT)
        .api_key(&main_only)
        .json(&chat_body("Main", false))
        .send()
        .await;
    assert_ne!(res.status, 200);
    assert!(!res.header("x-busbar-combo").contains("Premium"));
    assert!(!models(&world).iter().any(|model| model == "gpt-4o"), "{:?}", models(&world));
    let before = world.operator.count();

    // Control: the operator's key fails over, so the test would see the leak.
    let res = world
        .env
        .req(Method::POST, CHAT)
        .api_key(&key_of(&world.env, "plain"))
        .json(&chat_body("Main", false))
        .send()
        .await;
    assert_ne!(res.status, 0);
    assert!(models(&world)[before..].iter().any(|model| model == "gpt-4o"), "{:?}", models(&world));

}

#[tokio::test]
async fn the_fusion_judge_is_one_the_key_may_use() {
    let world = healthy().await;
    set_combo(&world, "c-panel", "Panel", &["deepseek/deepseek-chat", "deepseek/deepseek-reasoner"], "fusion");
    world.env.patch_settings(json!({"comboStrategies": {
        "Panel": {"strategy": "fusion", "judgeModel": "openai/gpt-4o"},
    }}));
    let panel_only = add_key(&world, "panel-only", Some(&["Panel"]), None);
    // The operator's key is the control: its turn is judged by the configured model.
    for (key, judged) in [(panel_only, false), (key_of(&world.env, "plain"), true)] {
        let before = world.operator.count();
        let res = world
            .env
            .req(Method::POST, CHAT)
            .api_key(&key)
            .json(&chat_body("Panel", false))
            .send()
            .await;
        assert_eq!(res.status, 200);
        let used: Vec<String> = world.operator.requests()[before..].iter().map(common::UpReq::model).collect();
        assert_eq!(used.iter().any(|model| model == "gpt-4o"), judged, "{used:?}");
    }
}

#[tokio::test]
async fn hosted_web_tools_run_with_the_requesting_keys_rules() {
    let world = healthy().await;
    busbar_api::media::install_web_tools(<busbar_api::ApiState as axum::extract::FromRef<_>>::from_ref(&world.env.state));
    let search = world.env.upstream(|_| Reply::json(200, r#"{"results":[{"title":"t","url":"https://example.com"}]}"#)).await;
    operator_account(&world, "tavily", &search);
    let turns = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = turns.clone();
    let model_up = world
        .env
        .upstream(move |request| {
            let streamed = request.json()["stream"] == true;
            if !counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst).is_multiple_of(2) {
                return if streamed { common::stream_reply() } else { chat_completion() };
            }
            let call = r#"{"index":0,"id":"c1","type":"function","function":{"name":"web_search","arguments":"{\"query\":\"q\"}"}}"#;
            if streamed {
                Reply::sse(&format!(
                    "data: {{\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{{\"index\":0,\"delta\":{{\"tool_calls\":[{call}]}}}}]}}\n\ndata: {{\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{{\"index\":0,\"finish_reason\":\"tool_calls\",\"delta\":{{}}}}]}}\n\ndata: [DONE]\n\n"
                ))
            } else {
                Reply::json(200, &format!(r#"{{"id":"1","object":"chat.completion","model":"m","choices":[{{"index":0,"finish_reason":"tool_calls","message":{{"role":"assistant","content":null,"tool_calls":[{call}]}}}}]}}"#))
            }
        })
        .await;
    world.env.add_connection_data(
        "oc-op",
        "opencode",
        "OpenCode",
        json!({"apiKey":"public","baseUrl":format!("{}/inference/v1/chat/completions", model_up.url)}),
    );
    let restricted = add_key(&world, "oc-only", Some(&["oc/kimi-k2"]), None);
    let ask = |key: String| {
        let world = &world;
        async move {
            world
                .env
                .req(Method::POST, CHAT)
                .api_key(&key)
                .json(&json!({"model":"oc/kimi-k2","messages":[{"role":"user","content":"search"}],"tools":[{"type":"web_search"}]}))
                .send()
                .await
        }
    };
    let res = ask(restricted).await;
    assert_eq!(res.status, 200, "{}", res.text());
    assert!(model_up.count() >= 2, "the tool turn did not run: {} {} {}", model_up.count(), res.text(), model_up.last().text());
    assert_eq!(search.count(), 0, "a key that does not list tavily used the operator's account");
    // Control: the operator's own key does reach the search account.
    let _ = ask(key_of(&world.env, "plain")).await;
    assert_eq!(search.count(), 1);
}

#[tokio::test]
async fn jobs_of_the_operator_never_use_a_clients_account() {
    let world = healthy().await;
    let client_pin = connection_id(&world.env, "client-deepseek");
    let ping = |connection: String| {
        let state = world.env.state.chat.clone();
        async move {
            busbar_chat::service::handle_ping(
                state,
                "deepseek".into(),
                "deepseek-chat".into(),
                connection,
                chat_body("deepseek-chat", false).to_string().into_bytes(),
            )
            .await
            .status()
            .as_u16()
        }
    };
    assert_eq!(ping(client_pin).await, 404);
    assert_eq!(world.client.count(), 0);
    assert_eq!(ping(connection_id(&world.env, "op-deepseek")).await, 200);
    assert_eq!((world.operator.count(), world.client.count()), (1, 0));
}

#[tokio::test]
async fn small_catalog_answers_do_not_leak_the_operators_setup() {
    let world = healthy().await;
    // A combo's members are not shown to a key with its own rules.
    let res = world
        .env
        .req(Method::GET, "/v1/models/info?id=Mix")
        .api_key(&key_of(&world.env, "access-mix"))
        .send()
        .await;
    assert_eq!(res.status, 200, "{}", res.text());
    assert!(res.json().get("models").is_none(), "{}", res.text());
    let res = world
        .env
        .req(Method::GET, "/v1/models/info?id=Mix")
        .api_key(&key_of(&world.env, "plain"))
        .send()
        .await;
    assert!(res.json().get("models").is_some(), "{}", res.text());
    // The count of the operator's accounts is not told to a key with a model list.
    let res = world
        .env
        .req(Method::GET, "/v1/models")
        .api_key(&key_of(&world.env, "models"))
        .send()
        .await;
    assert!(res.json().get("connections").is_none(), "{}", res.text());
    // A client's kind listing holds only providers it has an account for.
    let res = world
        .env
        .req(Method::GET, "/v1/models/tts")
        .api_key(&key_of(&world.env, "client"))
        .send()
        .await;
    assert_eq!(res.status, 200);
    for model in res.json()["data"].as_array().unwrap() {
        assert_eq!(model["owned_by"], "deepseek", "{model}");
    }
    // A refusal on the default search combo does not name it.
    set_combo(&world, "c-search", "search-combo", &["tavily/search"], "fallback");
    let res = world
        .env
        .req(Method::POST, "/v1/search")
        .api_key(&key_of(&world.env, "models"))
        .json(&json!({"query": "x"}))
        .send()
        .await;
    assert_eq!(res.status, 403, "{}", res.text());
    assert!(!res.text().contains("search-combo"), "{}", res.text());
}

#[tokio::test]
async fn a_bare_search_name_is_judged_where_it_lands() {
    let world = healthy().await;
    let key = add_key(&world, "tavily-only", Some(&["tavily"]), None);
    let res = world
        .env
        .req(Method::POST, "/v1/search")
        .api_key(&key)
        .json(&json!({"model": "tavily", "query": "x"}))
        .send()
        .await;
    // The operator has no Tavily account, so the name falls back to another provider's.
    assert_ne!(res.status, 200, "{}", res.text());
    assert_eq!(world.operator.count(), 0, "{}", res.text());
}

#[tokio::test]
async fn a_pinned_connection_outside_the_scope_is_not_confirmed() {
    let world = healthy().await;
    let other_provider = connection_id(&world.env, "op-openai");
    for pin in [other_provider.as_str(), "no-such-connection"] {
        let res = call_via(&world, "client", "deepseek/deepseek-chat", &[("x-connection-id", pin)]).await;
        assert_eq!(res.0, 200, "{pin}");
    }
    assert_eq!((world.client.count(), world.operator.count()), (2, 0));
}

#[tokio::test]
async fn a_clients_failures_and_answers_stay_its_own() {
    let world = fixture(chat_completion, boom).await;
    // The client's own account fails again and again.
    for _ in 0..12 {
        assert_ne!(call(&world, "client", "deepseek/deepseek-chat").await.0, 200);
    }
    // The model is not cooling down for the operator because of it.
    let plain = world
        .env
        .req(Method::POST, CHAT)
        .api_key(&key_of(&world.env, "plain"))
        .json(&chat_body("deepseek/deepseek-chat", false))
        .send()
        .await;
    assert_eq!(plain.status, 200, "{}", plain.text());

    // A cached answer of the operator is not served to a key with a model list.
    world.env.patch_settings(json!({"promptCacheEnabled": true}));
    let first = call(&world, "plain", "deepseek/deepseek-chat").await;
    let again = call(&world, "plain", "deepseek/deepseek-chat").await;
    assert_eq!((first.0, again.0), (200, 200));
    let seen = world.operator.count();
    assert_eq!(call(&world, "models", "deepseek/deepseek-chat").await.0, 200);
    assert_eq!(world.operator.count(), seen + 1, "answered from the operator's cache entry");
}

// ---- second review ----

async fn raw_multipart(world: &World, key: &str, path: &str, body: String) -> common::Res {
    let request = axum::http::Request::builder()
        .method(Method::POST)
        .uri(path.to_owned())
        .header("content-type", "multipart/form-data; boundary=iso")
        .header("authorization", format!("Bearer {}", key_of(&world.env, key)))
        .body(axum::body::Body::from(body))
        .unwrap();
    world.env.send(request).await
}

#[tokio::test]
async fn a_transcription_runs_only_the_model_the_gate_judged() {
    let world = healthy().await;
    let eleven = world.env.upstream(|_| Reply::json(200, r#"{"text":"hi"}"#)).await;
    world.env.add_connection_data(
        "op-eleven",
        "elevenlabs",
        "op-eleven",
        json!({"apiKey": "sk-operator-eleven", "baseUrl": format!("{}/v1/speech-to-text", eleven.url)}),
    );
    // A part with no `name` whose `filename` is "model" must not be read as the model field.
    let body = [
        "--iso\r\nContent-Disposition: form-data; filename=\"model\"\r\n\r\nelevenlabs/scribe_v1\r\n",
        "--iso\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\ndeepseek/deepseek-chat\r\n",
        "--iso\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\nContent-Type: audio/wav\r\n\r\nRIFFdata\r\n--iso--\r\n",
    ]
    .concat();
    let res = raw_multipart(&world, "models", "/v1/audio/transcriptions", body).await;
    assert_ne!(res.status, 200, "{}", res.text());
    assert_eq!(eleven.count(), 0, "the lane ran a model the gate did not judge: {}", res.text());
    // A body the server cannot read is refused for a key with a model list.
    let res = raw_multipart(&world, "models", "/v1/audio/transcriptions", "not a form".into()).await;
    assert_eq!(res.status, 400, "{}", res.text());
    assert_eq!(eleven.count(), 0);
}

fn busbar_backup(keys: &[(&str, &str, &str)]) -> serde_json::Value {
    // What Busbar's `exportDb` writes for a key: `access` and `allowedEndpoints`, no client
    // account and no limits.
    let rows: Vec<_> = keys
        .iter()
        .map(|(id, name, secret)| {
            json!({"id": id, "key": secret, "name": name, "machineId": "machine-1", "isActive": true,
                   "createdAt": "2026-12-26T00:00:00.000Z",
                   "access": {"restricted": false, "allow": []}, "allowedEndpoints": []})
        })
        .collect();
    json!({"scope": {"sections": ["apiKeys"]}, "apiKeys": rows})
}

async fn restore(world: &World, backup: &serde_json::Value, query: &str) -> common::Res {
    world
        .env
        .req(Method::POST, &format!("/api/settings/database{query}"))
        .no_auth()
        .header("x-9r-cli-token", &world.env.state.auth.cli_token)
        .json(backup)
        .send()
        .await
}

#[tokio::test]
async fn restoring_a_busbar_backup_keeps_the_rules_it_does_not_carry() {
    let world = healthy().await;
    let (client, rpm, other) = (key_of(&world.env, "client"), key_of(&world.env, "rpm"), key_of(&world.env, "client-other"));
    // A key a live connection names as its owner, which the backup knows without a client account.
    world.env.add_connection_data(
        "orphan-conn",
        "deepseek",
        "orphan-conn",
        json!({"apiKey": "sk-orphan", "providerSpecificData": {"ownerKeyId": "orphan-id", "clientActive": true}}),
    );
    let backup = busbar_backup(&[
        ("f28fa2c4-a337-417f-8c1d-8e8b655cb17c", "client", &client),
        ("e80c7e86-8757-4421-b5c8-1426192011ce", "rpm", &rpm),
        ("orphan-id", "orphan", "sk-orphan-key"),
    ]);
    // An older file carries no rule columns at all.
    let mut backup = backup;
    backup["apiKeys"].as_array_mut().unwrap().push(json!({
        "id": "f88c1bc8-b59e-419a-ab4b-83925c08c7cd", "key": other, "name": "client-other", "isActive": true,
    }));
    // A client that signed up and has no account yet, one its own account still names, and a key
    // the file says is no client although it owns an account.
    for (id, email) in [("signed", "Signed@Example.com"), ("stated", "")] {
        world.env.add_connection_data(
            &format!("{id}-conn"),
            "deepseek",
            &format!("{id}-conn"),
            json!({"apiKey": "sk-x", "providerSpecificData": {"ownerKeyId": id, "ownerEmail": email, "clientActive": true}}),
        );
    }
    for (id, extra) in [("new-client", json!({})), ("signed", json!({})), ("stated", json!({"clientEmail": null}))] {
        let mut row = busbar_backup(&[(id, id, &format!("sk-{id}-key"))])["apiKeys"][0].clone();
        row.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        backup["apiKeys"].as_array_mut().unwrap().push(row);
    }
    let dry = restore(&world, &backup, "?dryRun=1").await;
    assert_eq!(dry.status, 200, "{}", dry.text());
    assert!(
        dry.json()["warnings"].as_array().unwrap().iter().any(|w| w["code"] == "client_key_inactive" && w["keyId"] == "orphan-id"),
        "{}",
        dry.text()
    );
    let res = restore(&world, &backup, "").await;
    assert_eq!(res.status, 200, "{}", res.text());
    let column = |id: &str, name: &str| -> Option<String> {
        world
            .env
            .repo
            .db()
            .with(|conn| conn.query_row(&format!("SELECT {name} FROM apiKeys WHERE id=?"), [id], |row| row.get(0)).db())
            .ok()
    };
    assert_eq!(column("f28fa2c4-a337-417f-8c1d-8e8b655cb17c", "clientEmail").as_deref(), Some("client@example.com"));
    assert_eq!(column("f88c1bc8-b59e-419a-ab4b-83925c08c7cd", "clientEmail").as_deref(), Some("other@example.com"));
    assert!(column("e80c7e86-8757-4421-b5c8-1426192011ce", "tokenSaverSettings").unwrap().contains("maxRequestsPerMinute"));
    let active = |id: &str| world.env.repo.get_api_key_by_id(id).unwrap().unwrap().is_active;
    assert_eq!(active("orphan-id"), 0, "a client's key came back active without its client account");
    assert_eq!(active("new-client"), 0, "a key that may be a client's came back active");
    assert_eq!((active("signed"), column("signed", "clientEmail").as_deref()), (1, Some("signed@example.com")));
    assert_eq!(active("stated"), 1);
    assert_eq!(res.json()["warnings"].as_array().map(Vec::len), Some(2), "{}", res.text());
    // The client is still confined to its own account.
    assert_eq!(call(&world, "client", "deepseek/deepseek-chat").await.0, 200);
    assert_eq!((world.client.count(), world.operator.count()), (1, 0));
}

#[tokio::test]
async fn a_restore_takes_effect_at_once() {
    let world = healthy().await;
    // A key of its own: the verified-key cache is process-wide, so a shared secret would carry
    // this restriction into the other tests.
    let secret = add_key(&world, "restore-me", None, None);
    let ask = || async {
        world
            .env
            .req(Method::POST, CHAT)
            .api_key(&secret)
            .json(&chat_body("deepseek/deepseek-chat", false))
            .send()
            .await
            .status
    };
    assert_eq!(ask().await, 200);
    let mut backup = busbar_backup(&[("id-restore-me", "restore-me", &secret)]);
    backup["apiKeys"][0]["access"] = json!({"restricted": true, "allow": []});
    assert_eq!(restore(&world, &backup, "").await.status, 200);
    // The cached, unrestricted row must not serve the key for its remaining lifetime.
    assert_eq!(ask().await, 403);
}

#[tokio::test]
async fn a_template_cannot_be_made_from_a_key_with_rules() {
    let world = healthy().await;
    let from = |name: &str, key_id: String| {
        let world = &world;
        let body = json!({"name": name, "fromKeyId": key_id});
        async move { world.env.post("/api/key-templates", &body).await }
    };
    let id_of = |name: &str| -> String {
        world.env.repo.db().with(|conn| conn.query_row("SELECT id FROM apiKeys WHERE name=?", [name], |row| row.get(0)).db()).unwrap()
    };
    for (index, name) in ["models", "client", "endpoints"].into_iter().enumerate() {
        let res = from(&format!("t{index}"), id_of(name)).await;
        assert_eq!(res.status, 422, "{name}: {}", res.text());
        assert_eq!(res.json()["code"], "SOURCE_KEY_HAS_BUSBAR_RULES");
    }
}

#[tokio::test]
async fn a_key_with_only_native_patterns_keeps_its_failover() {
    let world = fixture(boom, chat_completion).await;
    set_combo(&world, "c-main", "Main", &["deepseek/deepseek-chat"], "fallback");
    set_combo(&world, "c-prem", "Premium", &["openai/gpt-4o"], "fallback");
    world.env.patch_settings(json!({"comboStrategies": {"Main": {"strategy": "fallback", "fallbackCombos": ["Premium"]}}}));
    let native = add_key(&world, "native-only", None, None);
    world.env.repo.set_allowed_models("id-native-only", &["Main".to_owned()]).unwrap();
    let res = world.env.req(Method::POST, CHAT).api_key(&native).json(&chat_body("Main", false)).send().await;
    let models: Vec<String> = world.operator.requests().iter().map(common::UpReq::model).collect();
    assert!(models.iter().any(|model| model == "gpt-4o"), "{} {models:?}", res.status);
}

#[tokio::test]
async fn an_idempotent_replay_does_not_use_the_rate_limit() {
    let world = healthy().await;
    for attempt in 0..5 {
        let res = world
            .env
            .req(Method::POST, CHAT)
            .api_key(&key_of(&world.env, "rpm"))
            .json(&chat_body("deepseek/deepseek-chat", false))
            .header("idempotency-key", "retry-me")
            .send()
            .await;
        assert_eq!(res.status, 200, "attempt {attempt}: {}", res.text());
    }
    assert_eq!(world.operator.count(), 1);
}

#[tokio::test]
async fn voices_are_judged_by_provider_for_a_key_with_a_model_list() {
    let world = healthy().await;
    for key in ["models", "access-empty"] {
        let res = world
            .env
            .req(Method::GET, "/v1/audio/voices?provider=elevenlabs")
            .api_key(&key_of(&world.env, key))
            .send()
            .await;
        assert_eq!(res.status, 403, "{key}: {}", res.text());
    }
    let listed = add_key(&world, "voice-listed", Some(&["elevenlabs"]), None);
    let res = world.env.req(Method::GET, "/v1/audio/voices?provider=elevenlabs").api_key(&listed).send().await;
    assert_ne!(res.status, 403, "{}", res.text());
}

#[tokio::test]
async fn a_fallback_combos_router_model_is_judged_like_the_first_combos() {
    let world = fixture(boom, chat_completion).await;
    set_combo(&world, "c-main", "Main", &["deepseek/deepseek-chat"], "fallback");
    set_combo(&world, "c-back", "Backup", &["deepseek/deepseek-chat", "deepseek/deepseek-reasoner"], "smart");
    world.env.patch_settings(json!({"comboStrategies": {
        "Main": {"strategy": "fallback", "fallbackCombos": ["Backup"]},
        "Backup": {"strategy": "smart", "routerModel": "openai/gpt-4o"},
    }}));
    let both = add_key(&world, "main-backup", Some(&["Main", "Backup"]), None);
    let models = |world: &World| -> Vec<String> { world.operator.requests().iter().map(common::UpReq::model).collect() };
    let _ = world.env.req(Method::POST, CHAT).api_key(&both).json(&chat_body("Main", false)).send().await;
    assert!(!models(&world).iter().any(|model| model == "gpt-4o"), "{:?}", models(&world));
    // Control: a key without a list reaches the router model, so the test would see it.
    let _ = world.env.req(Method::POST, CHAT).api_key(&key_of(&world.env, "plain")).json(&chat_body("Main", false)).send().await;
    assert!(models(&world).iter().any(|model| model == "gpt-4o"), "{:?}", models(&world));
}

#[tokio::test]
async fn a_key_with_a_model_list_gets_one_answer_for_every_pin_it_may_not_use() {
    let world = healthy().await;
    let other_provider = connection_id(&world.env, "op-openai");
    let clients = connection_id(&world.env, "client-deepseek");
    let mut answers = Vec::new();
    for pin in ["no-such-connection", other_provider.as_str(), clients.as_str()] {
        let res = call_via(&world, "models", "deepseek/deepseek-chat", &[("x-connection-id", pin)]).await;
        answers.push((pin.to_owned(), res));
    }
    let first = answers[0].1.clone();
    for (pin, answer) in &answers {
        assert_eq!(answer, &first, "pin {pin} told the key something the others did not");
    }
    assert_eq!(world.client.count(), 0);
}

// ---- the dashboard API reads and writes the rules Busbar stores ----

async fn admin(world: &World, method: Method, path: &str, body: Option<serde_json::Value>) -> common::Res {
    let mut request = world
        .env
        .req(method, path)
        .no_auth()
        .header("x-9r-cli-token", &world.env.state.auth.cli_token);
    if let Some(body) = &body {
        request = request.json(body);
    }
    request.send().await
}

async fn row_of(world: &World, id: &str) -> serde_json::Value {
    let res = admin(world, Method::GET, &format!("/api/keys/{id}"), None).await;
    assert_eq!(res.status, 200, "{}", res.text());
    res.json()["key"].clone()
}

fn stored(world: &World, id: &str, column: &str) -> Option<String> {
    world
        .env
        .repo
        .db()
        .with(|conn| {
            conn.query_row(
                &format!("SELECT CAST({column} AS TEXT) FROM apiKeys WHERE id=?"),
                [id],
                |row| row.get(0),
            )
            .db()
        })
        .expect("stored column")
}

fn set_column(world: &World, id: &str, column: &str, value: &str) {
    world
        .env
        .repo
        .db()
        .with(|conn| {
            conn.execute(&format!("UPDATE apiKeys SET {column}=? WHERE id=?"), [value, id])
                .db()
        })
        .expect("write column");
}

async fn chat(world: &World, secret: &str, model: &str) -> u16 {
    world
        .env
        .req(Method::POST, CHAT)
        .api_key(secret)
        .json(&chat_body(model, false))
        .send()
        .await
        .status
}

#[tokio::test]
async fn the_dashboard_reads_the_rules_busbar_wrote() {
    let world = healthy().await;
    let list = admin(&world, Method::GET, "/api/keys", None).await;
    assert_eq!(list.status, 200, "{}", list.text());
    let rows = list.json().as_array().unwrap().clone();
    let row = |name: &str| rows.iter().find(|row| row["name"] == name).unwrap_or_else(|| panic!("{name}"));
    let open = json!({"restricted": false, "allow": []});
    let no_limits = json!({"maxBudgetUsd": null, "budgetResetPeriod": "daily", "maxRequestsPerMinute": null});
    assert_eq!((&row("plain")["access"], &row("plain")["limits"]), (&open, &no_limits));
    assert_eq!(row("plain")["allowedEndpoints"], json!([]));
    assert_eq!(row("plain")["clientEmail"], json!(null));
    assert_eq!(row("models")["access"], json!({"restricted": true, "allow": ["deepseek/deepseek-chat"]}));
    assert_eq!(row("access-empty")["access"], json!({"restricted": true, "allow": []}));
    assert_eq!(row("endpoints")["allowedEndpoints"], json!(["chat"]));
    assert_eq!(row("client")["clientEmail"], "client@example.com");
    assert_eq!(row("rpm")["limits"]["maxRequestsPerMinute"], 2);
    assert_eq!(row("budget-zero")["limits"]["maxBudgetUsd"], 0.0);
    assert_eq!(row("budget-spent")["limits"]["budgetResetPeriod"], "total");

    // What cannot be read is shown as closed, never as open.
    let id = row("models")["id"].as_str().unwrap().to_owned();
    set_column(&world, &id, "accessAllow", "not json");
    set_column(&world, &id, "allowedEndpoints", "{}");
    let broken = row_of(&world, &id).await;
    assert_eq!(broken["access"], json!({"restricted": true, "allow": []}));
    assert_eq!(broken["allowedEndpoints"], json!(["__invalid__"]));
    let models = admin(&world, Method::GET, &format!("/api/keys/{id}/models"), None).await.json();
    assert_eq!(models["access"], broken["access"]);
    assert_eq!(models["allowedEndpoints"], broken["allowedEndpoints"]);
    assert_eq!(admin(&world, Method::GET, "/api/keys/nope", None).await.status, 404);
}

#[tokio::test]
async fn an_edit_is_stored_as_busbar_reads_it_and_enforced_on_v1() {
    let world = healthy().await;
    let secret = add_key(&world, "edit-me", None, None);
    set_column(&world, "id-edit-me", "tokenSaverSettings", r#"{"rtkEnabled":true}"#);
    assert_eq!(chat(&world, &secret, "deepseek/deepseek-reasoner").await, 200);

    let res = admin(&world, Method::PUT, "/api/keys/id-edit-me", Some(json!({
        "access": {"restricted": true, "allow": [" deepseek/deepseek-chat ", "DEEPSEEK/deepseek-chat"]},
        "allowedEndpoints": ["chat", "/v1/models"],
        "limits": {"maxBudgetUsd": "3", "budgetResetPeriod": "monthly", "maxRequestsPerMinute": 100},
        "name": "edited",
    }))).await;
    assert_eq!(res.status, 200, "{}", res.text());
    assert_eq!(stored(&world, "id-edit-me", "accessRestricted").as_deref(), Some("1"));
    assert_eq!(stored(&world, "id-edit-me", "accessAllow").as_deref(), Some(r#"["deepseek/deepseek-chat"]"#));
    assert_eq!(stored(&world, "id-edit-me", "allowedEndpoints").as_deref(), Some(r#"["chat","/v1/models"]"#));
    let settings: serde_json::Value = serde_json::from_str(&stored(&world, "id-edit-me", "tokenSaverSettings").unwrap()).unwrap();
    assert_eq!(settings, json!({"rtkEnabled": true, "_limits": {"maxBudgetUsd": 3.0, "budgetResetPeriod": "monthly", "maxRequestsPerMinute": 100}}));
    let row = row_of(&world, "id-edit-me").await;
    assert_eq!((&row["rateLimitRpm"], &row["limitMicros"], &row["budgetPeriod"]), (&json!(100), &json!(3_000_000), &json!("monthly")));

    assert_eq!(chat(&world, &secret, "deepseek/deepseek-chat").await, 200);
    assert_eq!(chat(&world, &secret, "deepseek/deepseek-reasoner").await, 403);
    let embeddings = world.env.req(Method::POST, "/v1/embeddings").api_key(&secret).json(&json!({"model": "deepseek/deepseek-chat", "input": "hi"})).send().await;
    assert_eq!(code_of(&embeddings), "endpoint_not_allowed", "{}", embeddings.text());

    // The wildcard the picker writes opens the whole provider.
    let res = admin(&world, Method::PUT, "/api/keys/id-edit-me", Some(json!({"access": {"restricted": true, "allow": ["ds/*"]}}))).await;
    assert_eq!(res.status, 200, "{}", res.text());
    assert_eq!(chat(&world, &secret, "deepseek/deepseek-reasoner").await, 200);
    assert_eq!(chat(&world, &secret, "openai/gpt-4o").await, 403);

    // A client account set here keeps the operator's models on the list, and none without a list.
    let res = admin(&world, Method::PUT, "/api/keys/id-edit-me", Some(json!({"clientEmail": " New@Example.com "}))).await;
    assert_eq!(res.status, 200, "{}", res.text());
    assert_eq!(stored(&world, "id-edit-me", "clientEmail").as_deref(), Some("new@example.com"));
    assert_eq!(chat(&world, &secret, "deepseek/deepseek-chat").await, 200);
    let res = admin(&world, Method::PUT, "/api/keys/id-edit-me", Some(json!({"access": {"restricted": false}}))).await;
    assert_eq!(res.status, 200, "{}", res.text());
    let before = world.operator.count();
    assert_ne!(chat(&world, &secret, "deepseek/deepseek-chat").await, 200);
    assert_eq!(world.operator.count(), before);
}

#[tokio::test]
async fn a_cleared_rule_is_really_gone() {
    let world = healthy().await;
    let secret = add_key(&world, "clear-me", Some(&["deepseek/deepseek-chat"]), None);
    let id = "id-clear-me";
    let limits = r#"{"_limits":{"maxBudgetUsd":1,"budgetResetPeriod":"total","maxRequestsPerMinute":2}}"#;
    set_column(&world, id, "tokenSaverSettings", limits);
    set_column(&world, id, "allowedEndpoints", r#"["messages"]"#);
    world.env.repo.db().with(|conn| conn.execute("INSERT INTO usageHistory(timestamp,apiKey,cost,status) VALUES('2026-12-26T17:53:43.000Z',?,21,'ok')", [&secret]).db()).unwrap();

    // A save that only echoes what the row showed must not copy Busbar's limits into the native columns.
    let row = row_of(&world, id).await;
    let res = admin(&world, Method::PUT, &format!("/api/keys/{id}"), Some(json!({
        "name": "renamed", "rateLimitRpm": row["rateLimitRpm"], "limitMicros": row["limitMicros"],
        "budgetPeriod": row["budgetPeriod"], "hardCutoff": row["hardCutoff"],
    }))).await;
    assert_eq!(res.status, 200, "{}", res.text());
    assert_eq!(stored(&world, id, "rateLimitRPM").as_deref(), Some("0"));
    assert_eq!(stored(&world, id, "limitMicros").as_deref(), Some("0"));

    // Clearing the budget the native way (`limitMicros: 0`) clears Busbar's copy too.
    let res = admin(&world, Method::PUT, &format!("/api/keys/{id}"), Some(json!({"limitMicros": 0}))).await;
    assert_eq!(res.status, 200, "{}", res.text());
    let row = row_of(&world, id).await;
    assert_eq!((&row["limitMicros"], &row["limits"]["maxBudgetUsd"], &row["limits"]["maxRequestsPerMinute"]), (&json!(0), &json!(null), &json!(2)));

    let res = admin(&world, Method::PUT, &format!("/api/keys/{id}"), Some(json!({
        "access": {"restricted": false, "allow": []}, "allowedEndpoints": [], "limits": null,
    }))).await;
    assert_eq!(res.status, 200, "{}", res.text());
    let row = row_of(&world, id).await;
    assert_eq!(row["access"], json!({"restricted": false, "allow": []}));
    assert_eq!(row["allowedEndpoints"], json!([]));
    assert_eq!((&row["rateLimitRpm"], &row["limits"]["maxRequestsPerMinute"]), (&json!(0), &json!(null)));
    for _ in 0..4 {
        assert_eq!(chat(&world, &secret, "deepseek/deepseek-reasoner").await, 200);
    }
}

#[tokio::test]
async fn rules_are_validated_as_busbar_does_and_nothing_is_half_written() {
    let world = healthy().await;
    add_key(&world, "invalid-edit", None, None);
    let long = "x".repeat(257);
    for (body, message) in [
        (json!({"access": []}), "access must be an object { restricted, allow }"),
        (json!({"access": {"restricted": true, "deny": []}}), "access: unexpected field(s) deny"),
        (json!({"access": {"restricted": "yes"}}), "access.restricted must be a boolean"),
        (json!({"access": {"restricted": true, "allow": [1]}}), "access.allow must be an array of strings"),
        (json!({"access": {"restricted": true, "allow": vec!["m"; 201]}}), "access.allow has more than 200 entries"),
        (json!({"access": {"restricted": true, "allow": [long]}}), "access.allow entries must be at most 256 characters"),
        (json!({"allowedEndpoints": "chat"}), "allowedEndpoints must be an array of strings"),
        (json!({"allowedEndpoints": ["/v2/x"]}), "allowedEndpoints: unknown endpoint \"/v2/x\""),
        (json!({"allowedEndpoints": (0..51).map(|i| format!("/v1/{i}")).collect::<Vec<_>>()}), "allowedEndpoints has more than 50 entries"),
    ] {
        let mut body = body;
        body["name"] = json!("must not be written");
        let res = admin(&world, Method::PUT, "/api/keys/id-invalid-edit", Some(body.clone())).await;
        assert_eq!((res.status, res.error_message()), (400, message.to_owned()), "PUT {message}");
        let res = admin(&world, Method::POST, "/api/keys", Some(body)).await;
        assert_eq!(res.status, 400, "POST {message}");
    }
    assert_eq!(stored(&world, "id-invalid-edit", "name").as_deref(), Some("invalid-edit"));
}

#[tokio::test]
async fn a_key_is_created_with_its_rules() {
    let world = healthy().await;
    let res = admin(&world, Method::POST, "/api/keys", Some(json!({
        "name": "made", "clientEmail": "Made@Example.com", "allowedEndpoints": ["chat"],
        "access": {"restricted": true, "allow": []}, "limits": {"maxRequestsPerMinute": 5},
    }))).await;
    assert_eq!(res.status, 200, "{}", res.text());
    let made = res.json();
    assert_eq!(made["clientEmail"], "made@example.com");
    assert_eq!(made["access"], json!({"restricted": true, "allow": []}));
    let id = made["id"].as_str().unwrap();
    assert_eq!(row_of(&world, id).await["limits"]["maxRequestsPerMinute"], 5);
    assert_eq!(chat(&world, made["key"].as_str().unwrap(), "deepseek/deepseek-chat").await, 403);
}

/// Node serves the API under `/api/v1/` too. The alias meets every rule `/v1/` meets.
#[tokio::test]
async fn the_api_v1_alias_is_never_a_way_around_a_rule() {
    let world = healthy().await;
    let send = |path: &'static str, key: Option<String>, model: &'static str| {
        let world = &world;
        async move {
            let request = world.env.req(Method::POST, path).json(&chat_body(model, false));
            match key {
                Some(key) => request.api_key(&key).send().await,
                None => request.no_auth().send().await,
            }
        }
    };
    let alias = "/api/v1/chat/completions";
    let allowed = send(alias, Some(key_of(&world.env, "models")), "deepseek/deepseek-chat").await;
    assert_eq!(allowed.status, 200, "{}", allowed.text());
    assert_eq!(send(alias, None, "deepseek/deepseek-chat").await.status, 401);
    assert_eq!(send(alias, Some(key_of(&world.env, "models")), "deepseek/deepseek-reasoner").await.status, 403);
    for path in ["/v1/usage/stats", "/api/v1/usage/stats"] {
        let res = world.env.req(Method::GET, path).api_key(&key_of(&world.env, "plain")).send().await;
        assert_eq!(res.status, 403, "{path}: {}", res.text());
    }
    let gemini = "/api/v1beta/models";
    assert_eq!(world.env.req(Method::GET, gemini).no_auth().send().await.status, 401);
    let listed = world.env.req(Method::GET, gemini).api_key(&key_of(&world.env, "plain")).send().await;
    assert_eq!(listed.status, 200, "{}", listed.text());
}
