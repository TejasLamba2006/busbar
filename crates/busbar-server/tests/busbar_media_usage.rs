//! Every media, search, fetch, rerank and System One call is one usage row with a cost that
//! counts against the key's budget, through the production router and a mock provider.

#[path = "it/common.rs"]
mod common;

use std::sync::atomic::{AtomicUsize, Ordering};

use axum::http::Method;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use common::{Env, Reply, UpReq, Upstream};
use hmac::{Hmac, Mac};
use busbar_db::{
    SqlExt,
    repo::{CreateApiKeyParams, KeyRules},
    usage::UsageHistoryRow,
};
use serde_json::{Value, json};
use sha2::Sha256;

const SYSTEMONE_REPLY: &str = r#"{"id":"s1","results":[{"label":"yes","score":1}],"usage":{"prompt_tokens":3,"completion_tokens":1}}"#;

fn provider(request: &UpReq) -> Reply {
    let path = request.path.as_str();
    if path.ends_with("/images/generations") {
        let image = "Q".repeat(400);
        Reply::json(200, &format!(r#"{{"created":1,"data":[{{"b64_json":"{image}"}}],"usage":{{"input_tokens":1000000,"output_tokens":0}}}}"#))
    } else if path.ends_with("/audio/speech") {
        Reply::new(200, "audio/mpeg", "ID3-sound")
    } else if path.ends_with("/audio/transcriptions") {
        Reply::json(200, r#"{"text":"hello there"}"#)
    } else if path.ends_with("/embeddings") {
        if request.text().contains("explode") {
            Reply::json(500, r#"{"error":{"message":"provider fell over"}}"#)
        } else {
            Reply::json(200, r#"{"data":[{"embedding":[0.5]}],"usage":{"prompt_tokens":7,"total_tokens":7}}"#)
        }
    } else if path.ends_with("/rerank") {
        Reply::json(200, r#"{"results":[],"usage":{"total_tokens":11}}"#)
    } else if path.ends_with("/videos/generations") {
        Reply::json(200, r#"{"request_id":"job-1"}"#)
    } else if path.ends_with("/videos/job-1") {
        static POLLS: AtomicUsize = AtomicUsize::new(0);
        if POLLS.fetch_add(1, Ordering::SeqCst) == 0 {
            Reply::json(200, r#"{"status":"pending"}"#)
        } else {
            Reply::json(200, r#"{"status":"done","video":{"url":"https://cdn.example.test/v.mp4"}}"#)
        }
    } else if path.ends_with("/systemone") {
        Reply::json(200, SYSTEMONE_REPLY)
    } else if path.contains("/videos/") {
        Reply::json(404, r#"{"error":{"message":"unknown job"}}"#)
    } else {
        Reply::json(200, r#"{"results":[]}"#)
    }
}

async fn world() -> (Env, Upstream) {
    let env = Env::with_config(|config| config.initial_password = Some("owner-password".into()));
    env.keep_request_details();
    let up = env.upstream(provider).await;
    for name in ["openai", "xai", "tavily"] {
        env.add_connection_data(&format!("conn-{name}"), name, name, json!({"apiKey": format!("sk-up-{name}"), "baseUrl": up.url}));
    }
    env.add_zen_connection(&up);
    (env, up)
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

async fn rows(env: &Env) -> Vec<UsageHistoryRow> {
    let mut rows = env.usage_rows().await;
    rows.sort_by_key(|row| row.id);
    rows
}

fn key_id_of(env: &Env, row: i64) -> String {
    env.repo
        .db()
        .with(|conn| conn.query_row("SELECT apiKeyId FROM usageHistory WHERE id=?", [row], |r| r.get(0)).db())
        .expect("apiKeyId")
}

#[tokio::test]
async fn every_kind_writes_one_row_with_its_key_provider_model_and_status() {
    let (env, _up) = world().await;
    let calls = [
        ("/v1/embeddings", json!({"model": "openai/text-embedding-3-small", "input": "hi"}), "openai", "text-embedding-3-small"),
        ("/v1/images/generations", json!({"model": "openai/gpt-4o", "prompt": "cat"}), "openai", "gpt-4o"),
        ("/v1/audio/speech", json!({"model": "openai/tts-1", "input": "hi", "voice": "alloy"}), "openai", "tts-1"),
        ("/v1/rerank", json!({"model": "openai/rerank-1", "query": "q", "documents": ["a"]}), "openai", "rerank-1"),
        ("/v1/search", json!({"model": "tavily", "query": "rust"}), "tavily", ""),
        ("/v1/scrape", json!({"model": "tavily", "url": "http://93.184.216.34/"}), "tavily", ""),
        ("/v1/videos/generations", json!({"model": "xai/grok-imagine-video", "prompt": "waves"}), "xai", "grok-imagine-video"),
        ("/v1/systemone", json!({"model": "ocz/jev-1.13", "context": "is it?", "questions": {"q1": "is it"}}), "opencode-zen", "jev-1.13"),
    ];
    for (path, body, ..) in &calls {
        let res = env.post(path, body).await;
        assert_eq!(res.status, 200, "{path}: {}", res.trunc());
    }
    let rows = rows(&env).await;
    assert_eq!(rows.len(), calls.len(), "{rows:#?}");
    for (row, (path, _, provider, model)) in rows.iter().zip(&calls) {
        assert_eq!((row.endpoint.as_str(), row.provider.as_str()), (*path, *provider));
        if !model.is_empty() {
            assert_eq!(row.model, *model, "{path}");
        }
        assert_eq!(row.status, "success", "{path}");
        assert!(row.connection_id.starts_with("conn-"), "{path}: {}", row.connection_id);
        assert_eq!(key_id_of(&env, row.id), "integration-key", "{path}");
    }
    assert_eq!(rows[0].prompt_tokens, 7);
    assert_eq!(rows[3].prompt_tokens, 11);
    assert!(rows[1].cost > 2.0, "image tokens priced like chat: {}", rows[1].cost);
    assert_eq!(rows[2].cost, 0.0, "nothing prices speech characters");
}

#[tokio::test]
async fn a_multipart_transcription_is_recorded_without_its_audio() {
    let (env, _up) = world().await;
    let body = [
        "--b\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nopenai/whisper-1\r\n",
        "--b\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\nContent-Type: audio/wav\r\n\r\nRIFFSECRETAUDIO\r\n",
        "--b--\r\n",
    ]
    .concat();
    let request = axum::http::Request::post("/v1/audio/transcriptions")
        .header("authorization", format!("Bearer {}", env.api_key))
        .header("content-type", "multipart/form-data; boundary=b")
        .body(axum::body::Body::from(body))
        .unwrap();
    let res = env.send(request).await;
    assert_eq!(res.status, 200, "{}", res.trunc());
    let rows = rows(&env).await;
    assert_eq!(rows.len(), 1, "{rows:#?}");
    assert_eq!((rows[0].provider.as_str(), rows[0].model.as_str()), ("openai", "whisper-1"));
    let stored = details(&env);
    assert!(stored.contains("file a.wav [audio/wav, 15 bytes]"), "{stored}");
    assert!(!stored.contains("SECRETAUDIO"), "{stored}");
}

fn details(env: &Env) -> String {
    env.repo
        .db()
        .with(|conn| {
            conn.query_row("SELECT COALESCE(group_concat(data),'') FROM requestDetails", [], |row| row.get::<_, String>(0))
                .db()
        })
        .expect("request details")
}

#[tokio::test]
async fn stored_details_hold_no_base64_and_follow_the_privacy_switch() {
    let (env, _up) = world().await;
    let inline = format!("data:image/png;base64,{}", "A".repeat(600));
    let body = json!({"model": "openai/gpt-4o", "prompt": "a cat", "image": inline});
    env.post("/v1/images/generations", &body).await.assert_status(200);
    env.flush_usage().await;
    let stored = details(&env);
    assert!(stored.contains("a cat") && stored.contains("[data:image/png, 450 bytes]"), "{stored}");
    assert!(!stored.contains(&"A".repeat(100)) && !stored.contains(&"Q".repeat(100)), "{stored}");

    env.patch("/api/settings", &json!({"observabilityMode": "off"})).await.assert_status(200);
    let before = details(&env);
    env.post("/v1/images/generations", &body).await.assert_status(200);
    env.flush_usage().await;
    assert_eq!(details(&env), before);
    assert_eq!(rows(&env).await.len(), 2, "the usage row is written either way");
}

#[tokio::test]
async fn a_failing_provider_leaves_one_failure_row() {
    let (env, _up) = world().await;
    let res = env.post("/v1/embeddings", &json!({"model": "openai/text-embedding-3-small", "input": "explode"})).await;
    assert!(res.status >= 500, "{}", res.trunc());
    let rows = rows(&env).await;
    assert_eq!(rows.len(), 1, "{rows:#?}");
    assert_eq!((rows[0].status.as_str(), rows[0].provider.as_str(), rows[0].cost), ("error", "openai", 0.0));
    assert_eq!(rows[0].connection_id, "conn-openai");
    assert!(details(&env).contains("provider fell over"));
}

#[tokio::test]
async fn an_image_that_spends_the_budget_refuses_the_next_image_and_chat() {
    let (env, up) = world().await;
    // Verified keys are cached process-wide by secret, so this key is this test's own.
    add_key(&env, "budgeted", "sk-media-budgeted", None);
    env.repo
        .db()
        .with(|conn| {
            conn.execute("UPDATE apiKeys SET limitMicros=1000000,budgetPeriod='total',hardCutoff=1 WHERE id='budgeted'", [])
                .db()
        })
        .expect("budget");
    let send = async |path: &str, body: &Value| env.req(Method::POST, path).api_key("sk-media-budgeted").json(body).send().await;
    let image = json!({"model": "openai/gpt-4o", "prompt": "cat"});
    send("/v1/images/generations", &image).await.assert_status(200);
    env.flush_usage().await;
    let sent = up.count();
    send("/v1/images/generations", &image).await.assert_status(402);
    send("/v1/chat/completions", &common::chat_body("openai/gpt-4o", false)).await.assert_status(402);
    assert_eq!(up.count(), sent, "a refused call reached the provider");
    assert_eq!(rows(&env).await.len(), 1);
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

#[tokio::test]
async fn a_clients_media_call_shows_in_its_own_usage_only() {
    let (env, up) = world().await;
    add_key(&env, "client-a", "sk-media-a", Some("a@acme.test"));
    add_key(&env, "client-b", "sk-media-b", Some("b@beta.test"));
    env.add_connection_data(
        "conn-client-a",
        "openai",
        "Client: a@acme.test - mine",
        json!({"apiKey": "sk-up-a", "baseUrl": up.url, "providerSpecificData": {"ownerKeyId": "client-a", "ownerEmail": "a@acme.test", "clientActive": true}}),
    );
    env.req(Method::POST, "/v1/embeddings")
        .api_key("sk-media-a")
        .json(&json!({"model": "openai/text-embedding-3-small", "input": "hi"}))
        .send()
        .await
        .assert_status(200);
    env.flush_usage().await;
    for (key_id, want) in [("client-a", 1), ("client-b", 0)] {
        let session = cookie(&env, json!({"role": "client", "apiKeyId": key_id}));
        let res = env.req(Method::GET, "/api/usage/stats?period=today").no_auth().header("cookie", &session).send().await;
        res.assert_status(200);
        assert_eq!(res.json()["totalRequests"], want, "{key_id}");
    }
}

#[tokio::test]
async fn a_video_job_is_pending_then_done_and_an_unknown_id_is_an_error() {
    let (env, up) = world().await;
    let created = env.post("/v1/videos/generations", &json!({"model": "xai/grok-imagine-video", "prompt": "waves"})).await;
    created.assert_status(200);
    assert_eq!(created.header("x-busbar-connection-id"), "conn-xai");
    let pending = env.get("/v1/videos/job-1").await;
    pending.assert_status(200);
    assert_eq!(pending.json()["status"], "pending");
    assert_eq!(up.last().header("authorization"), "Bearer sk-up-xai");
    let done = env.get("/v1/videos/job-1").await;
    assert_eq!(done.json()["video"]["url"], "https://cdn.example.test/v.mp4");
    let unknown = env.get("/v1/videos/job-nope").await;
    unknown.assert_status(404);
    assert_eq!(rows(&env).await.len(), 1, "polls are not calls");
}

#[tokio::test]
async fn a_body_key_id_pays_the_key_rate_limit_in_the_playground_chat() {
    let (env, _up) = world().await;
    add_key(&env, "limited", "sk-media-limited", None);
    env.repo
        .db()
        .with(|conn| conn.execute("UPDATE apiKeys SET rateLimitRPM=1 WHERE id='limited'", []).db())
        .expect("limit");
    let owner = cookie(&env, json!({"role": "master"}));
    let turn = json!({"model": "openai/gpt-4o", "keyId": "limited", "messages": [{"role": "user", "content": "hi"}]});
    let send = async || env.req(Method::POST, "/api/playground/chat").no_auth().header("cookie", &owner).json(&turn).send().await;
    assert_ne!(send().await.status, 429);
    assert_eq!(send().await.status, 429);
}
