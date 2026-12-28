use http::{HeaderMap, HeaderValue, header};
use busbar_core::{Error, Result};
use serde_json::Value;
use sha2::Digest as _;

use super::normalize;
use crate::ExecRequest;

pub(crate) async fn send_with_fallback(
    req: &ExecRequest,
    body: &Value,
    endpoints: &[String],
    client: &impl crate::relay::Dial,
    payload: &[u8],
) -> Result<reqwest::Response> {
    let mut last_error = None;
    for (index, endpoint) in endpoints.iter().enumerate() {
        let request = client
            .post(endpoint)
            .headers(headers(req, body, endpoint)?)
            .body(payload.to_vec());
        match request.send().await {
            // Go ForwardKiro: DoRequest turns every non-200 into an error, so any refusal (an expired
            // token, a retired path, a 429 on one surface) moves on to the next gateway and only the
            // last surface's answer is reported.
            Ok(response) if !response.status().is_success() && index + 1 < endpoints.len() => {
                continue;
            }
            Ok(response) => return Ok(response),
            Err(error) if index + 1 < endpoints.len() => last_error = Some(error.to_string()),
            Err(error) => return Err(Error::Transport(error.to_string())),
        }
    }
    Err(Error::Transport(last_error.unwrap_or_else(|| {
        "Kiro endpoint fallback exhausted".into()
    })))
}

pub(crate) fn endpoints(req: &ExecRequest) -> Vec<String> {
    let region = req
        .conn_data
        .get("region")
        .and_then(Value::as_str)
        .unwrap_or("us-east-1")
        .trim();
    if let Some(base) = req
        .conn_data
        .get("baseUrl")
        .and_then(Value::as_str)
        .filter(|base| !base.trim().is_empty())
    {
        let base = base.trim();
        if !base.contains("amazonaws.com") {
            return vec![base.to_owned()];
        }
        return vec![
            regionalize_aws(base, region),
            "https://codewhisperer.us-east-1.amazonaws.com/generateAssistantResponse".into(),
            format!(
                "https://runtime.{}.kiro.dev/generateAssistantResponse",
                runtime_region(region)
            ),
        ];
    }
    let q = if super::AWS_REGIONS.contains(&region) {
        region
    } else {
        "us-east-1"
    };
    let runtime = runtime_region(region);
    vec![
        format!("https://q.{q}.amazonaws.com/generateAssistantResponse"),
        "https://codewhisperer.us-east-1.amazonaws.com/generateAssistantResponse".into(),
        format!("https://runtime.{runtime}.kiro.dev/generateAssistantResponse"),
    ]
}

fn runtime_region(region: &str) -> &str {
    if super::RUNTIME_REGIONS.contains(&region) {
        region
    } else {
        "us-east-1"
    }
}

fn regionalize_aws(endpoint: &str, region: &str) -> String {
    let Some((scheme, rest)) = endpoint.split_once("://") else {
        return endpoint.into();
    };
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let Some(service) = host.split('.').next() else {
        return endpoint.into();
    };
    let supports = match service {
        "q" => super::AWS_REGIONS.contains(&region),
        "runtime" => super::RUNTIME_REGIONS.contains(&region),
        "codewhisperer" => region == "us-east-1",
        _ => false,
    };
    if !host.ends_with("amazonaws.com") || !supports {
        return endpoint.into();
    }
    format!("{scheme}://{service}.{region}.amazonaws.com/{path}")
}

pub(crate) fn identity_headers(seed: &str, client: &str) -> (String, String) {
    let seed_hash = machine_id_from_seed(seed);
    let (api, metrics) = if client == "streaming" {
        ("codewhispererstreaming", "E")
    } else {
        ("codewhispererruntime", "N,E")
    };
    let identity = format!("KiroIDE-{}-{seed_hash}", super::IDE_VERSION);
    (
        format!("aws-sdk-js/1.0.0 ua/2.1 os/windows#10.0.26200 lang/js md/nodejs#22.21.1 api/{api}#1.0.0 m/{metrics} {identity}"),
        format!("aws-sdk-js/1.0.0 {identity}"),
    )
}

pub(crate) fn headers(req: &ExecRequest, body: &Value, endpoint: &str) -> Result<HeaderMap> {
    // Inference always presents the streaming SDK identity (Go `kiroServiceUserAgent`).
    let (ua, amz_ua) = identity_headers(machine_id_seed(req), "streaming");
    let mut headers = HeaderMap::new();
    for (name, value) in [
        ("accept", "application/vnd.amazon.eventstream"),
        ("amz-sdk-request", "attempt=1; max=3"),
        ("x-amzn-kiro-agent-mode", "spec"),
        ("x-amzn-codewhisperer-machine-id", "kiro-desktop"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    headers.insert(
        "amz-sdk-invocation-id",
        header_value(&uuid::Uuid::new_v4().to_string())?,
    );
    headers.insert(header::USER_AGENT, header_value(&ua)?);
    headers.insert("x-amz-user-agent", header_value(&amz_ua)?);
    if !req.credential.is_empty() {
        headers.insert(
            header::AUTHORIZATION,
            header_value(&format!("Bearer {}", req.credential))?,
        );
        headers.insert("x-amz-sso-bearer", header_value(&req.credential)?);
    }
    let method = req
        .conn_data
        .get("authMethod")
        .and_then(Value::as_str)
        .unwrap_or("");
    if let Some(value) = match method {
        "api_key" => Some("API_KEY"),
        "external_idp" => Some("EXTERNAL_IDP"),
        _ => None,
    } {
        headers.insert("TokenType", HeaderValue::from_static(value));
    }
    let arn = normalize::profile_arn(req);
    let method = req
        .conn_data
        .get("authMethod")
        .and_then(Value::as_str)
        .unwrap_or("");
    let account_bound = matches!(method, "api_key" | "idc" | "external_idp");
    if let Some(arn) = body
        .pointer(
            "/conversationState/currentMessage/userInputMessage/userInputMessageContext/profileArn",
        )
        .and_then(Value::as_str)
        .filter(|arn| !arn.is_empty())
        .filter(|_| !account_bound)
        .or_else(|| (!arn.is_empty()).then_some(arn.as_str()))
    {
        headers.insert("x-amzn-codewhisperer-profile-arn", header_value(arn)?);
    }
    if endpoint.contains("codewhisperer.") {
        headers.insert(
            "x-amz-target",
            HeaderValue::from_static(
                "AmazonCodeWhispererStreamingService.GenerateAssistantResponse",
            ),
        );
    }
    for (name, value) in &req.upstream.headers {
        headers.insert(
            http::header::HeaderName::from_bytes(name.as_bytes())
                .map_err(|error| Error::bad_request(error.to_string()))?,
            header_value(value)?,
        );
    }
    Ok(headers)
}
/// Go `kiroidentity.Seed` + `MachineID`: sha256 of clientId > refreshToken > profileArn > apiKey >
/// access token > anonymous, so a rotating token keeps the same machine id.
#[cfg(test)]
pub(crate) fn machine_id(req: &ExecRequest) -> String {
    format!("{:x}", sha2::Sha256::digest(machine_id_seed(req).as_bytes()))
}

fn machine_id_seed(req: &ExecRequest) -> &str {
    ["clientId", "refreshToken", "profileArn", "apiKey"]
        .into_iter()
        .find_map(|key| {
            req.conn_data
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
        })
        .or_else(|| Some(req.credential.trim()).filter(|token| !token.is_empty()))
        .unwrap_or("kiro-anonymous")
}

pub(crate) fn machine_id_from_seed(seed: &str) -> String {
    format!("{:x}", sha2::Sha256::digest(seed.as_bytes()))
}

fn header_value(value: &str) -> Result<HeaderValue> {
    HeaderValue::from_str(value).map_err(|error| Error::bad_request(error.to_string()))
}

#[cfg(test)]
mod identity_tests {
    use super::*;
    use serde_json::json;

    // go: internal/proxy/kiroidentity/kiroidentity_test.go::TestIDEVersion
    #[test]
    fn ide_version_matches_go_client_floor() {
        assert_eq!(super::super::IDE_VERSION, "1.4.154");
    }

    // go: internal/proxy/kiroidentity/kiroidentity_test.go::TestHeadersExact
    #[test]
    fn identity_headers_match_go_exact_strings() {
        let id = machine_id_from_seed("test-seed");
        let suffix = format!("KiroIDE-1.4.154-{id}");
        assert_eq!(identity_headers("test-seed", "streaming"), (
            format!("aws-sdk-js/1.0.0 ua/2.1 os/windows#10.0.26200 lang/js md/nodejs#22.21.1 api/codewhispererstreaming#1.0.0 m/E {suffix}"),
            format!("aws-sdk-js/1.0.0 {suffix}"),
        ));
        assert_eq!(identity_headers("test-seed", "runtime"), (
            format!("aws-sdk-js/1.0.0 ua/2.1 os/windows#10.0.26200 lang/js md/nodejs#22.21.1 api/codewhispererruntime#1.0.0 m/N,E {suffix}"),
            format!("aws-sdk-js/1.0.0 {suffix}"),
        ));
    }

    // go: internal/proxy/kiroidentity/kiroidentity_test.go::TestHeadersCarryVersionForAnyClient
    #[test]
    fn unknown_identity_client_uses_runtime_fingerprint() {
        let (ua, amz) = identity_headers("seed", "unknown-client");
        assert!(ua.contains("api/codewhispererruntime#1.0.0 m/N,E KiroIDE-1.4.154-"));
        assert!(amz.contains("KiroIDE-1.4.154-"));
    }

    // go: internal/proxy/kiroidentity/kiroidentity_test.go::TestSeedPrecedence
    #[test]
    fn identity_seed_precedence() {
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
            let req = crate::go_tests::exec1_kiro::kiro_request_for_identity(data, access);
            assert_eq!(machine_id(&req), machine_id_from_seed(seed), "{seed}");
        }
    }

    // go: internal/proxy/kiroidentity/kiroidentity_test.go::TestMachineIDStableAndDistinct
    #[test]
    fn machine_id_is_stable_and_distinct() {
        let first = machine_id_from_seed("same-seed");
        assert_eq!(first, machine_id_from_seed("same-seed"));
        assert_eq!(first.len(), 64);
        assert_ne!(first, machine_id_from_seed("other-seed"));
    }
}
