use serde_json::{Value, json};

use super::*;
use crate::usage::live::testutil::{Reply, client, serve};

fn psd(value: Value) -> Obj {
    value.as_object().cloned().unwrap()
}

// go: internal/handlers/dashboard/usage_kiro_test.go::TestKiroUsageToken
#[test]
fn usage_token_precedence() {
    let api_key = psd(json!({"authMethod": "api_key"}));
    assert_eq!(kiro_usage_token("", "ak-123", &api_key), "ak-123");
    assert_eq!(
        kiro_usage_token("oauth-token", "ak-123", &api_key),
        "ak-123"
    );
    assert_eq!(
        kiro_usage_token(
            "oauth-token",
            "ak-123",
            &psd(json!({"authMethod": "builder-id"}))
        ),
        "oauth-token"
    );
    assert_eq!(kiro_usage_token("", "ak-123", &Obj::new()), "ak-123");
    assert_eq!(kiro_usage_token("", "", &Obj::new()), "");
}

// go: internal/handlers/dashboard/usage_kiro_test.go::TestFetchKiroUsage_NoCredentialIsNotAnAuthRejection
#[tokio::test]
async fn no_credential_is_not_an_auth_rejection() {
    for token in ["", "   "] {
        let res = fetch_kiro_usage(
            &client(),
            &KiroHosts::default(),
            token,
            &psd(json!({"authMethod": "builder-id"})),
        )
        .await;
        assert!(res.quotas.is_empty());
        assert!(
            res.to_response()["quotas"].is_object(),
            "an empty quota map is expected"
        );
        assert_ne!(
            res.message,
            "Kiro quota API rejected the current token. Chat may still work."
        );
    }
}

const POOLING: &str = r#"{
  "nextDateReset": 1796083200,
  "subscriptionInfo": {"subscriptionTitle": "KIRO CREDIT POOLING", "type": "KIRO_POOLING_SEAT"},
  "usageBreakdownList": [
    {"resourceType": "CREDIT", "dimensionType": "NON_POOLED", "currentUsageWithPrecision": 0.59, "usageLimitWithPrecision": null},
    {"resourceType": "CREDIT", "dimensionType": "POOLED", "currentUsageWithPrecision": 101.51, "usageLimitWithPrecision": 84717}
  ]
}"#;

fn parse(raw: &str) -> UsageResult {
    parse_kiro_quota_data(&usage_json(raw.as_bytes()).unwrap())
}

// go: internal/handlers/dashboard/usage_kiro_quota_test.go::TestParseKiroQuotaData_SeparatesPooledFromNonPooled
#[test]
fn separates_pooled_from_non_pooled() {
    let res = parse(POOLING);
    let pooled = &res.quotas["credit_pooled"];
    assert_eq!(pooled["total"].as_f64(), Some(84717.0));
    assert_eq!(pooled["remaining"].as_f64(), Some(84717.0 - 101.51));
    assert_eq!(pooled["unlimited"], false);
    let non_pooled = &res.quotas["credit_non_pooled"];
    assert_eq!(non_pooled["unlimited"], true);
    assert_eq!(non_pooled["remaining"].as_f64(), Some(0.0));
    // The same rows in the other order must classify identically.
    let reversed = parse(
        r#"{"nextDateReset":1796083200,"usageBreakdownList":[
            {"resourceType":"CREDIT","dimensionType":"POOLED","currentUsageWithPrecision":101.51,"usageLimitWithPrecision":84717},
            {"resourceType":"CREDIT","dimensionType":"NON_POOLED","currentUsageWithPrecision":0.59,"usageLimitWithPrecision":null}]}"#,
    );
    assert_eq!(reversed.quotas.len(), res.quotas.len());
    for (name, want) in &res.quotas {
        let got = &reversed.quotas[name];
        for key in ["total", "remaining", "unlimited"] {
            assert_eq!(got[key], want[key], "{name}.{key} differs by row order");
        }
    }
}

// go: internal/handlers/dashboard/usage_kiro_identity_test.go::TestFetchKiroUsageSendsSharedIDEIdentity
#[tokio::test]
async fn sends_shared_ide_identity() {
    let mock = serve(|seen| {
        if seen.method == "POST" {
            Reply::with_body(200, "{}")
        } else {
            Reply::status(500)
        }
    })
    .await;
    let hosts = KiroHosts {
        cw: mock.url.clone(),
        q: mock.url.clone(),
    };
    let access_token = "token-kiro";
    let client_id = "cid-1";
    fetch_kiro_usage(
        &client(),
        &hosts,
        access_token,
        &psd(json!({"authMethod": "builder-id", "clientId": client_id})),
    )
    .await;
    let calls = mock.calls();
    assert!(
        calls.len() >= 2,
        "expected the GET and POST attempts, got {}",
        calls.len()
    );
    let (want_ua, want_amz) = identity_headers(client_id);
    let machine = hex::encode(Sha256::digest(client_id.as_bytes()));
    for seen in &calls[..2] {
        let (ua, amz) = (seen.header("user-agent"), seen.header("x-amz-user-agent"));
        assert_eq!(ua, want_ua, "{}", seen.method);
        assert_eq!(amz, want_amz, "{}", seen.method);
        assert!(
            ua.contains("api/codewhispererruntime#1.0.0 m/N,E KiroIDE-1.4.154-"),
            "{ua}"
        );
        assert!(ua.ends_with(&machine), "{ua}");
        assert!(
            !format!("{ua}{amz}").contains(access_token),
            "identity headers leak the raw credential"
        );
    }
}

#[test]
fn identity_seed_precedence() {
    assert_eq!(
        identity_seed(&psd(json!({"clientId":" c ","profileArn":"p"})), "t"),
        "c"
    );
    assert_eq!(identity_seed(&psd(json!({"profileArn":"p"})), "t"), "p");
    assert_eq!(identity_seed(&Obj::new(), " t "), "t");
    assert_eq!(identity_seed(&Obj::new(), ""), "kiro-anonymous");
}
