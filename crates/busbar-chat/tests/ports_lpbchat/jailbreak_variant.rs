use busbar_db::repo::{JailbreakDoc, JailbreakKeyword};
use serde_json::{Value, json};

use crate::common::{Reply, call, fixture, spawn_mock};

async fn variant_request(model: &str, excluded: bool) -> (axum::http::StatusCode, Value) {
    let upstream = spawn_mock(|_, _| Reply::ok("echo")).await;
    let f = fixture();
    f.upstream_conn("openai", "variant-route", 1, &upstream.url);
    f.repo
        .save_jailbreak_preset(&JailbreakDoc {
            id: "backing".into(), name: "backing".into(), prompt: "BACKING MODEL BINDING".into(), ..Default::default()
        }).expect("save backing preset");
    f.repo.set_jailbreak_model_preset("openai/gpt-4o", "backing", true).expect("bind backing preset");
    f.repo.create_variant("gpt4o-artful", "openai/gpt-4o", "VARIANT PROMPT").expect("create variant");
    f.repo.create_combo("outer", "outer-combo", Some("llm"), r#"["gpt4o-artful"]"#, "", "fallback").expect("outer combo");
    if excluded {
        f.repo.save_jailbreak_excludes(&[JailbreakKeyword { text: "gpt4o-artful".into(), mode: String::new() }]).expect("exclude variant");
    }
    let request = json!({"model":model,"messages":[{"role":"user","content":"hello"}],"stream":false});
    let (status, _, text) = call(&f.app(), "/chat/completions", &request).await;
    let seen = upstream.bodies.lock()[0].clone();
    (status, json!({"response":text,"upstream":seen}))
}

// go: internal/handlers/chat/jailbreak_variant_test.go::TestVariantNameInjectsPrompt
#[tokio::test]
async fn requesting_variant_injects_variant_prompt_not_backing_binding() {
    let (status, result) = variant_request("gpt4o-artful", false).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{result}");
    let body = &result["upstream"];
    assert!(body.to_string().contains("VARIANT PROMPT"), "{body}");
    assert!(!body.to_string().contains("BACKING MODEL BINDING"), "{body}");
}

// go: internal/handlers/chat/jailbreak_variant_test.go::TestRawModelDoesNotInjectVariantPrompt
#[tokio::test]
async fn raw_model_uses_its_own_binding_only() {
    let (status, result) = variant_request("openai/gpt-4o", false).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{result}");
    let body = &result["upstream"];
    assert!(!body.to_string().contains("VARIANT PROMPT"), "{body}");
    assert!(body.to_string().contains("BACKING MODEL BINDING"), "{body}");
}

// go: internal/handlers/chat/jailbreak_variant_test.go::TestVariantInsideComboDoesNotInject
#[tokio::test]
async fn variant_combo_member_does_not_inject_its_prompt() {
    let (status, result) = variant_request("outer-combo", false).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{result}");
    assert!(!result["upstream"].to_string().contains("VARIANT PROMPT"), "{}", result["upstream"]);
}

// go: internal/handlers/chat/jailbreak_variant_test.go::TestGlobalExcludeDeniesVariant
#[tokio::test]
async fn global_exclude_denies_variant_and_backing_binding() {
    let (status, result) = variant_request("gpt4o-artful", true).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{result}");
    let body = &result["upstream"];
    assert!(!body.to_string().contains("VARIANT PROMPT"), "{body}");
    assert!(!body.to_string().contains("BACKING MODEL BINDING"), "{body}");
}
