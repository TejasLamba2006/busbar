use serde_json::json;

use super::*;
use crate::usage::live::testutil::{Reply, client, serve};

// go: internal/handlers/dashboard/usage_ollama_qoder_test.go::TestFetchQoderUsage_ExpiredTokenSaysReauthorize
#[tokio::test]
async fn expired_token_says_reauthorize() {
    for status in [401, 403] {
        let mock = serve(move |_| Reply::with_body(status, "{}")).await;
        let res = fetch_qoder_usage_at(&client(), "dead-token", &mock.url).await;
        assert_eq!(
            res.message,
            "Qoder authentication expired. Please re-authorize this connection."
        );
        assert_eq!(res.plan, "Qoder");
        assert!(
            res.bare,
            "a bare result keeps an empty table from rendering"
        );
    }
}

// go: internal/handlers/dashboard/usage_ollama_qoder_test.go::TestFetchQoderUsage_NonAuthStatusKeepsStatusMessage
#[tokio::test]
async fn non_auth_status_keeps_status_message() {
    let mock = serve(|_| Reply::with_body(429, "{}")).await;
    let res = fetch_qoder_usage_at(&client(), "tok", &mock.url).await;
    assert_eq!(res.message, "Qoder connected. Usage fetch returned 429.");
}

// go: internal/handlers/dashboard/usage_ollama_qoder_test.go::TestFetchQoderUsage_ParsesAddOnQuota
#[tokio::test]
async fn parses_add_on_quota() {
    let mock = serve(|_| {
        Reply::json(
            r#"{"userQuota":{"total":1000,"used":200,"remaining":800,"unit":"credits"},
                "orgResourcePackage":{"total":5000,"used":1000,"remaining":4000,"unit":"credits"},
                "addOnQuota":{"total":2200,"used":150,"remaining":2050,"unit":"credits","detailUrl":"https://qoder.sh/user/wallet"},
                "totalUsagePercentage":25,"isQuotaExceeded":false}"#,
        )
    })
    .await;
    let res = fetch_qoder_usage_at(&client(), "valid-token", &mock.url).await;
    assert_eq!(res.message, "");
    let add_on = &res.quotas["addOn"];
    assert_eq!(add_on["total"].as_f64(), Some(2200.0));
    assert_eq!(add_on["used"].as_f64(), Some(150.0));
    assert_eq!(add_on["remaining"].as_f64(), Some(2050.0));
    assert_eq!(add_on["unit"], "credits");
    assert_eq!(add_on["detailUrl"], "https://qoder.sh/user/wallet");
    assert_eq!(res.extra["isQuotaExceeded"], false);
}

// go: internal/handlers/dashboard/usage_ollama_qoder_test.go::TestFetchQoderUsage_OmittedAddOnQuotaWhenZero
#[tokio::test]
async fn omitted_add_on_quota_when_zero() {
    let mock = serve(|_| {
        Reply::json(
            r#"{"userQuota":{"total":1000,"used":200,"remaining":800,"unit":"credits"},
                "orgResourcePackage":{"total":5000,"used":1000,"remaining":4000,"unit":"credits"},
                "addOnQuota":{"total":0,"used":0,"remaining":0}}"#,
        )
    })
    .await;
    let res = fetch_qoder_usage_at(&client(), "valid-token", &mock.url).await;
    assert!(!res.quotas.contains_key("addOn"), "{:?}", res.quotas);
}

// go: internal/handlers/dashboard/usage_qoder_team_test.go::TestFetchProviderUsage_QoderTeamDispatchesToQoderUsage
#[tokio::test]
async fn qoder_team_reads_the_user_quota() {
    let mock = serve(|_| {
        Reply::json(r#"{"userQuota":{"total":100,"used":10,"remaining":90,"unit":"credits"}}"#)
    })
    .await;
    let res = fetch_qoder_usage_at(&client(), "dt-team", &mock.url).await;
    assert_eq!(res.message, "");
    assert!(res.quotas.contains_key("user"));
    let endpoints = crate::usage::live::Endpoints {
        qoder_cn: mock.url.clone(),
        ..Default::default()
    };
    let dispatched = crate::usage::live::fetch_provider_usage(
        &client(),
        &endpoints,
        "qoder-team",
        &json!({"accessToken": "dt-team"}),
    )
    .await
    .expect("qoder-team handled");
    assert!(
        dispatched.quotas.contains_key("user"),
        "a Teams row must not fall through to the intl default"
    );
}
