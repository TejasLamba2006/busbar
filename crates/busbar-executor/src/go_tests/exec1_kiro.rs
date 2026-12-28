//! Ports of `internal/proxy/grokcli_kiro_test.go` and `kiro_clean_test.go`.

use busbar_core::ClientFormat;
use busbar_providers::registry::ProviderFormat;
use serde_json::{Value, json};
use sha2::Digest as _;

use super::{exec::exec, support::mock_fixed};
use crate::{
    Executor,
    providers::kiro::{IDE_VERSION, KiroExecutor, normalize, request},
};

pub(crate) fn kiro_request_for_identity(conn: Value, access: &str) -> crate::ExecRequest {
    let mut req = kiro_request("", conn);
    req.credential = access.to_owned();
    req
}

fn kiro_request(url: &str, conn: Value) -> crate::ExecRequest {
    let mut req = exec(
        "kiro",
        "claude-sonnet-4.5",
        url,
        ProviderFormat::OpenAi,
        ClientFormat::Chat,
        json!({"model":"claude-sonnet-4.5","messages":[{"role":"user","content":"hi"}]}),
        false,
    );
    req.credential = "token".into();
    for (key, value) in conn.as_object().expect("object") {
        req.conn_data.insert(key.clone(), value.clone());
    }
    req
}

fn endpoints(conn: Value) -> Vec<String> {
    request::endpoints(&kiro_request("", conn))
}

fn sha256_hex(seed: &str) -> String {
    format!("{:x}", sha2::Sha256::digest(seed.as_bytes()))
}

// go: internal/proxy/grokcli_kiro_test.go::TestKiroEndpointsOrdering
#[test]
fn kiro_endpoints_ordering() {
    let got = endpoints(json!({}));
    assert_eq!(got.len(), 3, "{got:?}");
    assert!(got[0].contains("://q."), "q surface first, got {}", got[0]);
    assert!(
        got[1].contains("://codewhisperer."),
        "codewhisperer second, got {}",
        got[1]
    );
    assert!(
        got[2].contains("kiro.dev"),
        "the Kiro IDE gateway last, got {}",
        got[2]
    );

    let got = endpoints(json!({"region":"eu-central-1"}));
    assert!(
        got[0].contains("q.eu-central-1.amazonaws.com"),
        "{}",
        got[0]
    );
    assert!(
        got[1].contains("codewhisperer.us-east-1.amazonaws.com"),
        "codewhisperer serves only us-east-1: {}",
        got[1]
    );

    let got = endpoints(json!({"region":"ap-southeast-1"}));
    assert!(got[0].contains("q.us-east-1.amazonaws.com"), "{}", got[0]);
    assert!(
        got[1].contains("codewhisperer.us-east-1.amazonaws.com"),
        "{}",
        got[1]
    );

    for url in endpoints(json!({"region":"x.attacker.tld#"})) {
        assert!(
            !url.contains("attacker"),
            "hostile region leaked into endpoint {url}"
        );
    }

    let mirror = endpoints(json!({"baseUrl":"https://mirror.internal/kiro"}));
    assert_eq!(
        mirror,
        ["https://mirror.internal/kiro"],
        "a configured non-amazon mirror is the only endpoint"
    );
}

// go: internal/proxy/grokcli_kiro_test.go::TestKiroTokenType
#[test]
fn kiro_token_type() {
    for (auth_method, want) in [
        ("api_key", Some("API_KEY")),
        ("external_idp", Some("EXTERNAL_IDP")),
        ("imported", None),
        ("builder-id", None),
        ("", None),
    ] {
        let req = kiro_request("", json!({"authMethod": auth_method}));
        let headers = request::headers(
            &req,
            &json!({}),
            "https://q.us-east-1.amazonaws.com/generateAssistantResponse",
        )
        .expect("headers");
        assert_eq!(
            headers
                .get("tokentype")
                .and_then(|value| value.to_str().ok()),
            want,
            "authMethod {auth_method:?}"
        );
    }
}

// go: internal/proxy/grokcli_kiro_test.go::TestForwardKiro_RotatesOn429BeforeReturning
#[tokio::test]
async fn forward_kiro_rotates_on_429_before_returning() {
    let surfaces = [
        mock_fixed(429, "").await,
        mock_fixed(429, "").await,
        mock_fixed(429, "").await,
    ];
    let urls: Vec<String> = surfaces.iter().map(|surface| surface.url.clone()).collect();
    let req = kiro_request(&urls[0], json!({}));
    let client = reqwest::Client::new();
    let response = request::send_with_fallback(&req, &json!({}), &urls, &client, b"{}")
        .await
        .expect("the last surface's answer is reported");
    assert_eq!(response.status().as_u16(), 429);
    for (index, surface) in surfaces.iter().enumerate() {
        assert_eq!(
            surface.hits(),
            1,
            "surface {index} must be tried exactly once, in order"
        );
    }
}

// go: internal/proxy/grokcli_kiro_test.go::TestKiroIdentity_FingerprintAndMachineID
// go: internal/proxy/kiroidentity/kiroidentity_test.go::TestMachineIDStableAndDistinct
#[test]
fn kiro_identity_fingerprint_and_machine_id() {
    let stable = request::machine_id(&kiro_request("", json!({"clientId":"same-seed"})));
    let same = request::machine_id(&kiro_request("", json!({"clientId":"same-seed"})));
    let other = request::machine_id(&kiro_request("", json!({"clientId":"other-seed"})));
    assert_eq!(stable, same);
    assert_eq!(stable.len(), 64);
    assert_ne!(stable, other);
    let id1 = request::machine_id(&kiro_request("", json!({"clientId":"client-12345"})));
    let mut rotated = kiro_request("", json!({"clientId":"client-12345"}));
    rotated.credential = "different-token".into();
    assert_eq!(
        id1,
        request::machine_id(&rotated),
        "machine ID must be stable across token refreshes"
    );
    assert_eq!(id1.len(), 64, "expected a 64-hex sha256 machine ID: {id1}");

    let req = kiro_request("", json!({"clientId":"client-test"}));
    let headers = request::headers(
        &req,
        &json!({}),
        "https://q.us-east-1.amazonaws.com/generateAssistantResponse",
    )
    .expect("headers");
    let suffix = format!("KiroIDE-{IDE_VERSION}-{}", request::machine_id(&req));
    let ua = headers["user-agent"].to_str().unwrap();
    assert!(
        ua.ends_with(&suffix),
        "User-Agent must end with {suffix:?}, got {ua:?}"
    );
    assert!(
        ua.contains("api/codewhispererstreaming#1.0.0"),
        "User-Agent missing the streaming surface, got {ua:?}"
    );
    assert_eq!(
        headers["x-amz-user-agent"].to_str().unwrap(),
        format!("aws-sdk-js/1.0.0 {suffix}")
    );
}

// go: internal/proxy/grokcli_kiro_test.go::TestForwardKiro_TargetAndProfileArn
#[tokio::test]
async fn forward_kiro_target_and_profile_arn() {
    let upstream = mock_fixed(200, "").await;
    let mut req = kiro_request(
        &upstream.url,
        json!({"authMethod":"builder-id","clientId":"test-client-id","baseUrl": upstream.url}),
    );
    req.credential = "sso-token".into();
    let _ = KiroExecutor.execute(req).await;
    let seen = upstream
        .requests()
        .pop()
        .expect("the mirror received the request");
    assert_eq!(
        seen.header("x-amz-target"),
        "",
        "X-Amz-Target must not be sent for non-codewhisperer endpoints"
    );
    assert_eq!(
        seen.header("x-amzn-codewhisperer-profile-arn"),
        normalize::profile_arn(&kiro_request("", json!({"authMethod":"builder-id"})))
    );
    assert!(
        seen.header("x-amzn-codewhisperer-profile-arn")
            .starts_with("arn:aws:codewhisperer:"),
        "{}",
        seen.header("x-amzn-codewhisperer-profile-arn")
    );
    assert!(
        seen.header("user-agent")
            .contains(&format!("KiroIDE-{IDE_VERSION}")),
        "{}",
        seen.header("user-agent")
    );
}

// go: internal/proxy/grokcli_kiro_test.go::TestKiroMachineIDRefreshSeedPrecedence
// go: internal/proxy/kiroidentity/kiroidentity_test.go::TestSeedPrecedence
#[test]
fn kiro_machine_id_refresh_seed_precedence() {
    let cases = [
        (json!({"clientId":"cid","refreshToken":"rt","profileArn":"arn","apiKey":"key"}), "at", "cid"),
        (json!({"refreshToken":"rt","profileArn":"arn","apiKey":"key"}), "at", "rt"),
        (json!({"profileArn":"arn","apiKey":"key"}), "at", "arn"),
        (json!({"apiKey":"key"}), "at", "key"),
        (json!({}), "at", "at"),
        (json!({}), "", "kiro-anonymous"),
        (json!({"clientId":"  ","refreshToken":"rt"}), "at", "rt"),
    ];
    for (data, access, seed) in cases {
        let mut req = kiro_request("", data);
        req.credential = access.into();
        assert_eq!(request::machine_id(&req), sha256_hex(seed), "{seed}");
    }
}

// go: internal/proxy/kiro_clean_test.go::TestCleanKiroBody_ToolResultsPlaceholder
#[test]
fn clean_kiro_body_tool_results_placeholder() {
    let mut with_tools = json!({"userInputMessage":{"content":"","userInputMessageContext":{"toolResults":[{"toolUseId":"call_1","status":"success"}]}}});
    normalize::clean_body(&mut with_tools);
    assert_eq!(
        with_tools["userInputMessage"]["content"],
        "Tool results provided."
    );

    let mut empty = json!({"userInputMessage":{"content":"   "}});
    normalize::clean_body(&mut empty);
    assert_eq!(empty["userInputMessage"]["content"], "continue");

    let mut real = json!({"userInputMessage":{"content":"Hello Kiro!"}});
    normalize::clean_body(&mut real);
    assert_eq!(real["userInputMessage"]["content"], "Hello Kiro!");
}
