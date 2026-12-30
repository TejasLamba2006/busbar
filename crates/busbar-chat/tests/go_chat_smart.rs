mod common;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::{Router, routing::post};
use common::{Fixture, fixture};
use busbar_chat::smart_router::*;
use busbar_db::settings::ComboStrategy;
use serde_json::json;

fn v(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

// go: internal/handlers/chat/smart_router_test.go::TestExtractSmartPromptState
#[test]
fn extract_smart_prompt_state_cases() {
    let cases = [
        (
            "latest user turn wins",
            r#"{"messages":[{"role":"user","content":"first"},{"role":"assistant","content":"hi"},{"role":"user","content":"latest question"}]}"#,
            "latest question",
        ),
        (
            "array content parts join",
            r#"{"messages":[{"role":"user","content":[{"type":"text","text":"part one"},{"type":"image_url"},{"type":"text","text":"part two"}]}]}"#,
            "part one part two",
        ),
        (
            "no user role falls back to last message",
            r#"{"messages":[{"role":"system","content":"sys"},{"role":"assistant","content":"answer"}]}"#,
            "answer",
        ),
        (
            "responses input array",
            r#"{"input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"resp prompt"}]}]}"#,
            "resp prompt",
        ),
        (
            "string prompt",
            r#"{"prompt":"plain prompt"}"#,
            "plain prompt",
        ),
        (
            "string input",
            r#"{"input":"string input"}"#,
            "string input",
        ),
        ("empty body", "{}", ""),
        ("invalid json", "not json", ""),
    ];
    for (name, body, want) in cases {
        assert_eq!(extract_smart_prompt_state(body.as_bytes()), want, "{name}");
    }
    let long = "x".repeat(SMART_MAX_STATE_CHARS + 100);
    let got = extract_smart_prompt_state(format!(r#"{{"prompt":"{long}"}}"#).as_bytes());
    assert_eq!(got.len(), SMART_MAX_STATE_CHARS);
}

// go: internal/handlers/chat/smart_router_test.go::TestParseSmartRouteAnswer
#[test]
fn parse_smart_route_answer_cases() {
    let full = parse_smart_route_answer(br#"{"answers":{"route":{"choice":"a/b","confidence":0.9,"probabilities":{"a/b":0.9,"c/d":0.1}}}}"#).expect("full answer");
    assert_eq!(full.choice, "a/b");
    assert_eq!(full.confidence, Some(0.9));
    assert_eq!(full.probabilities["c/d"], 0.1);
    let bare = parse_smart_route_answer(br#"{"answers":{"route":{"choice":"a/b"}}}"#)
        .expect("no confidence still decides");
    assert_eq!((bare.choice.as_str(), bare.confidence), ("a/b", None));
    for body in [
        "{}",
        r#"{"answers":{}}"#,
        r#"{"answers":{"route":{}}}"#,
        r#"{"answers":{"route":{"choice":"  "}}}"#,
        "garbage",
    ] {
        assert!(
            parse_smart_route_answer(body.as_bytes()).is_none(),
            "{body} parsed as a decision"
        );
    }
}

// go: internal/handlers/chat/smart_router_test.go::TestOrderModelsBySmartChoice
#[test]
fn order_models_by_smart_choice_cases() {
    let models = v(&["m1", "m2", "m3"]);
    let choice = |choice: &str, probs: &[(&str, f64)]| SmartChoice {
        choice: choice.into(),
        confidence: None,
        probabilities: probs.iter().map(|(k, p)| ((*k).to_owned(), *p)).collect(),
    };
    assert_eq!(
        order_models_by_smart_choice(&models, Some(&choice("m3", &[("m1", 0.2), ("m2", 0.7)]))),
        ["m3", "m2", "m1"]
    );
    assert_eq!(
        order_models_by_smart_choice(&models, Some(&choice("m1", &[]))),
        ["m1", "m2", "m3"]
    );
    assert_eq!(
        order_models_by_smart_choice(&models, Some(&choice("other", &[]))),
        ["m1", "m2", "m3"]
    );
    order_models_by_smart_choice(&models, Some(&choice("m2", &[("m1", 1.0)])));
    assert_eq!(models, ["m1", "m2", "m3"], "original slice mutated");
}

// go: internal/handlers/chat/smart_router_test.go::TestSmartSwitchThreshold
#[test]
fn smart_switch_threshold_cases() {
    let cfg = |policy: &str, threshold: Option<f64>| ComboStrategy {
        smart_policy: policy.into(),
        confidence_threshold: threshold,
        ..Default::default()
    };
    let cases = [
        ("defaults", cfg("", None), 0.8),
        (
            "explicit smart keeps its threshold",
            cfg("smart", Some(0.75)),
            0.75,
        ),
        (
            "smart-switch prefix keeps its threshold",
            cfg("smart-switch-85", Some(0.85)),
            0.85,
        ),
        (
            "smart-switch-70 pins 0.7",
            cfg("smart-switch-70", None),
            0.7,
        ),
        (
            "smart-switch-90 pins 0.9",
            cfg("smart-switch-90", None),
            0.9,
        ),
        ("custom uses its threshold", cfg("custom", Some(0.66)), 0.66),
        (
            "custom without threshold falls back",
            cfg("custom", None),
            0.8,
        ),
    ];
    for (name, config, want) in cases {
        assert_eq!(smart_switch_threshold(&config), want, "{name}");
    }
}

// go: internal/handlers/chat/smart_router_test.go::TestSmartStickyStore
#[test]
fn smart_sticky_store() {
    let sticky = SmartSticky::default();
    let models = v(&["m1", "m2"]);
    sticky.set("combo", "s1", "m1");
    assert_eq!(sticky.get("combo", "s1", &models), "m1");
    // A model that left the combo clears the pin.
    assert_eq!(sticky.get("combo", "s1", &v(&["m2"])), "");
    assert_eq!(
        sticky.get("combo", "s1", &models),
        "",
        "pin survived the membership loss"
    );
    // An expired entry is dropped.
    sticky.seed(
        "combo",
        "s2",
        "m2",
        SMART_STICKY_TTL + Duration::from_secs(60),
    );
    assert_eq!(sticky.get("combo", "s2", &models), "");
    // Clearing one session keeps the others.
    sticky.set("combo", "a", "m1");
    sticky.set("combo", "b", "m2");
    sticky.clear("combo", "a");
    assert_eq!(sticky.get("combo", "a", &models), "");
    assert_eq!(sticky.get("combo", "b", &models), "m2");
    // Prune drops the oldest quarter at the ceiling.
    let full = SmartSticky::default();
    for i in 0..SMART_MAX_STICKY_SESSIONS {
        full.seed(
            "c",
            &format!("sssssssssss{i}"),
            "m1",
            Duration::from_secs(((SMART_MAX_STICKY_SESSIONS - i) * 60) as u64),
        );
    }
    full.prune();
    assert!(
        full.len() < SMART_MAX_STICKY_SESSIONS,
        "prune left {} entries at the ceiling",
        full.len()
    );
}

/// Upstream answering the System One route question with `answer` (None = HTTP 500), counting hits.
async fn systemone(answer: Option<&'static str>, hits: Arc<AtomicUsize>) -> String {
    let app = Router::new().route(
        "/v1/systemone",
        post(move || {
            let hits = hits.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                match answer {
                    Some(body) => (axum::http::StatusCode::OK, body).into_response_compat(),
                    None => {
                        (axum::http::StatusCode::INTERNAL_SERVER_ERROR, "").into_response_compat()
                    }
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
    format!("http://{address}/v1/chat/completions")
}

trait IntoResponseCompat {
    fn into_response_compat(self) -> axum::response::Response;
}
impl IntoResponseCompat for (axum::http::StatusCode, &'static str) {
    fn into_response_compat(self) -> axum::response::Response {
        axum::response::IntoResponse::into_response(self)
    }
}

/// A fixture whose router provider (`opencode`) answers at `base_url`.
fn router_fixture(base_url: &str) -> Fixture {
    let f = fixture();
    f.insert_conn(
        "opencode",
        "oc-router",
        1,
        &json!({"apiKey": "k", "baseUrl": base_url}).to_string(),
    );
    f
}

fn plain_config() -> ComboStrategy {
    ComboStrategy::default()
}

// go: internal/handlers/chat/smart_router_test.go::TestResolveSmartChoice
#[tokio::test]
async fn resolve_smart_choice_cases() {
    // Orders by the upstream decision.
    let hits = Arc::new(AtomicUsize::new(0));
    let url = systemone(Some(r#"{"answers":{"route":{"choice":"p/deepseek","confidence":0.95,"probabilities":{"p/deepseek":0.95,"p/glm":0.05}}}}"#), hits.clone()).await;
    let f = router_fixture(&url);
    let choice = resolve_smart_choice(
        &f.state,
        br#"{"messages":[{"role":"user","content":"write sql"}]}"#,
        &v(&["p/glm", "p/deepseek"]),
        "",
    )
    .await;
    assert_eq!(choice.expect("a choice").choice, "p/deepseek");

    // Fails open on an upstream error.
    let url = systemone(None, Arc::new(AtomicUsize::new(0))).await;
    let f = router_fixture(&url);
    assert!(
        resolve_smart_choice(&f.state, br#"{"prompt":"x"}"#, &v(&["a", "b"]), "")
            .await
            .is_none()
    );

    // An empty prompt state and a one-model combo never reach the upstream.
    let hits = Arc::new(AtomicUsize::new(0));
    let url = systemone(Some("{}"), hits.clone()).await;
    let f = router_fixture(&url);
    assert!(
        resolve_smart_choice(&f.state, b"{}", &v(&["a", "b"]), "")
            .await
            .is_none()
    );
    assert!(
        resolve_smart_choice(&f.state, br#"{"prompt":"x"}"#, &v(&["only"]), "")
            .await
            .is_none()
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "upstream must not be reached"
    );
}

/// Busbar `routerModel` lists: the next router is asked when one gives no decision.
#[tokio::test]
async fn a_list_of_router_models_falls_through_to_the_next_one() {
    let hits = Arc::new(AtomicUsize::new(0));
    let url = systemone(Some(r#"{"answers":{"route":{"choice":"p/deepseek","confidence":0.95}}}"#), hits.clone()).await;
    let f = router_fixture(&url);
    let choice = resolve_smart_choice(
        &f.state,
        br#"{"messages":[{"role":"user","content":"write sql"}]}"#,
        &v(&["p/glm", "p/deepseek"]),
        "no-such-provider/router, oc/jev-1.13-free",
    )
    .await;
    assert_eq!(choice.expect("a choice").choice, "p/deepseek");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

// go: internal/handlers/chat/smart_router_test.go::TestApplySmartRouting
#[tokio::test]
async fn apply_smart_routing_cases() {
    let models = v(&["p/glm", "p/deepseek", "p/kimi"]);
    let body = br#"{"messages":[{"role":"user","content":"hi"}]}"#;

    // No decision keeps the combo order and carries no state.
    let url = systemone(Some(r#"{"answers":{}}"#), Arc::new(AtomicUsize::new(0))).await;
    let f = router_fixture(&url);
    let (state, ordered) = apply_smart_routing(
        &f.state,
        &f.state.smart_sticky,
        &plain_config(),
        "",
        body,
        &models,
        "combo-x",
    )
    .await;
    assert_eq!(ordered, models);
    assert!(state.is_none(), "routing state attached without a decision");

    // A decision above the floor pins and orders.
    let url = systemone(Some(r#"{"answers":{"route":{"choice":"p/deepseek","confidence":0.9,"probabilities":{"p/kimi":0.08,"p/glm":0.02}}}}"#), Arc::new(AtomicUsize::new(0))).await;
    let f = router_fixture(&url);
    let (_, ordered) = apply_smart_routing(
        &f.state,
        &f.state.smart_sticky,
        &plain_config(),
        "sess-1",
        body,
        &models,
        "combo-y",
    )
    .await;
    assert_eq!(ordered, ["p/deepseek", "p/kimi", "p/glm"]);
    assert_eq!(
        f.state.smart_sticky.get("combo-y", "sess-1", &models),
        "p/deepseek"
    );

    // A decision below the floor keeps the combo order.
    let url = systemone(
        Some(r#"{"answers":{"route":{"choice":"p/kimi","confidence":0.3}}}"#),
        Arc::new(AtomicUsize::new(0)),
    )
    .await;
    let f = router_fixture(&url);
    let (_, ordered) = apply_smart_routing(
        &f.state,
        &f.state.smart_sticky,
        &plain_config(),
        "",
        body,
        &models,
        "combo-z",
    )
    .await;
    assert_eq!(
        ordered, models,
        "low-confidence decision reordered the combo"
    );

    // The strict policy reuses the pin without evaluating.
    let hits = Arc::new(AtomicUsize::new(0));
    let url = systemone(Some("{}"), hits.clone()).await;
    let f = router_fixture(&url);
    f.state.smart_sticky.set("combo-strict", "s9", "p/kimi");
    let strict = ComboStrategy {
        smart_policy: "strict".into(),
        ..Default::default()
    };
    let (_, ordered) = apply_smart_routing(
        &f.state,
        &f.state.smart_sticky,
        &strict,
        "s9",
        body,
        &models,
        "combo-strict",
    )
    .await;
    assert_eq!(ordered[0], "p/kimi", "strict lock did not pin first");
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "strict lock must not re-evaluate"
    );

    // Per-turn never pins.
    let url = systemone(
        Some(r#"{"answers":{"route":{"choice":"p/glm","confidence":0.95}}}"#),
        Arc::new(AtomicUsize::new(0)),
    )
    .await;
    let f = router_fixture(&url);
    let per_turn = ComboStrategy {
        smart_policy: "per-turn".into(),
        ..Default::default()
    };
    let (_, ordered) = apply_smart_routing(
        &f.state,
        &f.state.smart_sticky,
        &per_turn,
        "s10",
        body,
        &models,
        "combo-turn",
    )
    .await;
    assert_eq!(ordered[0], "p/glm", "per-turn ignored the decision");
    assert_eq!(
        f.state.smart_sticky.get("combo-turn", "s10", &models),
        "",
        "per-turn pinned a session"
    );
    let _: HashMap<String, String> = HashMap::new();
}

// go: internal/handlers/chat/smart_router_test.go::TestClearFailedSmartSticky
#[test]
fn clear_failed_smart_sticky_only_for_the_pinned_model() {
    let sticky = SmartSticky::default();
    sticky.set("combo", "s1", "p/glm");
    let state = SmartRouteState {
        combo_name: "combo".into(),
        session_id: "s1".into(),
        active_model: "p/glm".into(),
        ..Default::default()
    };
    sticky.clear_failed(Some(&state), "p/other");
    assert_eq!(
        sticky.get("combo", "s1", &v(&["p/glm"])),
        "p/glm",
        "unrelated failure cleared the pin"
    );
    sticky.clear_failed(Some(&state), "p/glm");
    assert_eq!(
        sticky.get("combo", "s1", &v(&["p/glm"])),
        "",
        "pinned-model failure did not clear the pin"
    );
}
