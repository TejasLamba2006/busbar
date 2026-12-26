#[path = "it/common.rs"]
mod common;

use common::{Env, chat_completion};
use serde_json::{Value, json};

fn prefs_body(model: &str, prefs: Value) -> Value {
    let mut body = common::chat_body(model, false);
    body["provider"] = prefs;
    body
}

async fn openai_deepseek_combo(env: &Env) -> (common::Upstream, common::Upstream) {
    let openai = env.upstream(|_| chat_completion()).await;
    let deepseek = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-openai", "openai", "OpenAI", &openai, "sk-openai")
        .await;
    env.add_connection(
        "conn-deepseek",
        "deepseek",
        "DeepSeek",
        &deepseek,
        "sk-deepseek",
    )
    .await;
    env.add_combo(
        "combo-1",
        "resilient",
        &["openai/gpt-5", "deepseek/deepseek-chat"],
    );
    (openai, deepseek)
}

// go: internal/integration/provider_sort_test.go::TestSortPriceRanksTheCombosCheaperMemberFirst
#[tokio::test]
async fn sort_price_ranks_combos_cheaper_member_first() {
    let env = Env::new();
    let (expensive, cheap) = openai_deepseek_combo(&env).await;
    let response = env
        .post(
            "/v1/chat/completions",
            &prefs_body("resilient", json!({"sort":"price"})),
        )
        .await;
    response.assert_status(200);
    assert_eq!(cheap.count(), 1);
    assert_eq!(cheap.last().model(), "deepseek-chat");
    assert_eq!(expensive.count(), 0);
}

// go: internal/integration/provider_sort_test.go::TestSortOrderOutranksTheMetric
#[tokio::test]
async fn sort_order_outranks_metric() {
    let env = Env::new();
    let (expensive, cheap) = openai_deepseek_combo(&env).await;
    let response = env
        .post(
            "/v1/chat/completions",
            &prefs_body("resilient", json!({"order":["openai"],"sort":"price"})),
        )
        .await;
    response.assert_status(200);
    assert_eq!(expensive.count(), 1);
    assert_eq!(cheap.count(), 0);
}

// go: internal/integration/provider_sort_test.go::TestSortMisspelledMetricFailsOpen
#[tokio::test]
async fn sort_misspelled_metric_fails_open() {
    let env = Env::new();
    let (first, second) = openai_deepseek_combo(&env).await;
    let response = env
        .post(
            "/v1/chat/completions",
            &prefs_body("resilient", json!({"sort":"throughpu"})),
        )
        .await;
    response.assert_status(200);
    assert_eq!(first.count() + second.count(), 1);
}

// go: internal/integration/provider_sort_test.go::TestSortNeverDropsAnUnpricedCandidate
#[tokio::test]
async fn sort_never_drops_unpriced_candidate() {
    let env = Env::new();
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-custom", "custom", "Custom", &upstream, "sk-custom")
        .await;
    let response = env
        .post(
            "/v1/chat/completions",
            &prefs_body("custom/unpriced-model", json!({"sort":"price"})),
        )
        .await;
    response.assert_status(200);
    assert_eq!(upstream.count(), 1);
}
