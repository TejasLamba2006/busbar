//! Behaviour ported from Go that production once never reached, driven through the real router:
//! smart-select combo rules, Antigravity admission, Hydrogen thought signatures and the
//! Kiro content strip (the three-tier capability reorder is covered in busbar-chat `combo::routing`).
#[path = "it/common.rs"]
mod common;

use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use common::{Env, Reply, Upstream, chat_body, chat_completion, sse_data_lines};
use busbar_chat::lanes::antigravity::limiter;
use busbar_resilience::connlimit::DEFAULT_FAILURE_THRESHOLD;
use serde_json::{Value, json};

fn members(env: &Env, id: &str) -> Vec<String> {
    let combo = env.repo.get_combo_by_id(id).unwrap().unwrap();
    serde_json::from_str(&combo.models).unwrap()
}

async fn groq(env: &Env) -> Upstream {
    let up = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-groq", "groq", "Groq", &up, "sk-groq")
        .await;
    up
}

const LLAMA: &str = "groq/llama-3.3-70b-versatile";

// Rules set in the dashboard were stored but the stored list was never read back, so preview,
// load and reconcile ran on an empty rule list and the combo never gained its members.
#[tokio::test]
async fn smart_rules_populate_a_new_combo_and_route() {
    let env = Env::new();
    let up = groq(&env).await;
    let res = env
        .post(
            "/api/combos",
            &json!({"id":"smart-1","name":"smart","models":[],"matchRules":[{"pattern":LLAMA}]}),
        )
        .await;
    res.assert_status(200);
    assert_eq!(members(&env, "smart-1"), [LLAMA]);

    let listed = env.get("/api/combos").await.json();
    let row = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "smart-1")
        .unwrap();
    assert_eq!(row["autoMembers"], json!([LLAMA]), "{row}");

    env.post("/v1/chat/completions", &chat_body("smart", false))
        .await
        .assert_status(200);
    assert_eq!(up.last().model(), "llama-3.3-70b-versatile");

    let preview = env
        .post("/api/combos/smart-1/smart/preview", &json!({}))
        .await
        .json();
    assert_eq!(preview["rules"].as_array().unwrap().len(), 1, "{preview}");
}

#[tokio::test]
async fn invalid_rule_names_its_code_and_writes_nothing() {
    let env = Env::new();
    let res = env
        .post(
            "/api/combos",
            &json!({"id":"bad","name":"bad","matchRules":[{"pattern":"re:(","mode":"regex"}]}),
        )
        .await;
    res.assert_status(400);
    assert_eq!(res.json()["code"], "INVALID_REGEX");
    let res = env
        .post(
            "/api/combos",
            &json!({"id":"bad","name":"bad","matchRules":[{"mode":"glob"}]}),
        )
        .await;
    assert_eq!(res.json()["code"], "EMPTY_PATTERN");
    assert!(env.repo.get_combo_by_id("bad").unwrap().is_none());
}

// Replacing the rule list without a model list left the old rules' members behind as pins.
#[tokio::test]
async fn replacing_rules_drops_the_members_the_old_rules_owned() {
    let env = Env::new();
    let _up = groq(&env).await;
    env.post(
        "/api/combos",
        &json!({"id":"c","name":"c","models":["manual/pin"],"matchRules":[{"pattern":LLAMA}]}),
    )
    .await
    .assert_status(200);
    assert_eq!(members(&env, "c"), ["manual/pin", LLAMA]);
    env.put(
        "/api/combos/c",
        &json!({"matchRules":[{"pattern":"groq/no-such-model"}]}),
    )
    .await
    .assert_status(200);
    assert_eq!(members(&env, "c"), ["manual/pin"]);
}

// A model write has to reach every combo whose rules select it, without the manual button.
#[tokio::test]
async fn saving_a_custom_model_updates_combos_with_matching_rules() {
    let env = Env::new();
    let _up = groq(&env).await;
    env.post(
        "/api/combos",
        &json!({"id":"c","name":"c","models":[],"matchRules":[{"pattern":"groq/my-*"}]}),
    )
    .await
    .assert_status(200);
    assert!(members(&env, "c").is_empty());
    env.post(
        "/api/models/custom",
        &json!({"providerAlias":"groq","id":"my-new","type":"llm"}),
    )
    .await
    .assert_status(200);
    assert_eq!(members(&env, "c"), ["groq/my-new"]);
    env.delete("/api/models/custom/groq%7Cmy-new%7Cllm")
        .await
        .assert_status(200);
    assert!(members(&env, "c").is_empty());
}

fn antigravity_data(url: &str) -> Value {
    json!({"apiKey":"sk-test","accessToken":"token","baseUrl":url,"projectId":"proj-1"})
}

fn gemini_sse(parts: Value) -> String {
    let event = json!({"response":{"candidates":[{"content":{"role":"model","parts":parts},"finishReason":"STOP"}],
        "usageMetadata":{"promptTokenCount":3,"candidatesTokenCount":4,"totalTokenCount":7}}});
    format!("data: {event}\n\n")
}

const AG_MODEL: &str = "antigravity/gemini-3.1-pro-preview";

// An open breaker must refuse before any upstream call; the dial never consulted it.
#[tokio::test]
async fn antigravity_open_breaker_refuses_without_an_upstream_call() {
    let env = Env::new();
    let up = env.upstream(|_| chat_completion()).await;
    env.add_connection_data("ag-breaker", "antigravity", "ag", antigravity_data(&up.url));
    for _ in 0..DEFAULT_FAILURE_THRESHOLD {
        limiter().record_failure("ag-breaker", 429, b"");
    }
    let res = env
        .post("/v1/chat/completions", &chat_body(AG_MODEL, false))
        .await;
    assert_eq!(res.status, 503, "{}", res.text());
    assert_eq!(up.count(), 0);
}

// A real 2xx resets the connection's backoff: outcomes were never recorded.
#[tokio::test]
async fn antigravity_success_resets_the_backoff() {
    let env = Env::new();
    let up = env
        .upstream(|_| Reply::sse(&gemini_sse(json!([{"text":"hi"}]))))
        .await;
    env.add_connection_data("ag-reset", "antigravity", "ag", antigravity_data(&up.url));
    limiter().record_failure("ag-reset", 429, b"");
    assert!(!limiter().allow("ag-reset").0.is_zero());
    env.post("/v1/chat/completions", &chat_body(AG_MODEL, true))
        .await;
    assert!(
        limiter().allow("ag-reset").0.is_zero(),
        "a served request clears the backoff"
    );
}

/// An Antigravity upstream whose stream pauses `pause` before its last frame, recording arrivals.
async fn slow_antigravity(env: &Env, id: &str, pause: Duration) -> (Upstream, Arc<Mutex<Vec<Instant>>>) {
    let arrivals = Arc::new(Mutex::new(Vec::new()));
    let seen = arrivals.clone();
    let up = env
        .upstream(move |_| {
            seen.lock().unwrap().push(Instant::now());
            Reply::sse("").paced(vec![
                (Duration::ZERO, gemini_sse(json!([{"text":"a"}])).into_bytes()),
                (pause, gemini_sse(json!([{"text":"b"}])).into_bytes()),
            ])
        })
        .await;
    env.add_connection_data(id, "antigravity", "ag", antigravity_data(&up.url));
    (up, arrivals)
}

// One in-flight call per connection, held until the stream ends.
#[tokio::test]
async fn antigravity_serialises_calls_for_the_whole_stream() {
    let env = Arc::new(Env::new());
    let (_up, arrivals) = slow_antigravity(&env, "ag-serial", Duration::from_millis(500)).await;
    let call = |env: Arc<Env>| async move {
        env.post("/v1/chat/completions", &chat_body(AG_MODEL, true))
            .await
    };
    let first = tokio::spawn(call(env.clone()));
    tokio::time::sleep(Duration::from_millis(150)).await;
    let second = tokio::spawn(call(env.clone()));
    first.await.unwrap();
    second.await.unwrap();
    let times = arrivals.lock().unwrap().clone();
    assert_eq!(times.len(), 2);
    assert!(
        times[1] - times[0] >= Duration::from_millis(450),
        "second call reached the upstream {:?} after the first",
        times[1] - times[0]
    );
}

// A client that disconnects mid-stream gives its slot back.
#[tokio::test]
async fn antigravity_slot_is_released_when_the_client_disconnects() {
    let env = Arc::new(Env::new());
    let (up, _) = slow_antigravity(&env, "ag-cancel", Duration::from_secs(30)).await;
    let first = {
        let env = env.clone();
        tokio::spawn(async move {
            env.post("/v1/chat/completions", &chat_body(AG_MODEL, true))
                .await
        })
    };
    while up.count() == 0 {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    first.abort();
    let _ = first.await;
    let second = {
        let env = env.clone();
        tokio::spawn(async move {
            env.post("/v1/chat/completions", &chat_body(AG_MODEL, true))
                .await
        })
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        while up.count() < 2 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the disconnected call still held the connection's slot");
    second.abort();
}

// Long Hydrogen streams went through a translator that stored nothing, so a tool call replayed
// in the next turn carried no thought signature.
#[tokio::test]
async fn hydrogen_stream_stores_thought_signatures_for_the_next_turn() {
    let env = Env::new();
    let up = env
        .upstream(|_| {
            Reply::sse(&gemini_sse(json!([
                {"functionCall":{"name":"lookup","args":{"q":1}},"thoughtSignature":"sig-hydrogen"}
            ])))
        })
        .await;
    env.add_connection_data("ag-hydrogen", "antigravity", "ag", antigravity_data(&up.url));
    let mut body = chat_body("antigravity/gemini-3-hydrogen", true);
    body["max_tokens"] = json!(70_000);
    let reply = env.post("/v1/chat/completions", &body).await;
    let id = sse_data_lines(&reply.text())
        .iter()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find_map(|chunk| {
            chunk
                .pointer("/choices/0/delta/tool_calls/0/id")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| panic!("no tool call in {}", reply.text()));

    let mut next = chat_body("antigravity/gemini-3-hydrogen", false);
    next["messages"] = json!([
        {"role":"user","content":"look it up"},
        {"role":"assistant","content":null,"tool_calls":[{"id":id,"type":"function","function":{"name":"lookup","arguments":"{\"q\":1}"}}]},
        {"role":"tool","tool_call_id":id,"content":"found"},
    ]);
    env.post("/v1/chat/completions", &next).await;
    assert!(
        up.last().text().contains("sig-hydrogen"),
        "{}",
        up.last().text()
    );
}

// Kiro models that cannot take images or audio get those parts removed before the call.
#[tokio::test]
async fn kiro_model_strip_removes_images_before_translation() {
    let env = Env::new();
    let up = env.upstream(|_| chat_completion()).await;
    env.add_connection_data(
        "conn-kiro",
        "kiro",
        "kiro",
        json!({"accessToken":"t","baseUrl":up.url,"profileArn":"arn:aws:codewhisperer:us-east-1:1:profile/x"}),
    );
    let mut body = chat_body("kiro/deepseek-3.2", false);
    body["messages"] = json!([{"role":"user","content":[
        {"type":"text","text":"describe MARKER-TEXT"},
        {"type":"image_url","image_url":{"url":"data:image/png;base64,IMAGE-PAYLOAD"}}]}]);
    env.post("/v1/chat/completions", &body).await;
    let sent = up.last().text();
    assert!(sent.contains("MARKER-TEXT"), "{sent}");
    assert!(!sent.contains("IMAGE-PAYLOAD"), "{sent}");
}

const OLD_COOKIE: &str = "__Secure-1PSID=psid; __Secure-1PSIDTS=OLD-TS; SAPISID=sap";

fn stored_cookie(env: &Env, id: &str) -> String {
    env.connection_data(id)["apiKey"].as_str().unwrap_or_default().to_owned()
}

async fn gemini_web(env: &Env, id: &str, site: &Upstream) {
    env.add_connection_data(
        id,
        "gemini-web",
        id,
        json!({"apiKey":OLD_COOKIE,"baseUrl":site.url}),
    );
}

async fn tick(env: &Env) {
    let stop = tokio_util::sync::CancellationToken::new();
    busbar_executor::gemini_web_rotation::tick(&env.repo, &stop).await;
}

fn point_rotation_at(url: &str) {
    use busbar_executor::gemini_web_rotation as rotation;
    *rotation::ROTATE_POST_URL.write() = format!("{url}/RotateCookies");
    *rotation::ROTATE_PAGE_URL.write() = format!("{url}/RotateCookiesPage");
    *rotation::ROTATE_ORIGIN.write() = url.to_owned();
}

// The rotation loop never ran: a Gemini Web cookie the site renewed was never stored, so the
// credential fell back to one model within minutes. One test, because the endpoints are global.
#[tokio::test]
async fn gemini_web_rotation_stores_the_new_cookie_and_keeps_the_old_on_failure() {
    let env = Env::new();
    let site = env.upstream(|_| Reply::json(200, "{}")).await;

    // A renewal the site answers with a new session timestamp.
    let google = env
        .upstream(|_| Reply::json(200, "{}").header("set-cookie", "__Secure-1PSIDTS=NEW-TS; Path=/"))
        .await;
    point_rotation_at(&google.url);
    gemini_web(&env, "gw-ok", &site).await;
    tick(&env).await;
    assert!(google.count() >= 1);
    let renewed = stored_cookie(&env, "gw-ok");
    assert!(renewed.contains("__Secure-1PSIDTS=NEW-TS"), "{renewed}");
    assert!(renewed.contains("__Secure-1PSID=psid") && !renewed.contains("OLD-TS"));
    env.post("/v1/chat/completions", &chat_body("gemini-web/gemini-3-pro", false))
        .await;
    let sent = site
        .requests()
        .iter()
        .map(|request| request.header("cookie"))
        .collect::<Vec<_>>();
    assert!(!sent.is_empty(), "the site was never called");
    assert!(sent.iter().all(|cookie| cookie.contains("NEW-TS") && !cookie.contains("OLD-TS")), "{sent:?}");

    // A refused renewal leaves the stored cookie as it was.
    let refusing = env
        .upstream(|_| Reply::json(500, r#"{"error":"nope"}"#))
        .await;
    point_rotation_at(&refusing.url);
    gemini_web(&env, "gw-fail", &site).await;
    tick(&env).await;
    assert!(refusing.count() >= 1);
    assert_eq!(stored_cookie(&env, "gw-fail"), OLD_COOKIE);

    // An inactive account is not renewed at all, and neither is a due one twice.
    gemini_web(&env, "gw-off", &site).await;
    env.repo.set_connection_active("gw-off", false).unwrap();
    let before = refusing.count();
    tick(&env).await;
    assert_eq!(refusing.count(), before, "an inactive or not-yet-due account was renewed");
    assert_eq!(stored_cookie(&env, "gw-off"), OLD_COOKIE);
}
