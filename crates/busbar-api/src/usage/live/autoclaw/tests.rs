use serde_json::json;

use super::*;
use crate::usage::live::testutil::{Mock, Reply, client, serve};

async fn autoclaw_server() -> Mock {
    serve(|seen| match seen.path.as_str() {
        "/agent-assetmgr/api/v2/wallets" => {
            assert!(!seen.header("x-auth-sign").is_empty(), "wallets: missing X-Auth-Sign");
            assert!(seen.header("authorization").starts_with("Bearer "), "wallets: Authorization must be Bearer");
            Reply::json(r#"{"code":0,"msg":"SUCCESS","data":{"total_balance":1464,"wallets":[
                {"public_wallet_type":"reward","display_name":"Reward Points","balance":0,"balance_view":"0","display":false,"priority":10},
                {"public_wallet_type":"daily","display_name":"Daily Points","balance":0,"balance_view":"0","display":false,"priority":20},
                {"public_wallet_type":"subscription","display_name":"Subscription Points","balance":0,"balance_view":"0","display":false,"priority":30}
            ]}}"#)
        }
        "/agent-assetmgr/api/v1/wallet-instances" => Reply::json(r#"{"code":0,"msg":"SUCCESS","data":{"total_balance":1464,"wallet_instances":[
            {"wallet_type":"earned","wallet_scope":"campaign","public_wallet_type":"reward","balance":1464,"display":true,"status":"active","effective_at":"2026-12-07T15:17:03+08:00"},
            {"wallet_type":"earned","wallet_scope":"long_term","public_wallet_type":"reward","balance":0,"display":true,"status":"active","effective_at":"2026-12-04T17:21:12+08:00"}
        ]}}"#),
        "/agent-assetmgr/api/v1/ledgers_std" => Reply::json(r#"{"code":0,"msg":"SUCCESS","data":{"entries":[
            {"amount":-1,"description":"AutoClaw Auto model usage"},
            {"amount":1500,"description":"New-user credits (Day 4/7) +1500"},
            {"amount":10000,"description":"New-user credits (Day 1/7) +10000"}
        ]}}"#),
        _ => Reply::status(404),
    })
    .await
}

// go: internal/handlers/dashboard/usage_autoclaw_test.go::TestFetchAutoclawUsageRows
#[tokio::test]
async fn fetch_autoclaw_usage_rows() {
    let mock = autoclaw_server().await;
    let res = fetch_autoclaw_usage(&client(), &mock.url, "Bearer tok-test", "dev-1", "").await;
    assert_eq!(res.message, "");
    assert_eq!(res.plan, "AutoClaw (Day 4/7)");
    assert_eq!(
        res.quotas.len(),
        3,
        "reward, daily, subscription: {:?}",
        res.quotas
    );
    let daily = &res.quotas["Daily Points"];
    assert_eq!(daily["isCreditBalance"], true);
    assert_eq!(daily["currency"], "credits");
    assert_eq!(daily["remaining"].as_f64(), Some(0.0));
    assert_eq!(
        res.quotas["Reward Points"]["resetAt"],
        "2026-12-07T15:17:03+08:00"
    );
    assert_eq!(res.extra["campaignDay"], "Day 4/7");
}

// go: internal/handlers/dashboard/usage_autoclaw_test.go::TestFetchAutoclawUsageAuthAndEmpty
#[tokio::test]
async fn fetch_autoclaw_usage_auth_and_empty() {
    let mock =
        serve(|_| Reply::with_body(401, r#"{"code":410000,"msg":"Invalid access token"}"#)).await;
    let res = fetch_autoclaw_usage(&client(), &mock.url, "Bearer tok", "dev-1", "").await;
    assert!(res.bare && res.message.contains("re-authorize"), "{res:?}");

    let res = fetch_autoclaw_usage(&client(), &mock.url, "  ", "dev-1", "").await;
    assert!(
        res.bare && res.message.contains("no access token"),
        "{res:?}"
    );
    assert_eq!(
        mock.calls().len(),
        1,
        "an empty token never reaches the network"
    );
}

// go: internal/handlers/dashboard/usage_autoclaw_test.go::TestFetchProviderUsageDispatchesAutoclaw
#[tokio::test]
async fn fetch_provider_usage_dispatches_autoclaw() {
    let mock = autoclaw_server().await;
    let endpoints = crate::usage::live::Endpoints {
        autoclaw: mock.url.clone(),
        ..Default::default()
    };
    let data = json!({
        "accessToken": "Bearer tok-test",
        "apiKey": "refresh-tok|dev-1|appkey",
        "providerSpecificData": {"deviceId": "dev-1"},
    });
    let res = crate::usage::live::fetch_provider_usage(&client(), &endpoints, "autoclaw", &data)
        .await
        .expect("autoclaw handled");
    assert!(!res.quotas.is_empty());
    // the stored app key signs the request, not the built-in one
    let ts = mock.calls_to("/agent-assetmgr/api/v2/wallets")[0].header("x-auth-timestamp");
    assert_eq!(
        mock.calls_to("/agent-assetmgr/api/v2/wallets")[0].header("x-auth-sign"),
        sign(&ts, "appkey")
    );
    // every row round-trips through the frontend default parser shape
    let response = res.to_response();
    let quotas = response["quotas"].as_object().expect("quotas");
    assert!(!quotas.is_empty());
    for (name, row) in quotas {
        assert_eq!(row["isCreditBalance"], true, "row {name:?}: {row}");
    }
}

// go: internal/handlers/dashboard/usage_autoclaw_test.go::TestAutoclawSplitCredential
#[test]
fn autoclaw_split_credential() {
    assert_eq!(
        split_credential("refresh-tok|dev-9|appkey-9"),
        ("refresh-tok".into(), "dev-9".into(), "appkey-9".into())
    );
    assert_eq!(
        split_credential("only-refresh"),
        ("only-refresh".into(), String::new(), String::new())
    );
}
