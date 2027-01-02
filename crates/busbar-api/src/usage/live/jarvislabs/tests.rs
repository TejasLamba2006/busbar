use super::*;
use crate::usage::live::testutil::{Reply, client, serve};
const SAMPLE: &str = r#"{
  "currency": "INR",
  "all_models": {
    "requests": 739,
    "total_tokens": 104609339,
    "total_cost": "53.681179"
  },
  "data": [{"model": "deepseek-v4.1-flash-1214", "total_cost": "53.680887"}]
}"#;
#[tokio::test]
async fn reports_currency_cost_tokens_and_requests() {
    let mock = serve(|_| Reply::json(SAMPLE)).await;
    let urls = JarvislabsUrls {
        base: mock.url.clone(),
    };
    let res = fetch_jarvislabs_usage(&client(), &urls, " jl-key ", "").await;
    assert_eq!(
        (res.plan.as_str(), res.message.as_str()),
        ("Jarvislabs", "")
    );
    let call = &mock.calls_to("/usage/models")[0];
    assert_eq!(call.header("authorization"), "Bearer jl-key");
    let query = &call.query;
    assert!(query.contains("timezone=UTC"), "{query}");
    assert!(query.contains("limit=100"), "{query}");
    assert!(
        query.contains("start=") && query.contains("end="),
        "{query}"
    );
    let cost = &res.quotas["Cost (INR, 7d)"];
    assert_eq!(cost["unlimited"], true);
    assert_eq!(cost["limitUnknown"], true);
    assert_eq!(cost["currency"], "INR");
    assert!((cost["used"].as_f64().unwrap() - 53.681179).abs() < 1e-9);
    let tokens = &res.quotas["Tokens (7d)"];
    assert_eq!(tokens["used"].as_f64(), Some(104609339.0));
    let requests = &res.quotas["Requests (7d)"];
    assert_eq!(requests["used"].as_f64(), Some(739.0));
}
#[tokio::test]
async fn uses_the_currency_from_the_account() {
    let mock = serve(|_| Reply::json(r#"{"currency":"USD","all_models":{"requests":1,"total_tokens":2,"total_cost":"0.50"}}"#)).await;
    let urls = JarvislabsUrls {
        base: mock.url.clone(),
    };
    let res = fetch_jarvislabs_usage(&client(), &urls, "k", "").await;
    assert!(res.quotas.contains_key("Cost (USD, 7d)"));
    assert_eq!(res.quotas["Cost (USD, 7d)"]["currency"], "USD");
}
#[tokio::test]
async fn compatible_base_url_overrides_the_default() {
    let mock = serve(|_| Reply::json(SAMPLE)).await;
    let res = fetch_jarvislabs_usage(
        &client(),
        &JarvislabsUrls::default(),
        "k",
        &format!("{}/v1/", mock.url),
    )
    .await;
    assert_eq!(res.message, "");
    assert_eq!(mock.calls_to("/v1/usage/models").len(), 1);
    let chat = format!("{}/v1/chat/completions", mock.url);
    let res = fetch_jarvislabs_usage(&client(), &JarvislabsUrls::default(), "k", &chat).await;
    assert_eq!(res.message, "");
    assert_eq!(mock.calls_to("/v1/usage/models").len(), 2);
}

#[tokio::test]
async fn a_missing_total_is_unknown_rather_than_zero() {
    let mock = serve(|_| Reply::json(r#"{"all_models":{"requests":4}}"#)).await;
    let urls = JarvislabsUrls {
        base: mock.url.clone(),
    };
    let res = fetch_jarvislabs_usage(&client(), &urls, "k", "").await;
    assert!(res.quotas["Cost (7d)"]["used"].is_null());
    assert!(res.quotas["Tokens (7d)"]["used"].is_null());
    assert_eq!(res.quotas["Requests (7d)"]["used"].as_f64(), Some(4.0));
}
#[tokio::test]
async fn failures_explain_the_cause() {
    let message = async |reply: fn() -> Reply| {
        let mock = serve(move |_| reply()).await;
        let urls = JarvislabsUrls {
            base: mock.url.clone(),
        };
        fetch_jarvislabs_usage(&client(), &urls, "k", "")
            .await
            .message
    };
    assert_eq!(
        message(|| Reply::status(401)).await,
        "Jarvislabs authentication failed. Check the API key."
    );
    assert!(
        message(|| Reply::status(502))
            .await
            .starts_with("Jarvislabs usage API error (502)")
    );
    assert_eq!(
        message(|| Reply::json("{}")).await,
        "Jarvislabs usage response did not include totals."
    );
    let mock = serve(|_| Reply::with_body(200, "not json")).await;
    let urls = JarvislabsUrls {
        base: mock.url.clone(),
    };
    assert_eq!(
        fetch_jarvislabs_usage(&client(), &urls, "k", "")
            .await
            .message,
        "Jarvislabs usage response was not JSON."
    );
    let none = fetch_jarvislabs_usage(&client(), &JarvislabsUrls::default(), " ", "").await;
    assert_eq!(
        none.message,
        "Jarvislabs API key not available. Add a key to view usage."
    );
}
#[tokio::test]
async fn dispatch_handles_the_catalog_provider_and_its_alias() {
    use crate::usage::live::{Endpoints, fetch_provider_usage};
    let mock = serve(|_| Reply::json(SAMPLE)).await;
    let endpoints = Endpoints {
        jarvislabs: JarvislabsUrls {
            base: mock.url.clone(),
        },
        ..Endpoints::default()
    };
    for provider in ["jarvislabs", "jl"] {
        let res = fetch_provider_usage(
            &client(),
            &endpoints,
            provider,
            &serde_json::json!({"apiKey": "k"}),
        )
        .await
        .expect("dispatched");
        assert_eq!(res.plan, "Jarvislabs", "{provider}");
        assert_eq!(res.message, "", "{provider}");
    }
    assert_eq!(mock.calls_to("/usage/models").len(), 2);
}
#[test]
fn jarvislabs_is_usage_eligible_as_catalog_provider() {
    use crate::providers::usage_eligible::{
        USAGE_APIKEY_PROVIDERS, USAGE_SUPPORTED_PROVIDERS, is_usage_eligible_connection,
    };
    use busbar_db::repo::ProviderConnection;
    assert!(USAGE_SUPPORTED_PROVIDERS.contains(&"jarvislabs"));
    assert!(USAGE_APIKEY_PROVIDERS.contains(&"jarvislabs"));
    let conn = |provider: &str, data: serde_json::Value| -> ProviderConnection {
        serde_json::from_value(serde_json::json!({
            "id": "t", "provider": provider, "authType": "apikey",
            "data": data.to_string(), "createdAt": "", "updatedAt": ""
        }))
        .expect("connection")
    };
    assert!(is_usage_eligible_connection(&conn(
        "jarvislabs",
        serde_json::json!({})
    )));
    assert!(!is_usage_eligible_connection(&conn(
        "openai-compatible-chat-jarvis",
        serde_json::json!({"providerSpecificData": {"baseUrl": "https://models.jarvislabs.net/v1"}})
    )));
}
