//! Go `live_catalog_kiro_identity_test.go` and `live_catalog_kiro_tokentype_test.go`.

use busbar_chat::live_catalog::{Endpoints, resolve};

use crate::{Answer, conn, fixture_with, upstream};

fn kiro_endpoint(url: &str) -> Endpoints {
    Endpoints {
        kiro: Some(format!("{url}/%s")),
        ..Endpoints::default()
    }
}

// go: internal/handlers/chat/live_catalog_kiro_identity_test.go::TestFetchKiroLiveCatalogSendsSharedIDEIdentity
#[tokio::test]
async fn kiro_catalog_sends_the_shared_ide_identity() {
    let up = upstream(|_, _| Answer::json(r#"{"models":[{"modelId":"auto"}]}"#)).await;
    let fixture = fixture_with(kiro_endpoint(&up.url));
    const ACCESS_TOKEN: &str = "token-kiro";
    let row = conn(
        "conn-kiro",
        "kiro",
        &format!(r#"{{"accessToken":"{ACCESS_TOKEN}","providerSpecificData":{{}}}}"#),
    );
    let got = resolve(&fixture.state, &row, "kiro").await;
    assert!(got.is_some_and(|models| !models.is_empty()), "catalog fetch returned no models");

    let (want_ua, want_amz_ua) = busbar_executor::kiro_identity_headers(ACCESS_TOKEN, "runtime");
    let seen = up.last();
    assert_eq!(seen.header("user-agent"), want_ua);
    assert_eq!(seen.header("x-amz-user-agent"), want_amz_ua);
    assert!(
        want_ua.contains("api/codewhispererruntime#1.0.0 m/N,E KiroIDE-1.4.154-"),
        "User-Agent must name the runtime SDK client and KiroIDE-1.4.154: {want_ua}"
    );
    assert!(
        want_ua.ends_with(&busbar_executor::kiro_machine_id(ACCESS_TOKEN)),
        "User-Agent must end in the sha256 machine id of the account seed"
    );
    assert!(
        !format!("{}{}", seen.header("user-agent"), seen.header("x-amz-user-agent"))
            .contains(ACCESS_TOKEN),
        "identity headers leak the raw credential"
    );
}

// go: internal/handlers/chat/live_catalog_kiro_tokentype_test.go::TestFetchKiroLiveCatalogSendsTokenTypeAndEffectiveProfileArn
#[tokio::test]
async fn kiro_catalog_announces_the_token_type_and_drops_foreign_arns() {
    const FOREIGN: &str = "arn:aws:codewhisperer:us-east-1:999:profile/FOREIGN";
    // (case, authMethod, stored profileArn, wanted TokenType, wanted profileArn query)
    let cases = [
        ("api key announces API_KEY and sends no stored ARN", "api_key", FOREIGN, "API_KEY", ""),
        ("external IdP announces EXTERNAL_IDP", "external_idp", "", "EXTERNAL_IDP", ""),
        ("IdP sends no TokenType but drops the stored ARN too", "idc", FOREIGN, "", ""),
        ("builder id sends no TokenType and no ARN", "builder-id", "", "", ""),
    ];
    for (name, auth_method, profile_arn, want_token_type, want_profile_arn) in cases {
        let up = upstream(|_, _| {
            Answer::json(
                r#"{"models":[{"modelId":"auto","modelName":"Auto","tokenLimits":{"maxInputTokens":300000}}]}"#,
            )
        })
        .await;
        let fixture = fixture_with(kiro_endpoint(&up.url));
        let mut psd = serde_json::Map::new();
        psd.insert("authMethod".into(), auth_method.into());
        if !profile_arn.is_empty() {
            psd.insert("profileArn".into(), profile_arn.into());
        }
        let data = serde_json::json!({"accessToken": "token-kiro", "providerSpecificData": psd});
        let row = conn("conn-kiro", "kiro", &data.to_string());
        let got = resolve(&fixture.state, &row, "kiro").await;
        assert!(got.is_some_and(|models| !models.is_empty()), "{name}: no models");

        let seen = up.last();
        assert_eq!(seen.header("tokentype"), want_token_type, "{name}");
        let sent_arn = url::form_urlencoded::parse(seen.query.as_bytes())
            .find(|(key, _)| key == "profileArn")
            .map(|(_, value)| value.into_owned())
            .unwrap_or_default();
        assert_eq!(sent_arn, want_profile_arn, "{name}");
    }
}

// go: internal/handlers/chat/live_catalog_kiro_tokentype_test.go::TestFetchKiroLiveCatalogKeepsExplicitProfileArn
#[tokio::test]
async fn kiro_catalog_keeps_an_explicit_profile_arn() {
    const ARN: &str = "arn:aws:codewhisperer:eu-central-1:123456789012:profile/ABC";
    let up = upstream(|_, _| Answer::json(r#"{"models":[{"modelId":"auto"}]}"#)).await;
    let fixture = fixture_with(kiro_endpoint(&up.url));
    let data = serde_json::json!({"accessToken": "token-kiro", "providerSpecificData": {"profileArn": ARN}});
    let row = conn("conn-kiro", "kiro", &data.to_string());
    let _ = resolve(&fixture.state, &row, "kiro").await;

    let seen = up.last();
    let sent_arn = url::form_urlencoded::parse(seen.query.as_bytes())
        .find(|(key, _)| key == "profileArn")
        .map(|(_, value)| value.into_owned());
    assert_eq!(sent_arn.as_deref(), Some(ARN));
    assert!(seen.path.starts_with("/eu-central-1/"), "the named region is queried: {}", seen.path);
}
