//! Go `usage_providers_test.go` and the allowlist tests of the per-provider usage test files.

use busbar_db::repo::ProviderConnection;
use chrono::TimeZone;
use serde_json::json;

use super::*;
use crate::providers::usage_eligible::{
    USAGE_APIKEY_PROVIDERS, USAGE_SUPPORTED_PROVIDERS, is_usage_eligible_connection,
};
use crate::usage::live::testutil::{Reply, client, serve};

fn conn(provider: &str, auth_type: &str) -> ProviderConnection {
    serde_json::from_value(json!({"id": "t", "provider": provider, "authType": auth_type, "createdAt": "", "updatedAt": ""})).expect("connection")
}

fn assert_listed(provider: &str, supported: bool, apikey: bool) {
    assert_eq!(
        USAGE_SUPPORTED_PROVIDERS.contains(&provider),
        supported,
        "{provider} in usageSupportedProviders"
    );
    assert_eq!(
        USAGE_APIKEY_PROVIDERS.contains(&provider),
        apikey,
        "{provider} in usageApikeyProviders"
    );
}

// go: internal/handlers/dashboard/usage_providers_test.go::TestMaskConnectionName
#[test]
fn mask_connection_name() {
    let masked = crate::providers::masked;
    assert_eq!(masked("Work account"), "Work accou***");
    assert_eq!(
        masked("abcdefghijklmnopqrstuvwxyz0123456789ABCD"),
        "abcdefghij***"
    );
    assert_eq!(
        masked("This is a fairly long connection name"),
        "This is a ***"
    );
}

// go: internal/handlers/dashboard/usage_providers_test.go::TestUsageQuotaShape
#[test]
fn usage_quota_shape() {
    let q = usage_quota(25.0, 100.0, "2026-01-01T00:00:00Z");
    assert_eq!(q["remainingPercentage"].as_f64(), Some(75.0));
    assert_eq!(q["resetAt"], "2026-01-01T00:00:00Z");
    assert_eq!(q["unlimited"], false);
}

// go: internal/handlers/dashboard/usage_providers_test.go::TestUsageResetTimeNaiveLocal
#[test]
fn usage_reset_time_naive_local() {
    // Naive datetimes parse in the server-local zone (mirrors JS new Date(str)).
    let got = usage_reset_time(Some(&json!("2026-09-30 23:59:59")));
    let want = chrono::Local
        .with_ymd_and_hms(2026, 9, 30, 23, 59, 59)
        .unwrap()
        .with_timezone(&chrono::Utc)
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string();
    assert_eq!(got, want);
}

// go: internal/handlers/dashboard/usage_providers_test.go::TestIsUsageEligibleConnection
#[test]
fn is_usage_eligible_connection_cases() {
    for (provider, auth_type, want) in [
        ("codex", "oauth", true),
        ("deepseek", "apikey", true),
        // Listed upstream but no live handler in this build: hidden from the Quota Tracker.
        ("kimi", "apikey", false),
        ("kimi", "oauth", false),
        ("trae", "oauth", false),
        ("gemini-web", "apikey", false),
        ("vercel-ai-gateway", "apikey", false),
        ("xiaomi-mimo", "apikey", false),
        ("opencode-go", "apikey", false),
        ("openai", "apikey", false),
        ("deepseek", "apikey", true),
        ("comfyui", "apikey", false),
        ("minimax-code", "mcode-lease", true),
        ("minimax-code-global", "mcode-lease", true),
        ("minimax-code", "oauth", true),
        ("minimax-code-global", "apikey", false),
        // a header-quota preset is eligible even though no usage fetcher knows it (issue #2137)
        ("megaseek", "apikey", true),
    ] {
        assert_eq!(
            is_usage_eligible_connection(&conn(provider, auth_type)),
            want,
            "{provider}/{auth_type}"
        );
    }
}

// go: internal/handlers/dashboard/usage_providers_test.go::TestUsageDo_SendsNonGoUserAgent
#[tokio::test]
async fn usage_do_sends_non_go_user_agent() {
    for (headers, want) in [
        (
            vec![("Authorization", "Bearer k".to_owned())],
            USAGE_USER_AGENT,
        ),
        (
            vec![("User-Agent", "grok_cli_rs/1.2.3".to_owned())],
            "grok_cli_rs/1.2.3",
        ),
    ] {
        let mock = serve(|_| Reply::json("{}")).await;
        usage_get(&client(), &mock.url, &headers)
            .await
            .expect("usage_get");
        let got = mock.calls()[0].header("user-agent");
        assert_eq!(got, want);
        assert!(!got.contains("Go-http-client"), "{got}");
    }
}

// go: internal/handlers/dashboard/usage_autoclaw_test.go::TestAutoclawUsageEligible
#[test]
fn autoclaw_usage_eligible() {
    assert!(
        is_usage_eligible_connection(&conn("autoclaw", "oauth")),
        "autoclaw oauth connection must be usage-eligible"
    );
    assert!(
        !is_usage_eligible_connection(&conn("autoclaw", "apikey")),
        "autoclaw apikey connection must stay ineligible (oauth-only provider)"
    );
}

// go: internal/handlers/dashboard/usage_opencode_zen_test.go::TestOpenCodeZenIsUsageEligibleConnection
#[test]
fn open_code_zen_is_usage_eligible_connection() {
    assert!(
        is_usage_eligible_connection(&conn("opencode-zen", "apikey")),
        "a keyed opencode-zen connection must appear in the quota tracker"
    );
}

// go: internal/handlers/dashboard/usage_synthetic_test.go::TestSyntheticIsUsageEligible
#[test]
fn synthetic_is_usage_eligible() {
    assert_listed("synthetic", true, true);
    assert!(is_usage_eligible_connection(&conn("synthetic", "apikey")));
}

// go: internal/handlers/dashboard/usage_deeprelay_test.go::TestDeepRelayIsUsageEligible
#[test]
fn deep_relay_is_usage_eligible() {
    assert_listed("deeprelay", true, true);
    assert!(is_usage_eligible_connection(&conn("deeprelay", "apikey")));
}

#[test]
fn openrouter_is_usage_eligible() {
    assert_listed("openrouter", true, true);
    assert!(is_usage_eligible_connection(&conn("openrouter", "apikey")));
}

// go: internal/handlers/dashboard/usage_free_pi_test.go::TestFreePiIsUsageEligible
#[test]
fn free_pi_is_usage_eligible() {
    assert_listed("free-pi", true, true);
}

// go: internal/handlers/dashboard/usage_freebuff_test.go::TestFreebuffUsage_RegisteredInSupportedProviders
#[test]
fn freebuff_usage_registered_in_supported_providers() {
    assert_listed("freebuff", true, true);
}

// go: internal/handlers/dashboard/usage_cloudflare_test.go::TestCloudflareAiUsageRegistered
#[tokio::test]
async fn cloudflare_ai_usage_registered() {
    assert_listed("cloudflare-ai", true, true);
    let mock = serve(|_| Reply::json(r#"{"data":{"viewer":{"accounts":[{"aiInferenceAdaptiveGroups":[{"count":3,"sum":{"totalNeurons":120}}]}]}}}"#)).await;
    let endpoints = Endpoints {
        cloudflare: mock.url.clone(),
        ..Endpoints::default()
    };
    let data = json!({"apiKey": "token", "providerSpecificData": {"accountId": "acct"}});
    let res = fetch_provider_usage(&client(), &endpoints, "cloudflare-ai", &data)
        .await
        .expect("fetchProviderUsage handles cloudflare-ai");
    assert_eq!(res.message, "");
    assert!(
        res.quotas.contains_key("neurons"),
        "dispatcher result missing neurons quota: {:?}",
        res.quotas
    );
}

// go: internal/handlers/dashboard/usage_commandcode_test.go::TestCommandCodeGoatIsUsageEligible
#[test]
fn command_code_goat_is_usage_eligible() {
    for id in ["commandcode-goat", "commandcode"] {
        assert_listed(id, true, true);
    }
    for provider in ["commandcode-goat", "cmc-goat", "commandcode", "cmc"] {
        assert!(
            is_usage_eligible_connection(&conn(provider, "apikey")),
            "isUsageEligibleConnection({provider}, apikey)"
        );
    }
}

// go: internal/handlers/dashboard/usage_commandcode_test.go::TestFetchProviderUsage_CommandCodeGoat
#[tokio::test]
async fn fetch_provider_usage_command_code_goat() {
    let mock = serve(|seen| match seen.path.as_str() {
        "/alpha/whoami" => Reply::json(r#"{"org":{"id":"org-1"}}"#),
        "/alpha/billing/credits" => {
            Reply::json(r#"{"credits":{"monthlyCredits":5,"purchasedCredits":0,"freeCredits":0}}"#)
        }
        "/alpha/billing/subscriptions" => Reply::json(r#"{"data":{"planId":"go"}}"#),
        _ => Reply::status(404),
    })
    .await;
    let endpoints = Endpoints {
        command_code: mock.url.clone(),
        ..Endpoints::default()
    };
    for provider in ["commandcode-goat", "cmc-goat"] {
        let res = fetch_provider_usage(&client(), &endpoints, provider, &json!({"apiKey": "k"}))
            .await
            .unwrap_or_else(|| panic!("fetchProviderUsage({provider}) returned ok=false"));
        assert_eq!(res.plan, "Go", "provider {provider}");
    }
}
