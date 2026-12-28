#[path = "it/common.rs"]
mod common;

use common::{Env, chat_body, chat_completion};
use serde_json::{Value, json};

fn prefs_body(model: &str, prefs: Value) -> Value {
    let mut body = chat_body(model, false);
    body["provider"] = prefs;
    body
}

fn ceiling(prompt: Option<f64>, completion: Option<f64>) -> Value {
    let mut value = serde_json::Map::new();
    if let Some(prompt) = prompt {
        value.insert("prompt".into(), json!(prompt));
    }
    if let Some(completion) = completion {
        value.insert("completion".into(), json!(completion));
    }
    Value::Object(value)
}

// go: internal/integration/provider_max_price_test.go::TestMaxPriceFiltersTheCombosExpensiveMember
#[tokio::test]
async fn max_price_filters_the_combos_expensive_member() {
    let env = Env::new();
    let expensive = env.upstream(|_| chat_completion()).await;
    let cheap = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-openai", "openai", "OpenAI", &expensive, "sk-openai")
        .await;
    env.add_connection(
        "conn-deepseek",
        "deepseek",
        "DeepSeek",
        &cheap,
        "sk-deepseek",
    )
    .await;
    env.add_combo(
        "combo-1",
        "resilient",
        &["openai/gpt-5", "deepseek/deepseek-chat"],
    );
    let response = env
        .post(
            "/v1/chat/completions",
            &prefs_body("resilient", json!({"max_price":ceiling(Some(1.0),None)})),
        )
        .await;
    response.assert_status(200);
    assert_eq!(expensive.count(), 0);
    assert_eq!(cheap.count(), 1);
    assert_eq!(cheap.last().model(), "deepseek-chat");
}

// go: internal/integration/provider_max_price_test.go::TestMaxPriceRejectsAnExpensiveSingleModel
#[tokio::test]
async fn max_price_rejects_an_expensive_single_model() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-openai", "openai", "OpenAI", &upstream, "sk-openai")
        .await;
    let response = env
        .post(
            "/v1/chat/completions",
            &prefs_body("openai/gpt-5", json!({"max_price":ceiling(Some(1.0),None)})),
        )
        .await;
    assert_eq!(response.status, 400, "{}", response.trunc());
    assert_eq!(upstream.count(), 0);
}

// go: internal/integration/provider_max_price_test.go::TestMaxPriceAcceptsASingleModelUnderTheCeiling
#[tokio::test]
async fn max_price_accepts_a_single_model_under_the_ceiling() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-openai", "openai", "OpenAI", &upstream, "sk-openai")
        .await;
    let response = env
        .post(
            "/v1/chat/completions",
            &prefs_body(
                "openai/gpt-5",
                json!({"max_price":ceiling(Some(2.0),Some(20.0))}),
            ),
        )
        .await;
    response.assert_status(200);
    assert_eq!(upstream.count(), 1);
    assert_eq!(upstream.last().model(), "gpt-5");
}

// go: internal/integration/provider_max_price_test.go::TestMaxPriceRefusesAModelItCannotPrice
#[tokio::test]
async fn max_price_refuses_a_model_it_cannot_price() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-groq", "groq", "Groq", &upstream, "sk-groq")
        .await;
    let response = env
        .post(
            "/v1/chat/completions",
            &prefs_body(
                "groq/llama-3.3-70b-versatile",
                json!({"max_price":ceiling(Some(100.0),None)}),
            ),
        )
        .await;
    assert_eq!(response.status, 400, "{}", response.trunc());
    assert_eq!(upstream.count(), 0);
}

// go: internal/integration/provider_max_price_test.go::TestMaxPriceEmptyObjectCostsNothing
#[tokio::test]
async fn max_price_empty_object_costs_nothing() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-groq", "groq", "Groq", &upstream, "sk-groq")
        .await;
    let response = env
        .post(
            "/v1/chat/completions",
            &prefs_body("groq/llama-3.3-70b-versatile", json!({"max_price":{}})),
        )
        .await;
    response.assert_status(200);
    assert_eq!(upstream.count(), 1);
}
