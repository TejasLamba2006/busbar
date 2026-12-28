//! Vertex AI executor (`vertex` Gemini lane and `vertex-partner` OpenAI-compatible lane).
//! Port of `internal/proxy/executor/vertex.go`.
//!
//! Two auth shapes reach the host and put the credential in different places: a Service
//! Account JSON key (or a `gcloud` ADC credential) in the API-key field mints a Bearer
//! token, while a raw API key rides in the query string and never in a header.

use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::Engine as _;
use busbar_core::{Error, Result};
use busbar_providers::registry::{AuthScheme, ProviderFormat};
use parking_lot::Mutex;
use rsa::pkcs1::DecodeRsaPrivateKey;
use rsa::pkcs1v15::SigningKey;
use rsa::pkcs8::DecodePrivateKey;
use rsa::signature::{SignatureEncoding, Signer};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::{
    ExecRequest, ExecResponse, Executor,
    executors::{GeminiExecutor, OpenAiExecutor},
    model_path::model_url_segment,
    shared_http_pool,
};

const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const CLOUD_SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";
const DEFAULT_BASE: &str = "https://aiplatform.googleapis.com";
/// Path version every existing connection expects; `vertexApiVersion` opts into v1beta1
/// (Imagen, newer Gemini features).
const DEFAULT_API_VERSION: &str = "v1";
/// Re-mint slightly before expiry so a request never carries a token that dies in flight.
const TOKEN_SKEW: Duration = Duration::from_secs(5 * 60);

pub struct VertexExecutor;

/// Subset of a GCP service-account key needed to mint a token.
#[derive(Debug, Deserialize)]
struct ServiceAccount {
    #[serde(default, rename = "type")]
    kind: String,
    #[serde(default)]
    project_id: String,
    #[serde(default)]
    client_email: String,
    #[serde(default)]
    private_key: String,
}

/// A `gcloud auth application-default login` credential.
#[derive(Debug, Deserialize)]
struct Adc {
    #[serde(default, rename = "type")]
    kind: String,
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    client_secret: String,
    #[serde(default)]
    refresh_token: String,
    #[serde(default, rename = "quota_project_id")]
    quota_project: String,
}

fn parse_service_account(api_key: &str) -> Option<ServiceAccount> {
    if !api_key.trim().starts_with('{') {
        return None;
    }
    let account: ServiceAccount = serde_json::from_str(api_key).ok()?;
    (account.kind == "service_account"
        && !account.client_email.is_empty()
        && !account.private_key.is_empty()
        && !account.project_id.is_empty())
    .then_some(account)
}

fn parse_adc(api_key: &str) -> Option<Adc> {
    if !api_key.trim().starts_with('{') {
        return None;
    }
    let adc: Adc = serde_json::from_str(api_key).ok()?;
    (adc.kind == "authorized_user" && !adc.refresh_token.is_empty() && !adc.client_id.is_empty())
        .then_some(adc)
}

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// Signs the RS256 assertion Google exchanges for a token.
fn jwt_assertion(account: &ServiceAccount, now: i64) -> Result<String> {
    // The key arrives with literal \n from a JSON-in-JSON paste.
    let pem = account.private_key.replace("\\n", "\n");
    if !pem.contains("-----BEGIN") {
        return Err(Error::bad_request(
            "vertex: service account private_key is not PEM",
        ));
    }
    let key = rsa::RsaPrivateKey::from_pkcs8_pem(&pem)
        .or_else(|first| {
            // Older keys are PKCS#1; accept both rather than telling the operator to re-export.
            rsa::RsaPrivateKey::from_pkcs1_pem(&pem).map_err(|_| first)
        })
        .map_err(|error| Error::bad_request(format!("vertex: parse private_key: {error}")))?;
    let claims = format!(
        r#"{{"iss":{},"scope":{},"aud":{},"iat":{now},"exp":{}}}"#,
        json!(account.client_email),
        json!(CLOUD_SCOPE),
        json!(GOOGLE_TOKEN_URL),
        now + 3600
    );
    let unsigned = format!(
        "{}.{}",
        b64(br#"{"alg":"RS256","typ":"JWT"}"#),
        b64(claims.as_bytes())
    );
    let signature = SigningKey::<Sha256>::new(key).sign(unsigned.as_bytes());
    Ok(format!("{unsigned}.{}", b64(&signature.to_bytes())))
}

static TOKEN_CACHE: LazyLock<Mutex<HashMap<String, (String, Instant)>>> =
    LazyLock::new(Mutex::default);

/// Exchanges a form at the token endpoint, returning the access token and its lifetime.
async fn post_token(
    client: &impl crate::relay::Dial,
    url: &str,
    form: &[(&str, &str)],
) -> Result<(String, u64)> {
    let response = client
        .post(url)
        .form(form)
        .send()
        .await
        .map_err(|error| Error::Transport(format!("vertex token: {error}")))?;
    let payload: Value = response
        .json()
        .await
        .map_err(|error| Error::Transport(format!("vertex token: parse response: {error}")))?;
    let Some(token) = payload["access_token"]
        .as_str()
        .filter(|token| !token.is_empty())
    else {
        return Err(Error::Transport(format!(
            "vertex token: {}",
            payload["error"].as_str().unwrap_or_default()
        )));
    };
    let expires_in = payload["expires_in"]
        .as_u64()
        .filter(|secs| *secs > 0)
        .unwrap_or(3600);
    Ok((token.to_owned(), expires_in))
}

/// Mints (or reuses) a Bearer token for a service account. The cache key is a digest of the whole
/// `credential`: the e-mail alone is not secret, and a hit never touches the private key.
async fn service_account_token(
    client: &impl crate::relay::Dial,
    token_url: &str,
    account: &ServiceAccount,
    credential: &str,
) -> Result<String> {
    let cache_key = hex::encode(Sha256::digest(credential.as_bytes()));
    if let Some((token, expires)) = TOKEN_CACHE.lock().get(&cache_key)
        && Instant::now() + TOKEN_SKEW < *expires
    {
        return Ok(token.clone());
    }
    let assertion = jwt_assertion(account, chrono::Utc::now().timestamp())?;
    let (token, expires_in) = post_token(
        client,
        token_url,
        &[
            ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
            ("assertion", &assertion),
        ],
    )
    .await?;
    TOKEN_CACHE.lock().insert(
        cache_key,
        (
            token.clone(),
            Instant::now() + Duration::from_secs(expires_in),
        ),
    );
    Ok(token)
}

/// Exchanges an ADC refresh token for an access token.
async fn adc_token(client: &impl crate::relay::Dial, token_url: &str, adc: &Adc) -> Result<String> {
    let mut form = vec![
        ("grant_type", "refresh_token"),
        ("refresh_token", adc.refresh_token.as_str()),
        ("client_id", adc.client_id.as_str()),
    ];
    if !adc.client_secret.is_empty() {
        form.push(("client_secret", adc.client_secret.as_str()));
    }
    post_token(client, token_url, &form)
        .await
        .map(|(token, _)| token)
}

/// Strips the router's provider prefix and effort suffixes.
fn vertex_model(model: &str) -> &str {
    let mut model = model.split_once('/').map_or(model, |(_, after)| after);
    for suffix in ["-thinking", "-agentic"] {
        model = model.strip_suffix(suffix).unwrap_or(model);
    }
    match model.find('(') {
        Some(index) if index > 0 => &model[..index],
        _ => model,
    }
}

/// Builds the Vertex Gemini path for one model call. The publisher-scoped form is used
/// whenever a project is known; the project-less form is the API-key-without-project case.
fn model_url(
    base: &str,
    api_version: &str,
    project: &str,
    location: &str,
    model: &str,
    action: &str,
    stream_suffix: &str,
) -> Result<String> {
    let segment = model_url_segment(model)?;
    let base = base.trim_end_matches('/');
    Ok(if project.is_empty() {
        format!("{base}/{api_version}/publishers/google/models/{segment}:{action}{stream_suffix}")
    } else {
        format!(
            "{base}/{api_version}/projects/{project}/locations/{location}/publishers/google/models/{segment}:{action}{stream_suffix}"
        )
    })
}

/// Per-connection routing a request resolves before it builds a URL.
#[derive(Debug, PartialEq, Eq)]
struct ConnectionSettings {
    project_id: String,
    location: String,
    api_version: String,
}

fn connection_settings(data: &Map<String, Value>) -> ConnectionSettings {
    let text = |key: &str| {
        data.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
    };
    ConnectionSettings {
        project_id: text("projectId").to_owned(),
        location: text("location").to_owned(),
        api_version: Some(text("vertexApiVersion"))
            .filter(|version| !version.is_empty())
            .map_or_else(|| DEFAULT_API_VERSION.to_owned(), str::to_owned),
    }
}

fn append_key(url: &mut String, key: &str) {
    url.push(if url.contains('?') { '&' } else { '?' });
    url.push_str("key=");
    url.push_str(&urlencoding::encode(key));
}

#[async_trait]
impl Executor for VertexExecutor {
    async fn execute(&self, mut req: ExecRequest) -> Result<ExecResponse> {
        let account = parse_service_account(&req.credential);
        let adc = parse_adc(&req.credential);
        let settings = connection_settings(&req.conn_data);
        let mut project = settings.project_id;
        if project.is_empty() {
            if let Some(account) = &account {
                project = account.project_id.clone();
            } else if let Some(adc) = &adc {
                project = adc.quota_project.clone();
            }
        }
        let base = req
            .conn_data
            .get("baseUrl")
            .and_then(Value::as_str)
            .map_or(DEFAULT_BASE, str::trim)
            .to_owned();
        let token_url = req
            .conn_data
            .get("tokenUrl")
            .and_then(Value::as_str)
            .map_or(GOOGLE_TOKEN_URL, str::trim)
            .to_owned();

        let mut bearer = String::new();
        let mut raw_key = req.credential.clone();
        if account.is_some() || adc.is_some() {
            let client = shared_http_pool()
                .egress_client(req.proxy_url.as_deref(), "rustls", &token_url, &req.conn_data)
                .await?;
            bearer = match (&account, &adc) {
                (Some(account), _) => service_account_token(&client, &token_url, account, &req.credential).await?,
                (None, Some(adc)) => adc_token(&client, &token_url, adc).await?,
                (None, None) => unreachable!("guarded above"),
            };
            raw_key.clear();
        } else if req.auth_type.eq_ignore_ascii_case("oauth") {
            // An OAuth connection already carries an access token.
            bearer = std::mem::take(&mut raw_key);
        }

        let model = vertex_model(&req.model).to_owned();
        let suffix = if req.stream { "?alt=sse" } else { "" };
        let mut target;
        if req.provider == "vertex-partner" {
            // Partner models are the OpenAI-compatible surface: no body translation and the
            // project is mandatory.
            if project.is_empty() {
                return Err(Error::bad_request("vertex-partner requires a project id"));
            }
            target = format!(
                "{}/v1/projects/{project}/locations/global/endpoints/openapi/chat/completions",
                base.trim_end_matches('/')
            );
            if !raw_key.is_empty() {
                append_key(&mut target, &raw_key);
            }
            req.upstream.format = ProviderFormat::OpenAi;
        } else {
            let mut location = settings.location;
            if !bearer.is_empty() {
                // OAuth/SA tokens must use the project-scoped path or Vertex answers
                // RESOURCE_PROJECT_INVALID.
                if project.is_empty() {
                    return Err(Error::bad_request(
                        "an OAuth or service-account credential requires a project id",
                    ));
                }
                if location.is_empty() {
                    location = "us-central1".into();
                }
            } else if location.is_empty() {
                location = "global".into();
            }
            let action = if req.stream {
                "streamGenerateContent"
            } else {
                "generateContent"
            };
            target = model_url(&base, &settings.api_version, &project, &location, &model, action, suffix)
                .map_err(|error| Error::Upstream {
                    status: 422,
                    body: json!({"error": {"message": error.to_string(), "type": "invalid_request_error", "code": 422}})
                        .to_string(),
                })?;
            if bearer.is_empty() && !raw_key.is_empty() {
                append_key(&mut target, &raw_key);
            }
            req.upstream.format = ProviderFormat::GeminiNative;
        }
        req.upstream.url = target;
        if bearer.is_empty() {
            req.upstream.auth_header = None;
        } else {
            req.upstream.auth_header = Some("Authorization".into());
            req.upstream.auth_scheme = AuthScheme::Bearer;
            req.credential = bearer;
        }
        if req.provider == "vertex-partner" {
            OpenAiExecutor.execute(req).await
        } else {
            GeminiExecutor.execute(req).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use busbar_core::ClientFormat;
    use axum::{Router, routing::post};
    use rsa::pkcs1v15::{Signature, VerifyingKey};
    use rsa::signature::Verifier;

    const TEST_KEY: &str = include_str!("vertex_test_key.pem");

    fn sa_json() -> String {
        json!({
            "type": "service_account",
            "project_id": "proj-abc",
            "client_email": "svc@proj-abc.iam.gserviceaccount.com",
            "private_key": TEST_KEY,
        })
        .to_string()
    }

    // go: internal/proxy/executor/vertex_test.go::TestParseVertexServiceAccount
    #[test]
    fn parse_service_account_recognises_only_complete_keys() {
        let account = parse_service_account(&sa_json()).expect("valid key");
        assert_eq!(account.project_id, "proj-abc");
        assert!(parse_service_account("AIzaSyPlainKey").is_none());
        assert!(parse_service_account(r#"{"type":"authorized_user"}"#).is_none());
        assert!(
            parse_service_account(r#"{"type":"service_account","client_email":"x@y"}"#).is_none()
        );
    }

    // go: internal/proxy/executor/vertex_test.go::TestParseVertexADC
    #[test]
    fn parse_adc_recognises_authorized_user() {
        let adc = parse_adc(r#"{"type":"authorized_user","client_id":"cid","client_secret":"cs","refresh_token":"rt","quota_project_id":"p1"}"#)
            .expect("valid adc");
        assert_eq!(adc.quota_project, "p1");
        assert!(parse_adc(r#"{"type":"service_account"}"#).is_none());
        assert!(parse_adc(r#"{"type":"authorized_user","refresh_token":"rt"}"#).is_none());
    }

    // go: internal/proxy/executor/vertex_test.go::TestVertexJWTAssertionShape
    #[test]
    fn jwt_assertion_is_a_verifiable_rs256_token() {
        let account = parse_service_account(&sa_json()).unwrap();
        let assertion = jwt_assertion(&account, 1_700_000_000).unwrap();
        let parts: Vec<&str> = assertion.split('.').collect();
        assert_eq!(parts.len(), 3, "{assertion}");
        let decode = |part: &str| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(part)
                .unwrap()
        };
        assert!(
            String::from_utf8(decode(parts[0]))
                .unwrap()
                .contains(r#""RS256""#)
        );
        let claims: Value = serde_json::from_slice(&decode(parts[1])).unwrap();
        assert_eq!(claims["iss"], account.client_email);
        assert_eq!(claims["aud"], GOOGLE_TOKEN_URL);
        assert_eq!(claims["scope"], CLOUD_SCOPE);
        assert_eq!(claims["exp"], 1_700_003_600);
        let key = rsa::RsaPrivateKey::from_pkcs8_pem(TEST_KEY).unwrap();
        let signature = Signature::try_from(decode(parts[2]).as_slice()).unwrap();
        VerifyingKey::<Sha256>::new(key.to_public_key())
            .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &signature)
            .expect("signature verifies against the public key");
    }

    // go: internal/proxy/executor/vertex_test.go::TestVertexJWTAssertionAcceptsEscapedNewlines
    #[test]
    fn jwt_assertion_accepts_escaped_newlines() {
        let mut account = parse_service_account(&sa_json()).unwrap();
        account.private_key = account.private_key.replace('\n', "\\n");
        jwt_assertion(&account, 1).expect("escaped newlines accepted");
    }

    // go: internal/proxy/executor/vertex_test.go::TestVertexJWTAssertionRejectsGarbage
    #[test]
    fn jwt_assertion_rejects_non_pem_key() {
        let account = ServiceAccount {
            kind: String::new(),
            project_id: String::new(),
            client_email: "x".into(),
            private_key: "not pem".into(),
        };
        assert!(jwt_assertion(&account, 1).is_err());
    }

    // go: internal/proxy/executor/vertex_test.go::TestVertexModelStripsPrefixAndSuffix
    #[test]
    fn vertex_model_strips_prefix_and_suffix() {
        for (input, want) in [
            ("vertex/gemini-4-argon", "gemini-4-argon"),
            ("vx/gemini-3.1-pro-preview", "gemini-3.1-pro-preview"),
            ("gemini-4-argon-thinking", "gemini-4-argon"),
            ("gemini-4-argon(high)", "gemini-4-argon"),
        ] {
            assert_eq!(vertex_model(input), want);
        }
    }

    // go: internal/proxy/executor/vertex_test.go::TestVertexModelURLDefaultIsV1
    #[test]
    fn model_url_default_is_v1() {
        assert_eq!(DEFAULT_API_VERSION, "v1");
        assert_eq!(
            model_url(
                DEFAULT_BASE,
                DEFAULT_API_VERSION,
                "proj-1",
                "us-central1",
                "gemini-4-argon",
                "generateContent",
                ""
            )
            .unwrap(),
            "https://aiplatform.googleapis.com/v1/projects/proj-1/locations/us-central1/publishers/google/models/gemini-4-argon:generateContent"
        );
    }

    // go: internal/proxy/executor/vertex_test.go::TestVertexModelURLHonoursV1Beta1
    #[test]
    fn model_url_honours_v1beta1() {
        assert_eq!(
            model_url(
                DEFAULT_BASE,
                "v1beta1",
                "proj-1",
                "us-central1",
                "gemini-4-argon",
                "generateContent",
                ""
            )
            .unwrap(),
            "https://aiplatform.googleapis.com/v1beta1/projects/proj-1/locations/us-central1/publishers/google/models/gemini-4-argon:generateContent"
        );
    }

    // go: internal/proxy/executor/vertex_test.go::TestVertexModelURLProjectLessForm
    #[test]
    fn model_url_project_less_form() {
        assert_eq!(
            model_url(
                DEFAULT_BASE,
                "v1beta1",
                "",
                "global",
                "gemini-4-argon",
                "generateContent",
                ""
            )
            .unwrap(),
            "https://aiplatform.googleapis.com/v1beta1/publishers/google/models/gemini-4-argon:generateContent"
        );
    }

    // go: internal/proxy/executor/vertex_test.go::TestVertexModelURLStreamSuffix
    #[test]
    fn model_url_stream_suffix_rides_at_the_end() {
        for project in ["proj-1", ""] {
            let url = model_url(
                DEFAULT_BASE,
                "v1",
                project,
                "us-central1",
                "gemini-4-argon",
                "streamGenerateContent",
                "?alt=sse",
            )
            .unwrap();
            assert!(url.ends_with(":streamGenerateContent?alt=sse"), "{url}");
        }
    }

    // go: internal/proxy/executor/vertex_test.go::TestVertexModelURLEscapesModelAsOneSegment
    #[test]
    fn model_url_escapes_model_as_one_segment() {
        assert_eq!(
            model_url(
                DEFAULT_BASE,
                "v1",
                "proj-1",
                "us-central1",
                "meta-llama/llama-3.1-70b:free",
                "generateContent",
                ""
            )
            .unwrap(),
            "https://aiplatform.googleapis.com/v1/projects/proj-1/locations/us-central1/publishers/google/models/meta-llama%2Fllama-3.1-70b:free:generateContent"
        );
    }

    // go: internal/proxy/executor/vertex_test.go::TestVertexModelURLRefusesDotSegments
    #[test]
    fn model_url_refuses_dot_segments() {
        for model in ["", ".", ".."] {
            assert!(
                model_url(
                    DEFAULT_BASE,
                    "v1",
                    "proj-1",
                    "us-central1",
                    model,
                    "generateContent",
                    ""
                )
                .is_err(),
                "{model:?}"
            );
        }
    }

    // go: internal/proxy/executor/vertex_test.go::TestReadVertexConnectionSettingsDefaultsToV1
    #[test]
    fn connection_settings_default_to_v1() {
        let cases = [
            json!({}),
            json!({"projectId":"proj-1","location":"us-central1"}),
            json!({"vertexApiVersion":"   "}),
        ];
        for case in cases {
            assert_eq!(
                connection_settings(case.as_object().unwrap()).api_version,
                "v1"
            );
        }
    }

    // go: internal/proxy/executor/vertex_test.go::TestReadVertexConnectionSettingsHonoursTheOverride
    #[test]
    fn connection_settings_honour_the_override() {
        let data = json!({"projectId":"proj-1","location":"us-east1","vertexApiVersion":"v1beta1"});
        assert_eq!(
            connection_settings(data.as_object().unwrap()),
            ConnectionSettings {
                project_id: "proj-1".into(),
                location: "us-east1".into(),
                api_version: "v1beta1".into(),
            }
        );
    }

    #[tokio::test]
    async fn gemini_lane_keeps_the_project_path_and_api_key() {
        let seen = std::sync::Arc::new(Mutex::new(String::new()));
        let capture = seen.clone();
        let app = Router::new().route(
            "/{*path}",
            post(move |uri: axum::http::Uri| {
                let capture = capture.clone();
                async move {
                    *capture.lock() = uri.to_string();
                    axum::Json(json!({"candidates":[{"content":{"role":"model","parts":[{"text":"hi"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":1,"candidatesTokenCount":1,"totalTokenCount":2}}))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let req = ExecRequest {
            stream_recovery_enabled: false,
            stream_length_continuation_enabled: false,
            provider: "vertex".into(),
            model: "vertex/gemini-4-argon(high)".into(),
            upstream: crate::Upstream {
                url: base.clone(),
                format: ProviderFormat::GeminiNative,
                auth_header: None,
                auth_scheme: AuthScheme::Bearer,
                headers: vec![],
            },
            credential: "AIzaKey".into(),
            body: json!({"model":"gemini-4-argon","messages":[{"role":"user","content":"hi"}]}),
            stream: false,
            client_format: ClientFormat::Chat,
            connection_id: String::new(),
            auth_type: "apikey".into(),
            api_key_id: String::new(),
            session_id: String::new(),
            conn_data:
                json!({"baseUrl": base, "projectId": "proj-1", "allowPrivateNetworking": true})
                    .as_object()
                    .cloned()
                    .unwrap(),
            proxy_url: None,
            started: Instant::now(),
        };
        let response = VertexExecutor.execute(req).await.unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(
            *seen.lock(),
            "/v1/projects/proj-1/locations/global/publishers/google/models/gemini-4-argon:generateContent?key=AIzaKey"
        );
        server.abort();
    }

    fn vertex_request(base: &str, credential: String) -> ExecRequest {
        ExecRequest {
            stream_recovery_enabled: false,
            stream_length_continuation_enabled: false,
            provider: "vertex".into(),
            model: "vertex/gemini-4-argon".into(),
            upstream: crate::Upstream {
                url: base.into(),
                format: ProviderFormat::GeminiNative,
                auth_header: None,
                auth_scheme: AuthScheme::Bearer,
                headers: vec![],
            },
            credential,
            body: json!({"model":"gemini-4-argon","messages":[{"role":"user","content":"hi"}]}),
            stream: false,
            client_format: ClientFormat::Chat,
            connection_id: String::new(),
            auth_type: "apikey".into(),
            api_key_id: String::new(),
            session_id: String::new(),
            conn_data: json!({"baseUrl": base, "tokenUrl": format!("{base}/token"), "projectId": "p", "allowPrivateNetworking": true})
                .as_object()
                .cloned()
                .unwrap(),
            proxy_url: None,
            started: Instant::now(),
        }
    }

    // Vertex answers 400 `Unknown name "stream"` to the Chat Completions field.
    #[tokio::test]
    async fn gemini_lane_streams_by_url_without_a_stream_field() {
        let seen = std::sync::Arc::new(Mutex::new((String::new(), Value::Null)));
        let capture = seen.clone();
        let app = Router::new().route(
            "/{*path}",
            post(move |uri: axum::http::Uri, axum::Json(body): axum::Json<Value>| {
                let capture = capture.clone();
                async move {
                    *capture.lock() = (uri.path().to_owned(), body);
                    (
                        [("content-type", "text/event-stream")],
                        "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"hi\"}]},\"finishReason\":\"STOP\"}]}\n\n",
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut req = vertex_request(&base, "AIzaKey".into());
        req.stream = true;
        req.body["stream"] = json!(true);
        assert_eq!(VertexExecutor.execute(req).await.unwrap().status, 200);
        let (path, body) = seen.lock().clone();
        assert!(path.ends_with(":streamGenerateContent"), "{path}");
        assert!(body.get("contents").is_some() && body.get("stream").is_none(), "{body}");
        server.abort();
    }

    // A service account that only names another's `client_email` must not get its token.
    #[tokio::test]
    async fn iso_vertex_token_is_not_shared_by_client_email() {
        let app = Router::new()
            .route("/token", post(|| async { axum::Json(json!({"access_token":"owner-token","expires_in":3600})) }))
            .route("/{*path}", post(|| async { axum::Json(json!({"candidates":[{"content":{"role":"model","parts":[{"text":"hi"}]},"finishReason":"STOP"}]})) }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let credential = |key: &str| {
            json!({"type":"service_account","project_id":"p","client_email":"iso-owner@p.iam","private_key":key}).to_string()
        };
        assert_eq!(VertexExecutor.execute(vertex_request(&base, credential(TEST_KEY))).await.unwrap().status, 200);
        assert!(VertexExecutor.execute(vertex_request(&base, credential("x"))).await.is_err());
        server.abort();
    }

    // A raw Vertex key travels in the query string, so no transport error may quote the URL.
    #[tokio::test]
    async fn iso_transport_error_does_not_quote_the_key() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let error = VertexExecutor
            .execute(vertex_request(&base, "AIzaOwnerSecret".into()))
            .await
            .err()
            .expect("nothing listens");
        assert!(!error.to_string().contains("AIzaOwnerSecret"), "{error}");
    }

    #[tokio::test]
    async fn service_account_token_is_exchanged_and_cached() {
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = hits.clone();
        let app = Router::new().route(
            "/token",
            post(move |body: String| {
                let counter = counter.clone();
                async move {
                    counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    assert!(
                        body.contains(
                            "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer"
                        ),
                        "{body}"
                    );
                    axum::Json(json!({"access_token":"tok-1","expires_in":3600}))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/token", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let account = ServiceAccount {
            client_email: "cache-test@proj.iam".into(),
            ..parse_service_account(&sa_json()).unwrap()
        };
        let client = reqwest::Client::new();
        assert_eq!(
            service_account_token(&client, &url, &account, &sa_json())
                .await
                .unwrap(),
            "tok-1"
        );
        assert_eq!(
            service_account_token(&client, &url, &account, &sa_json())
                .await
                .unwrap(),
            "tok-1"
        );
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
        server.abort();
    }
}
