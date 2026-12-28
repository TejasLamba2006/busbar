//! The Playground's per-kind routes through the production router against a mock provider
//! (docs/BUSBAR_DASHBOARD_GAP.md 3.6).

#[path = "it/common.rs"]
mod common;

use axum::{
    body::Body,
    http::{Method, Request},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use common::{Env, Reply, Res, UpReq, Upstream};
use hmac::{Hmac, Mac};
use busbar_db::repo::{CreateApiKeyParams, KeyRules};
use serde_json::{Value, json};
use sha2::Sha256;

const BOUNDARY: &str = "pg-boundary";

fn provider(request: &UpReq) -> Reply {
    let path = request.path.as_str();
    if path.ends_with("/images/generations") {
        Reply::json(200, r#"{"created":1,"data":[{"b64_json":"aW1n"}]}"#)
    } else if path.ends_with("/audio/speech") {
        Reply::new(200, "audio/mpeg", "ID3-sound")
    } else if path.ends_with("/audio/transcriptions") {
        Reply::json(200, r#"{"text":"hello there"}"#)
    } else if path.ends_with("/embeddings") {
        Reply::json(200, r#"{"object":"list","data":[{"index":0,"embedding":[0.5,0.25]}]}"#)
    } else if path.ends_with("/videos/generations") {
        Reply::json(200, r#"{"request_id":"job-1"}"#)
    } else if path.ends_with("/videos/job-1") {
        Reply::json(200, r#"{"status":"done","video":{"url":"https://cdn.example.test/v.mp4"}}"#)
    } else {
        Reply::json(404, r#"{"error":"unexpected"}"#)
    }
}

async fn world() -> (Env, Upstream) {
    let env = Env::with_config(|config| config.initial_password = Some("owner-password".into()));
    let up = env.upstream(provider).await;
    for (id, provider) in [("conn-openai", "openai"), ("conn-xai", "xai")] {
        env.add_connection_data(id, provider, id, json!({"apiKey": "sk-up", "baseUrl": up.url}));
    }
    (env, up)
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

async fn post(env: &Env, cookie: &str, path: &str, body: Value) -> Res {
    env.req(Method::POST, path).no_auth().header("cookie", cookie).json(&body).send().await
}

fn upload(model: &str, files: &[usize]) -> Vec<u8> {
    let mut body = format!("--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{model}\r\n").into_bytes();
    for size in files {
        body.extend(format!("--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\nContent-Type: audio/wav\r\n\r\n").bytes());
        body.extend(std::iter::repeat_n(b'a', *size));
        body.extend(b"\r\n");
    }
    body.extend(format!("--{BOUNDARY}--\r\n").bytes());
    body
}

async fn transcribe(env: &Env, cookie: &str, body: Vec<u8>) -> Res {
    let request = Request::post("/api/playground/stt")
        .header("cookie", cookie)
        .header("content-type", format!("multipart/form-data; boundary={BOUNDARY}"))
        .body(Body::from(body))
        .expect("request");
    env.send(request).await
}

#[tokio::test]
async fn each_kind_runs_its_v1_handler_on_the_chosen_key() {
    let (env, up) = world().await;
    let owner = cookie(&env, json!({"role": "master"}));
    for (route, body, upstream_path, want) in [
        ("image", json!({"model": "openai/dall-e-3", "prompt": "a cat"}), "/images/generations", "aW1n"),
        ("tts", json!({"model": "openai/tts-1", "input": "hi", "voice": "alloy"}), "/audio/speech", "ID3-sound"),
        ("embedding", json!({"model": "openai/text-embedding-3-small", "input": "hi"}), "/embeddings", "0.25"),
    ] {
        let res = post(&env, &owner, &format!("/api/playground/{route}?keyId=integration-key"), body).await;
        assert_eq!(res.status, 200, "{route}: {}", res.text());
        assert!(res.text().contains(want), "{route}: {}", res.text());
        assert_eq!(res.header("cache-control"), "no-store", "{route}");
        assert!(res.header("x-connection-id").is_empty(), "{route}");
        assert!(up.last().path.ends_with(upstream_path), "{route}: {}", up.last().path);
        assert_eq!(up.last().header("authorization"), "Bearer sk-up", "{route}");
    }
    let res = transcribe(&env, &owner, upload("openai/whisper-1", &[16])).await;
    assert_eq!(res.status, 200, "{}", res.text());
    assert!(res.text().contains("hello there"), "{}", res.text());
}

#[tokio::test]
async fn a_video_job_is_polled_only_with_its_own_token() {
    let (env, up) = world().await;
    let owner = cookie(&env, json!({"role": "master"}));
    let res = post(&env, &owner, "/api/playground/video", json!({"model": "xai/grok-imagine-video", "prompt": "waves"})).await;
    assert_eq!(res.status, 200, "{}", res.text());
    let token = res.header("x-playground-video-token");
    assert!(!token.is_empty(), "no poll token: {}", res.text());

    let poll = async |job: &str, token: &str| {
        env.req(Method::GET, &format!("/api/playground/video/{job}"))
            .no_auth()
            .header("cookie", &owner)
            .header("x-playground-video-token", token)
            .send()
            .await
    };
    let before = up.count();
    assert_eq!(poll("job-2", &token).await.status, 401, "another job");
    assert_eq!(poll("job-1", "made-up").await.status, 401, "unknown token");
    assert_eq!(up.count(), before, "a refused poll reached the provider");
    let res = poll("job-1", &token).await;
    assert_eq!(res.status, 200, "{}", res.text());
    assert_eq!(res.json()["video"]["url"], "https://cdn.example.test/v.mp4");
    assert_eq!(up.last().header("authorization"), "Bearer sk-up");
}

#[tokio::test]
async fn refused_requests_never_reach_the_provider() {
    let (env, up) = world().await;
    let owner = cookie(&env, json!({"role": "master"}));
    let image = |model: &str| json!({"model": model, "prompt": "a cat"});

    let res = post(&env, &owner, "/api/playground/image", image("openai/tts-1")).await;
    assert_eq!(res.status, 400, "wrong kind: {}", res.text());
    let res = post(&env, &owner, "/api/playground/chat", json!({"model": "openai/dall-e-3", "messages": [{"role": "user", "content": "hi"}]})).await;
    assert_eq!(res.status, 400, "image model in chat: {}", res.text());

    let res = env
        .req(Method::POST, "/api/playground/image")
        .no_auth()
        .header("cookie", &owner)
        .header("host", "gateway.test")
        .header("origin", "https://elsewhere.test")
        .json(&image("openai/dall-e-3"))
        .send()
        .await;
    assert_eq!(res.status, 403, "foreign origin: {}", res.text());

    let res = transcribe(&env, &owner, upload("openai/whisper-1", &[20 * 1024 * 1024 + 1])).await;
    assert_eq!(res.status, 413, "oversized file: {}", res.text());
    let res = transcribe(&env, &owner, upload("openai/whisper-1", &[4, 4])).await;
    assert_eq!(res.status, 400, "two files: {}", res.text());

    let rules = KeyRules { access: Some(Some(vec!["openai/dall-e-2".into()])), ..KeyRules::default() };
    env.repo.set_api_key_rules("integration-key", &rules).unwrap();
    let res = post(&env, &owner, "/api/playground/image?keyId=integration-key", image("openai/dall-e-3")).await;
    assert_eq!(res.status, 403, "model not allowed: {}", res.text());

    assert_eq!(up.count(), 0);

    let listed = env
        .req(Method::GET, "/api/playground/models?kind=image&keyId=integration-key")
        .no_auth()
        .header("cookie", &owner)
        .send()
        .await;
    assert_eq!(listed.json(), json!({"data": [{"id": "openai/dall-e-2"}]}), "{}", listed.text());
}

#[tokio::test]
async fn a_client_runs_every_kind_on_its_own_accounts_only() {
    let (env, up) = world().await;
    for (id, email) in [("client-a", "a@acme.test"), ("client-b", "b@beta.test")] {
        env.repo
            .create_api_key(CreateApiKeyParams {
                id: id.into(),
                key: format!("sk-{id}"),
                name: Some(id.into()),
                machine_id: None,
                key_display: None,
                token_quota: 0,
                context_limit: 0,
            })
            .unwrap();
        let rules = KeyRules { client_email: Some(Some(email.into())), ..KeyRules::default() };
        env.repo.set_api_key_rules(id, &rules).unwrap();
    }
    let a = cookie(&env, json!({"role": "client", "apiKeyId": "client-a"}));
    let b = cookie(&env, json!({"role": "client", "apiKeyId": "client-b"}));
    let video = json!({"model": "xai/grok-imagine-video", "prompt": "waves"});

    // No account of its own yet: the owner's are not offered.
    let res = post(&env, &a, "/api/playground/video", video.clone()).await;
    assert_eq!(res.status, 400, "{}", res.text());
    assert_eq!(up.count(), 0);

    env.add_connection_data(
        "conn-a",
        "xai",
        "mine",
        json!({"apiKey": "sk-up-a", "baseUrl": up.url, "providerSpecificData": {"ownerKeyId": "client-a", "clientActive": true}}),
    );
    let res = post(&env, &a, "/api/playground/video?keyId=client-b", video.clone()).await;
    assert_eq!(res.status, 403, "another key: {}", res.text());
    let res = post(&env, &a, "/api/playground/video", video).await;
    assert_eq!(res.status, 200, "{}", res.text());
    assert_eq!(up.last().header("authorization"), "Bearer sk-up-a");

    let token = res.header("x-playground-video-token");
    let poll = async |cookie: &str| {
        env.req(Method::GET, "/api/playground/video/job-1")
            .no_auth()
            .header("cookie", cookie)
            .header("x-playground-video-token", &token)
            .send()
            .await
    };
    assert_eq!(poll(&b).await.status, 401, "another client's token");
    let res = poll(&a).await;
    assert_eq!(res.status, 200, "{}", res.text());
    assert_eq!(up.last().header("authorization"), "Bearer sk-up-a");
}
