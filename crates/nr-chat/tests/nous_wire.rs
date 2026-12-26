mod common;

use common::{Reply, call, fixture, spawn_mock};
use serde_json::{Value, json};

fn request(model: &str, extra: Value) -> Value {
    let mut body = common::chat(model);
    body.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    body
}

fn tags(body: &Value) -> Vec<&str> {
    body["tags"]
        .as_array()
        .map(|tags| tags.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

// go: internal/handlers/chat/forward.go::forwardRequest (ApplyNousThinking, then attribution
// only for an authenticated request to Nous's own https chat-completions endpoint)
#[tokio::test]
async fn nous_reasoning_dialect_and_attribution_on_the_wire() {
    let mock = spawn_mock(|_, _| Reply::ok("hi")).await;
    let f = fixture();
    // A relay keeps the real endpoint (Nous's https URL) while the dial lands on the mock.
    f.insert_conn(
        "nous",
        "nous-key",
        1,
        &json!({
            "apiKey": "sk-nous",
            "allowPrivateNetworking": true,
            "providerSpecificData": {"vercelRelayUrl": mock.url},
        })
        .to_string(),
    );
    let (status, _, body) = call(
        &f.app(),
        "/chat/completions",
        &request(
            "nous/meituan/longcat-2.0:free",
            json!({"reasoning_effort": "high", "tags": ["product=my-app", "user=", "custom=1"]}),
        ),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let sent = mock.bodies.lock().last().cloned().expect("upstream body");
    assert_eq!(sent["reasoning"], json!({"enabled": true, "effort": "high"}));
    assert!(sent.get("reasoning_effort").is_none(), "{sent}");
    assert_eq!(
        tags(&sent),
        ["product=my-app", "client=9router", "user=9router", "custom=1"]
    );
}

// go: forward.go: attribution needs Nous's own endpoint; a custom base URL gets the dialect only.
#[tokio::test]
async fn nous_on_a_custom_base_url_gets_no_attribution() {
    let mock = spawn_mock(|_, _| Reply::ok("hi")).await;
    let f = fixture();
    f.upstream_conn("nous", "nous-custom", 1, &mock.url);
    let (status, _, body) = call(
        &f.app(),
        "/chat/completions",
        &request("nous/stepfun/step-5-preview:free", json!({"reasoning_effort": "auto"})),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let sent = mock.bodies.lock().last().cloned().expect("upstream body");
    assert_eq!(sent["reasoning"], json!({"enabled": true, "effort": "medium"}));
    assert!(sent.get("reasoning_effort").is_none(), "{sent}");
    assert!(sent.get("tags").is_none(), "no attribution off Nous's endpoint: {sent}");
}

// go: forward.go: both passes are scoped to the nous provider; every other body is untouched.
#[tokio::test]
async fn other_providers_bodies_are_not_touched_by_nous_passes() {
    let mock = spawn_mock(|_, _| Reply::ok("hi")).await;
    let f = fixture();
    f.upstream_conn("openai", "openai-conn", 1, &mock.url);
    let (status, _, body) = call(
        &f.app(),
        "/chat/completions",
        &request(
            "openai/gpt-4o",
            json!({"reasoning_effort": "high", "tags": ["user=alice"]}),
        ),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let sent = mock.bodies.lock().last().cloned().expect("upstream body");
    // The shared thinking pass owns reasoning_effort for this model; the Nous dialect and tags
    // are what must not appear.
    assert!(sent.get("reasoning").is_none(), "{sent}");
    assert_eq!(tags(&sent), ["user=alice"]);
}
