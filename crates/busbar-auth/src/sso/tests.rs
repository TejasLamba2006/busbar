//! Go `internal/handlers/sso` test matrix: OIDC id_token verification, SAML assertion
//! verification (real RSA / XMLDSig fixtures), the login flows and the settings gate.

use super::{
    SsoState, dashboard_routes,
    gate::{fingerprint_oidc, fingerprint_saml},
    oidc::{self, verify_id_token},
    public_routes,
    saml::{self, SamlSettings, deflate_base64, parse_saml_cert, verify_saml_assertion},
};
use crate::{middleware::test_support::auth_state, test_env::EnvGuard};
use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode, header},
    response::IntoResponse,
};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use chrono::{Duration, SecondsFormat, Utc};
use rsa::{Pkcs1v15Sign, RsaPrivateKey, pkcs8::DecodePrivateKey, traits::PublicKeyParts};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

const IDP1_KEY: &str = include_str!("fixtures/idp1-key.pem");
const IDP1_CERT: &str = include_str!("fixtures/idp1-cert.pem");
const IDP2_KEY: &str = include_str!("fixtures/idp2-key.pem");
const IDP2_CERT: &str = include_str!("fixtures/idp2-cert.pem");
const EC_CERT: &str = include_str!("fixtures/ec-cert.pem");

const ISSUER: &str = "https://idp.example.com";
const AUDIENCE: &str = "busbar-client";
const ACS: &str = "https://gateway.example.com/api/auth/saml/acs";

// ---------- shared helpers ----------

async fn serve(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("http://{addr}")
}

fn sso_state() -> (SsoState, tempfile::TempDir) {
    let (auth, dir) = auth_state();
    (
        SsoState {
            repo: auth.repo.clone(),
            http: reqwest::Client::new(),
            auth,
        },
        dir,
    )
}

fn app(state: &SsoState) -> Router {
    dashboard_routes::<SsoState>()
        .merge(public_routes::<SsoState>())
        .with_state(state.clone())
}

struct Reply {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: String,
}

impl Reply {
    fn location(&self) -> String {
        self.headers
            .get(header::LOCATION)
            .map(|value| value.to_str().unwrap().to_owned())
            .unwrap_or_default()
    }

    fn set_cookies(&self) -> Vec<String> {
        self.headers
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|value| value.to_str().unwrap().to_owned())
            .collect()
    }

    fn cookie_value(&self, name: &str) -> Option<String> {
        self.set_cookies().into_iter().find_map(|cookie| {
            let (key, rest) = cookie.split_once('=')?;
            (key == name).then(|| rest.split(';').next().unwrap_or_default().to_owned())
        })
    }
}

async fn send(
    app: &Router,
    method: Method,
    uri: &str,
    host: Option<&str>,
    extra: &[(&str, &str)],
    body: Option<(&str, String)>,
) -> Reply {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(host) = host {
        builder = builder.header(header::HOST, host);
    }
    for (name, value) in extra {
        builder = builder.header(*name, *value);
    }
    let request = match body {
        Some((content_type, text)) => builder
            .header(header::CONTENT_TYPE, content_type)
            .body(Body::from(text))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let response = app.clone().oneshot(request).await.unwrap();
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, 1 << 22).await.unwrap();
    Reply {
        status: parts.status,
        headers: parts.headers,
        body: String::from_utf8_lossy(&bytes).into_owned(),
    }
}

fn json_post(body: &str) -> Option<(&'static str, String)> {
    Some(("application/json", body.to_owned()))
}

fn form(fields: &[(&str, &str)]) -> Option<(&'static str, String)> {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (key, value) in fields {
        serializer.append_pair(key, value);
    }
    Some(("application/x-www-form-urlencoded", serializer.finish()))
}

fn rfc3339(time: chrono::DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Secs, true)
}

// ---------- OIDC id_token fixtures ----------

struct TestIdp {
    key: RsaPrivateKey,
    base: String,
}

impl TestIdp {
    const KID: &'static str = "test-key-1";

    /// An issuer publishing a JWKS for `pem`'s key. Each test gets a fresh server (random port),
    /// so the process-wide JWKS cache cannot hand it a key it did not mint.
    async fn start(pem: &str) -> Self {
        let key = RsaPrivateKey::from_pkcs8_pem(pem).unwrap();
        let public = key.to_public_key();
        let jwks = json!({"keys": [{
            "kty": "RSA", "kid": Self::KID, "use": "sig", "alg": "RS256",
            "n": URL_SAFE_NO_PAD.encode(public.n().to_bytes_be()),
            "e": URL_SAFE_NO_PAD.encode(public.e().to_bytes_be()),
        }]});
        let base = serve(Router::new().route(
            "/.well-known/jwks.json",
            axum::routing::get(move || {
                let jwks = jwks.clone();
                async move { axum::Json(jwks) }
            }),
        ))
        .await;
        Self { key, base }
    }

    fn jwks_uri(&self) -> String {
        format!("{}/.well-known/jwks.json", self.base)
    }

    fn sign_with(key: &RsaPrivateKey, header: &Value, claims: &Value) -> String {
        let unsigned = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header.to_string()),
            URL_SAFE_NO_PAD.encode(claims.to_string())
        );
        let digest = Sha256::digest(unsigned.as_bytes());
        let signature = key.sign(Pkcs1v15Sign::new::<Sha256>(), &digest).unwrap();
        format!("{unsigned}.{}", URL_SAFE_NO_PAD.encode(signature))
    }

    fn sign(&self, claims: &Value) -> String {
        Self::sign_with(
            &self.key,
            &json!({"alg": "RS256", "typ": "JWT", "kid": Self::KID}),
            claims,
        )
    }

    fn valid_claims() -> Value {
        let now = Utc::now().timestamp();
        json!({
            "iss": ISSUER, "aud": AUDIENCE, "sub": "user-123", "email": "operator@example.com",
            "name": "Operator", "nonce": "the-nonce", "iat": now, "exp": now + 300,
        })
    }

    async fn verify(
        &self,
        token: &str,
        issuer: &str,
        audience: &str,
        nonce: &str,
    ) -> Result<serde_json::Map<String, Value>, String> {
        verify_id_token(
            &reqwest::Client::new(),
            token,
            issuer,
            audience,
            &self.jwks_uri(),
            nonce,
        )
        .await
    }
}

// go: internal/handlers/sso/oidc_jwt_test.go::TestVerifyOIDCIDTokenAcceptsAValidToken
#[tokio::test]
async fn id_token_accepts_a_valid_token() {
    let idp = TestIdp::start(IDP1_KEY).await;
    let claims = idp
        .verify(
            &idp.sign(&TestIdp::valid_claims()),
            ISSUER,
            AUDIENCE,
            "the-nonce",
        )
        .await
        .expect("valid token");
    assert_eq!(claims["email"], "operator@example.com");
}

// go: internal/handlers/sso/oidc_jwt_test.go::TestVerifyOIDCIDTokenRejectsAForeignSignature
#[tokio::test]
async fn id_token_rejects_a_foreign_signature() {
    let idp = TestIdp::start(IDP1_KEY).await;
    let other = RsaPrivateKey::from_pkcs8_pem(IDP2_KEY).unwrap();
    // Same header (kid, alg) but the wrong private key.
    let token = TestIdp::sign_with(
        &other,
        &json!({"alg": "RS256", "typ": "JWT", "kid": TestIdp::KID}),
        &TestIdp::valid_claims(),
    );
    assert!(
        idp.verify(&token, ISSUER, AUDIENCE, "the-nonce")
            .await
            .is_err()
    );
}

// go: internal/handlers/sso/oidc_jwt_test.go::TestVerifyOIDCIDTokenRejectsAlgNone
#[tokio::test]
async fn id_token_rejects_alg_none() {
    let idp = TestIdp::start(IDP1_KEY).await;
    let token = format!(
        "{}.{}.",
        URL_SAFE_NO_PAD.encode(r#"{"alg":"none","typ":"JWT"}"#),
        URL_SAFE_NO_PAD.encode(TestIdp::valid_claims().to_string())
    );
    assert!(
        idp.verify(&token, ISSUER, AUDIENCE, "the-nonce")
            .await
            .is_err()
    );
}

// go: internal/handlers/sso/oidc_jwt_test.go::TestVerifyOIDCIDTokenRejectsWrongAudience
#[tokio::test]
async fn id_token_rejects_wrong_audience() {
    let idp = TestIdp::start(IDP1_KEY).await;
    let token = idp.sign(&TestIdp::valid_claims());
    assert!(
        idp.verify(&token, ISSUER, "some-other-client", "the-nonce")
            .await
            .is_err()
    );
}

// go: internal/handlers/sso/oidc_jwt_test.go::TestVerifyOIDCIDTokenAcceptsArrayAudience
#[tokio::test]
async fn id_token_accepts_array_audience() {
    let idp = TestIdp::start(IDP1_KEY).await;
    let mut claims = TestIdp::valid_claims();
    claims["aud"] = json!(["other-client", AUDIENCE]);
    idp.verify(&idp.sign(&claims), ISSUER, AUDIENCE, "the-nonce")
        .await
        .expect("array audience");
}

// go: internal/handlers/sso/oidc_jwt_test.go::TestVerifyOIDCIDTokenRejectsWrongIssuer
#[tokio::test]
async fn id_token_rejects_wrong_issuer() {
    let idp = TestIdp::start(IDP1_KEY).await;
    let token = idp.sign(&TestIdp::valid_claims());
    assert!(
        idp.verify(
            &token,
            "https://other-idp.example.com",
            AUDIENCE,
            "the-nonce"
        )
        .await
        .is_err()
    );
}

// go: internal/handlers/sso/oidc_jwt_test.go::TestVerifyOIDCIDTokenRejectsAnExpiredToken
#[tokio::test]
async fn id_token_rejects_an_expired_token() {
    let idp = TestIdp::start(IDP1_KEY).await;
    let mut claims = TestIdp::valid_claims();
    claims["exp"] = json!((Utc::now() - Duration::minutes(1)).timestamp());
    assert!(
        idp.verify(&idp.sign(&claims), ISSUER, AUDIENCE, "the-nonce")
            .await
            .is_err()
    );
}

// go: internal/handlers/sso/oidc_jwt_test.go::TestVerifyOIDCIDTokenRejectsWrongNonce
#[tokio::test]
async fn id_token_rejects_wrong_nonce() {
    let idp = TestIdp::start(IDP1_KEY).await;
    let token = idp.sign(&TestIdp::valid_claims());
    assert!(
        idp.verify(&token, ISSUER, AUDIENCE, "a-different-nonce")
            .await
            .is_err()
    );
}

// go: internal/handlers/sso/oidc_jwt_test.go::TestVerifyOIDCIDTokenRejectsMissingIssuer
#[tokio::test]
async fn id_token_rejects_missing_issuer() {
    let idp = TestIdp::start(IDP1_KEY).await;
    let mut claims = TestIdp::valid_claims();
    claims.as_object_mut().unwrap().remove("iss");
    assert!(
        idp.verify(&idp.sign(&claims), ISSUER, AUDIENCE, "the-nonce")
            .await
            .is_err()
    );
}

// go: internal/handlers/sso/oidc_jwt_test.go::TestVerifyOIDCIDTokenRejectsMissingExp
#[tokio::test]
async fn id_token_rejects_missing_exp() {
    let idp = TestIdp::start(IDP1_KEY).await;
    let mut claims = TestIdp::valid_claims();
    claims.as_object_mut().unwrap().remove("exp");
    assert!(
        idp.verify(&idp.sign(&claims), ISSUER, AUDIENCE, "the-nonce")
            .await
            .is_err()
    );
}

// go: internal/handlers/sso/oidc_jwt_test.go::TestPKCEChallengeIsS256
#[test]
fn pkce_challenge_is_s256() {
    let verifier = "abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJ";
    assert_eq!(
        oidc::challenge_for_test(verifier),
        URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
    );
}

// go: internal/handlers/sso/oidc_jwt_test.go::TestRandomURLTokenIsUnique
#[test]
fn random_url_tokens_are_unique_and_long() {
    let mut seen = std::collections::HashSet::new();
    for _ in 0..100 {
        let token = super::random_url_token(32);
        assert!(token.len() >= 40, "token too short: {token:?}");
        assert!(seen.insert(token), "duplicate token");
    }
}

// ---------- SAML fixtures ----------

struct SamlIdp {
    key_pem: &'static str,
    cert_pem: &'static str,
}

fn idp1() -> SamlIdp {
    SamlIdp {
        key_pem: IDP1_KEY,
        cert_pem: IDP1_CERT,
    }
}

fn idp2() -> SamlIdp {
    SamlIdp {
        key_pem: IDP2_KEY,
        cert_pem: IDP2_CERT,
    }
}

impl SamlIdp {
    fn assertion(
        &self,
        id: &str,
        email: &str,
        name: &str,
        audience: Option<&str>,
        conditions: &str,
    ) -> String {
        let now = Utc::now();
        let audience = audience
            .map(|audience| format!("<saml:AudienceRestriction><saml:Audience>{audience}</saml:Audience></saml:AudienceRestriction>"))
            .unwrap_or_default();
        let name_attribute = if name.is_empty() {
            String::new()
        } else {
            format!(
                r#"<saml:Attribute Name="name"><saml:AttributeValue>{name}</saml:AttributeValue></saml:Attribute>"#
            )
        };
        format!(
            r#"<saml:Assertion xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion" ID="{id}" Version="2.0" IssueInstant="{}"><saml:Issuer>https://idp.example.com</saml:Issuer><saml:Subject><saml:NameID>{email}</saml:NameID></saml:Subject><saml:Conditions {conditions}>{audience}</saml:Conditions><saml:AttributeStatement><saml:Attribute Name="email"><saml:AttributeValue>{email}</saml:AttributeValue></saml:Attribute>{name_attribute}</saml:AttributeStatement></saml:Assertion>"#,
            rfc3339(now)
        )
    }

    fn valid_conditions(not_after: chrono::DateTime<Utc>) -> String {
        format!(
            r#"NotBefore="{}" NotOnOrAfter="{}""#,
            rfc3339(Utc::now() - Duration::minutes(1)),
            rfc3339(not_after)
        )
    }

    fn response(&self, in_response_to: &str, inner: &str) -> String {
        let in_response_to = if in_response_to.is_empty() {
            String::new()
        } else {
            format!(r#" InResponseTo="{in_response_to}""#)
        };
        format!(
            r#"<samlp:Response xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol" xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion" ID="_resp1" Version="2.0" IssueInstant="{}"{in_response_to}>{inner}</samlp:Response>"#,
            rfc3339(Utc::now())
        )
    }

    /// Signs the element carrying `id` (the document root) with an enveloped RSA-SHA256 signature.
    fn sign(&self, xml: &str, id: &str) -> String {
        use xml_sec::c14n::{C14nAlgorithm, C14nMode};
        use xml_sec::xmldsig::{
            DigestAlgorithm, ReferenceBuilder, RsaSigningKey, SignContext, SignatureAlgorithm,
            SignatureBuilder, Transform, X509CertificateKeyInfoWriter,
        };
        let c14n = C14nAlgorithm::new(C14nMode::Exclusive1_0, false);
        let template = SignatureBuilder::new(c14n.clone(), SignatureAlgorithm::RsaSha256)
            .add_reference(
                ReferenceBuilder::new(DigestAlgorithm::Sha256)
                    .uri(format!("#{id}"))
                    .transform(Transform::Enveloped)
                    .transform(Transform::C14n(c14n)),
            )
            .key_info(true)
            .build_template()
            .expect("template");
        let key = RsaSigningKey::from_pkcs8_pem(self.key_pem).expect("signing key");
        let key_info = X509CertificateKeyInfoWriter::from_pem(self.cert_pem).expect("cert");
        let with_template = xml_sec::xmldsig::mutation::append_signature_to_root(xml, &template)
            .expect("append template");
        SignContext::new(&key)
            .key_info_writer(&key_info)
            .sign_template(&with_template)
            .expect("sign")
            .output
    }

    /// A Response wrapping a full assertion, signed as the IdP would.
    fn signed_response(
        &self,
        email: &str,
        name: &str,
        audience: &str,
        in_response_to: &str,
        not_after: chrono::DateTime<Utc>,
    ) -> Vec<u8> {
        let assertion = self.assertion(
            "_assert1",
            email,
            name,
            Some(audience),
            &Self::valid_conditions(not_after),
        );
        self.sign(&self.response(in_response_to, &assertion), "_resp1")
            .into_bytes()
    }
}

fn saml_cfg(cert: &str) -> SamlSettings {
    SamlSettings {
        entry_point: "https://idp.example.com/sso".into(),
        issuer: String::new(),
        cert: cert.to_owned(),
        email_attribute: "email".into(),
        name_attribute: "name".into(),
    }
}

fn five_minutes() -> chrono::DateTime<Utc> {
    Utc::now() + Duration::minutes(5)
}

// go: internal/handlers/sso/saml_flow_test.go::TestVerifySAMLAssertionAcceptsAValidResponse
#[test]
fn saml_accepts_a_valid_response() {
    let idp = idp1();
    let raw = idp.signed_response(
        "user@example.com",
        "Test User",
        ACS,
        "_req1",
        five_minutes(),
    );
    let profile = verify_saml_assertion(&raw, &saml_cfg(idp.cert_pem), ACS, "_req1")
        .expect("valid assertion");
    assert_eq!(profile.email, "user@example.com");
    assert_eq!(profile.name, "Test User");
}

// go: internal/handlers/sso/saml_flow_test.go::TestVerifySAMLAssertionRejectsAForeignSigner
#[test]
fn saml_rejects_a_foreign_signer() {
    let real = idp1();
    let attacker = idp2();
    let raw = attacker.signed_response(
        "attacker@evil.example",
        "Attacker",
        ACS,
        "_req1",
        five_minutes(),
    );
    assert!(verify_saml_assertion(&raw, &saml_cfg(real.cert_pem), ACS, "_req1").is_err());
}

// go: internal/handlers/sso/saml_flow_test.go::TestVerifySAMLAssertionRejectsAnExpiredAssertion
#[test]
fn saml_rejects_an_expired_assertion() {
    let idp = idp1();
    let raw = idp.signed_response(
        "user@example.com",
        "Test User",
        ACS,
        "_req1",
        Utc::now() - Duration::minutes(5),
    );
    assert!(verify_saml_assertion(&raw, &saml_cfg(idp.cert_pem), ACS, "_req1").is_err());
}

// go: internal/handlers/sso/saml_flow_test.go::TestVerifySAMLAssertionRejectsWrongAudience
#[test]
fn saml_rejects_wrong_audience() {
    let idp = idp1();
    let raw = idp.signed_response(
        "user@example.com",
        "Test User",
        "https://other-service.example.com/acs",
        "_req1",
        five_minutes(),
    );
    assert!(verify_saml_assertion(&raw, &saml_cfg(idp.cert_pem), ACS, "_req1").is_err());
}

// go: internal/handlers/sso/saml_flow_test.go::TestVerifySAMLAssertionRejectsWrongInResponseTo
#[test]
fn saml_rejects_wrong_in_response_to() {
    let idp = idp1();
    let raw = idp.signed_response(
        "user@example.com",
        "Test User",
        ACS,
        "_a-different-request",
        five_minutes(),
    );
    assert!(verify_saml_assertion(&raw, &saml_cfg(idp.cert_pem), ACS, "_req1").is_err());
}

// go: internal/handlers/sso/saml_flow_test.go::TestVerifySAMLAssertionRejectsAnUnsignedResponse
#[test]
fn saml_rejects_an_unsigned_response() {
    let idp = idp1();
    let assertion = idp.assertion(
        "_assert1",
        "user@example.com",
        "Test User",
        Some(ACS),
        &SamlIdp::valid_conditions(five_minutes()),
    );
    let unsigned = idp.response("", &assertion);
    assert!(
        verify_saml_assertion(unsigned.as_bytes(), &saml_cfg(idp.cert_pem), ACS, "_req1").is_err()
    );
}

// go: internal/handlers/sso/saml_flow_test.go::TestParseSAMLcertAcceptsBothShapes
#[test]
fn saml_cert_accepts_pem_bare_and_escaped_newlines() {
    assert!(parse_saml_cert(IDP1_CERT).is_ok(), "PEM rejected");
    let bare: String = IDP1_CERT
        .replace("-----BEGIN CERTIFICATE-----", "")
        .replace("-----END CERTIFICATE-----", "")
        .replace('\n', "");
    assert!(parse_saml_cert(&bare).is_ok(), "bare base64 rejected");
    // A settings row pasted from JSON carries literal backslash-n.
    assert!(
        parse_saml_cert(&IDP1_CERT.replace('\n', "\\n")).is_ok(),
        "escaped newlines rejected"
    );
    assert!(
        parse_saml_cert("not a certificate").is_err(),
        "garbage accepted"
    );
}

// go: internal/handlers/sso/saml_flow_test.go::TestSAMLRedirectRequestIsDeflated
#[test]
fn saml_redirect_request_round_trips_through_deflate() {
    use std::io::Read;
    let encoded = deflate_base64(b"<AuthnRequest/>").expect("deflate produced nothing");
    let mut decoded = String::new();
    flate2::read::DeflateDecoder::new(STANDARD.decode(encoded).unwrap().as_slice())
        .read_to_string(&mut decoded)
        .unwrap();
    assert_eq!(decoded, "<AuthnRequest/>");
}

// go: internal/handlers/sso/saml_flow_test.go::TestVerifySAMLAssertionRejectsMissingAudience
#[test]
fn saml_rejects_missing_audience() {
    let idp = idp1();
    let assertion = idp.assertion(
        "_assert1",
        "user@example.com",
        "",
        None,
        &SamlIdp::valid_conditions(five_minutes()),
    );
    let signed = idp.sign(&idp.response("_req1", &assertion), "_resp1");
    assert!(
        verify_saml_assertion(signed.as_bytes(), &saml_cfg(idp.cert_pem), ACS, "_req1").is_err()
    );
}

// go: internal/handlers/sso/saml_flow_test.go::TestVerifySAMLAssertionRejectsMissingInResponseTo
#[test]
fn saml_rejects_missing_in_response_to() {
    let idp = idp1();
    let raw = idp.signed_response("user@example.com", "Test User", ACS, "", five_minutes());
    assert!(verify_saml_assertion(&raw, &saml_cfg(idp.cert_pem), ACS, "_req1").is_err());
}

// go: internal/handlers/sso/saml_flow_test.go::TestVerifySAMLAssertionResistsSignatureWrapping
#[test]
fn saml_resists_signature_wrapping() {
    let idp = idp1();
    let conditions = SamlIdp::valid_conditions(five_minutes());
    let genuine = idp.assertion(
        "_genuine",
        "operator@example.com",
        "",
        Some(ACS),
        &conditions,
    );
    let signed_genuine = idp.sign(&genuine, "_genuine");
    let evil = idp.assertion("_evil", "attacker@evil.example", "", Some(ACS), &conditions);
    // An unsigned assertion placed first, the genuine signed one after it.
    let wrapped = idp.response("_req1", &format!("{evil}{signed_genuine}"));
    match verify_saml_assertion(wrapped.as_bytes(), &saml_cfg(idp.cert_pem), ACS, "_req1") {
        Err(_) => {}
        Ok(profile) => assert_eq!(
            profile.email, "operator@example.com",
            "signed in as {:?} from an unsigned assertion",
            profile.email
        ),
    }
}

// go: internal/handlers/sso/saml_flow_test.go::TestVerifySAMLAssertionRejectsMissingOrMalformedConditions
#[test]
fn saml_rejects_missing_or_malformed_conditions() {
    let idp = idp1();
    let now = Utc::now();
    let not_before = rfc3339(now - Duration::minutes(1));
    let not_after = rfc3339(now + Duration::minutes(5));
    let cases = [
        (
            "missing NotOnOrAfter",
            format!(r#"NotBefore="{not_before}""#),
        ),
        (
            "malformed NotOnOrAfter",
            format!(r#"NotBefore="{not_before}" NotOnOrAfter="not-a-timestamp""#),
        ),
        (
            "malformed NotBefore",
            format!(r#"NotBefore="not-a-timestamp" NotOnOrAfter="{not_after}""#),
        ),
    ];
    for (name, conditions) in cases {
        let assertion = idp.assertion("_assert1", "user@example.com", "", Some(ACS), &conditions);
        let signed = idp.sign(&idp.response("_req1", &assertion), "_resp1");
        assert!(
            verify_saml_assertion(signed.as_bytes(), &saml_cfg(idp.cert_pem), ACS, "_req1")
                .is_err(),
            "{name}: expected error"
        );
    }
}

// go: internal/handlers/sso/saml_flow_test.go::TestPublicOriginIgnoresForwardedHeaders
#[tokio::test]
async fn public_origin_ignores_forwarded_headers() {
    let mut env = EnvGuard::set(&[("BASE_URL", Some(""))]).await;
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(header::HOST, "gateway.internal".parse().unwrap());
    headers.insert("x-forwarded-host", "evil.example.com".parse().unwrap());
    headers.insert("x-forwarded-proto", "https".parse().unwrap());
    assert_eq!(super::public_origin(&headers), "http://gateway.internal");
    assert!(
        !super::origin_is_trustworthy(),
        "http request with BASE_URL unset is not trustworthy"
    );
    env.assign("BASE_URL", Some("https://gateway.example.com/"));
    assert_eq!(
        super::public_origin(&headers),
        "https://gateway.example.com"
    );
    assert!(super::origin_is_trustworthy());
}

// go: internal/handlers/sso/saml_flow_test.go::TestHandleSAMLACSRejectsUntrustedOrigin
#[tokio::test]
async fn saml_acs_rejects_untrusted_origin() {
    let _env = EnvGuard::set(&[
        ("BASE_URL", Some("")),
        ("JWT_SECRET", Some("sso-saml-test-secret")),
    ])
    .await;
    let (state, _dir) = sso_state();
    let idp = idp1();
    let mut settings = serde_json::Map::new();
    settings.insert(
        "samlEntryPoint".into(),
        json!("https://idp.example.com/sso"),
    );
    settings.insert("samlCert".into(), json!(idp.cert_pem));
    state.repo.update_settings_raw(&settings).unwrap();
    let forged = "http://evil.example.com";
    let raw = idp.signed_response(
        "attacker@example.com",
        "Attacker",
        &format!("{forged}/api/auth/saml/acs"),
        "_req_forged",
        five_minutes(),
    );
    let reply = send(
        &app(&state),
        Method::POST,
        "/api/auth/saml/acs",
        Some("evil.example.com"),
        &[("cookie", "saml_state=_req_forged")],
        form(&[("SAMLResponse", &STANDARD.encode(raw))]),
    )
    .await;
    assert_eq!(reply.status, StatusCode::FOUND);
    assert!(
        reply.location().contains("error=saml_base_url_required"),
        "{}",
        reply.location()
    );
    assert!(
        reply
            .cookie_value("auth_token")
            .is_none_or(|value| value.is_empty()),
        "session cookie set on an untrusted ACS request"
    );
}

// ---------- login flows ----------

// go: internal/handlers/sso/oidc_flow_test.go::TestHandleOIDCStart_Flow
#[tokio::test]
async fn oidc_start_flow() {
    let mut env = EnvGuard::set(&[("BASE_URL", Some(""))]).await;
    let (state, _dir) = sso_state();
    let app = app(&state);
    // Unconfigured redirects to login.
    let reply = send(&app, Method::GET, "/api/auth/oidc/start", None, &[], None).await;
    assert_eq!(reply.status, StatusCode::FOUND);
    assert!(
        reply.location().contains("error=oidc_not_configured"),
        "{}",
        reply.location()
    );

    // Configured without BASE_URL refuses to start.
    let mut settings = serde_json::Map::new();
    settings.insert("oidcIssuerUrl".into(), json!("https://idp.example.com"));
    settings.insert("oidcClientId".into(), json!("client-123"));
    state.repo.update_settings_raw(&settings).unwrap();
    let reply = send(
        &app,
        Method::GET,
        "/api/auth/oidc/start",
        Some("gateway.internal"),
        &[],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::FOUND);
    assert!(
        reply.location().contains("error=oidc_base_url_required"),
        "{}",
        reply.location()
    );

    // Configured with a mock IdP sets cookies and redirects with PKCE.
    let idp = serve(Router::new().fallback(axum::routing::get(
        |headers: axum::http::HeaderMap| async move {
            let host = headers
                .get(header::HOST)
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned();
            axum::Json(json!({
                "issuer": format!("http://{host}"),
                "authorization_endpoint": format!("http://{host}/auth"),
                "token_endpoint": format!("http://{host}/token"),
                "jwks_uri": format!("http://{host}/jwks.json"),
            }))
        },
    )))
    .await;
    env.assign("BASE_URL", Some("https://gateway.example.com"));
    settings.insert("ssoAllowedEmails".into(), json!(["operator@example.com"]));
    settings.insert("oidcIssuerUrl".into(), json!(idp));
    state.repo.update_settings_raw(&settings).unwrap();
    let reply = send(
        &app,
        Method::GET,
        "/api/auth/oidc/start",
        Some("gateway.example.com"),
        &[],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::FOUND);
    let location = reply.location();
    assert!(
        location.starts_with(&format!("{idp}/auth")),
        "unexpected location: {location}"
    );
    assert!(
        location.contains("code_challenge_method=S256"),
        "{location}"
    );
    for cookie in ["oidc_state", "oidc_nonce", "oidc_code_verifier"] {
        assert!(
            reply
                .cookie_value(cookie)
                .is_some_and(|value| !value.is_empty()),
            "missing or empty cookie: {cookie}"
        );
    }
}

// go: internal/handlers/sso/oidc_flow_test.go::TestHandleOIDCCallback_Flow
#[tokio::test]
async fn oidc_callback_flow() {
    let (state, _dir) = sso_state();
    let app = app(&state);
    let reply = send(
        &app,
        Method::GET,
        "/api/auth/oidc/callback?state=xyz&code=123",
        None,
        &[],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::FOUND);
    assert!(
        reply.location().contains("error=oidc_invalid_state"),
        "state mismatch: {}",
        reply.location()
    );
    let reply = send(
        &app,
        Method::GET,
        "/api/auth/oidc/callback?error=access_denied",
        None,
        &[],
        None,
    )
    .await;
    assert!(
        reply.location().contains("error=access_denied"),
        "{}",
        reply.location()
    );
    let cookies = "oidc_state=my-state; oidc_nonce=my-nonce; oidc_code_verifier=my-verifier";
    let reply = send(
        &app,
        Method::GET,
        "/api/auth/oidc/callback?state=my-state",
        None,
        &[("cookie", cookies)],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::FOUND);
    assert!(
        reply.location().contains("error=oidc_missing_code"),
        "{}",
        reply.location()
    );
    let cleared = reply
        .set_cookies()
        .into_iter()
        .filter(|cookie| cookie.contains("Max-Age=0"))
        .count();
    assert_eq!(
        cleared, 3,
        "the flow cookies are single-use whatever happens"
    );
}

// go: internal/handlers/sso/oidc_flow_test.go::TestHandleSAMLFlow_Handlers
#[tokio::test]
async fn saml_flow_handlers() {
    let _env = EnvGuard::set(&[("BASE_URL", Some(""))]).await;
    let (state, _dir) = sso_state();
    let app = app(&state);
    let reply = send(&app, Method::GET, "/api/auth/saml/start", None, &[], None).await;
    assert_eq!(reply.status, StatusCode::FOUND);
    assert!(
        reply.location().contains("error=saml_not_configured"),
        "{}",
        reply.location()
    );

    let mut settings = serde_json::Map::new();
    settings.insert(
        "samlEntryPoint".into(),
        json!("https://idp.example.com/sso"),
    );
    settings.insert("samlCert".into(), json!("cert-pem"));
    state.repo.update_settings_raw(&settings).unwrap();
    let reply = send(
        &app,
        Method::GET,
        "/api/auth/saml/start",
        Some("gateway.internal"),
        &[],
        None,
    )
    .await;
    assert!(
        reply.location().contains("error=saml_base_url_required"),
        "{}",
        reply.location()
    );

    let reply = send(
        &app,
        Method::POST,
        "/api/auth/saml/acs",
        None,
        &[],
        form(&[]),
    )
    .await;
    assert_eq!(reply.status, StatusCode::FOUND);
    assert!(
        reply.location().contains("error=saml_missing_response"),
        "{}",
        reply.location()
    );
    let reply = send(
        &app,
        Method::POST,
        "/api/auth/saml/acs",
        None,
        &[],
        form(&[("SAMLResponse", "not-valid-base64!!!")]),
    )
    .await;
    assert!(
        reply.location().contains("error=saml_bad_response"),
        "{}",
        reply.location()
    );
}

// ---------- settings endpoints and the gate ----------

fn idp_discovery_router(token_status: StatusCode, token_body: &'static str) -> Router {
    Router::new().fallback(axum::routing::any(
        move |request: Request<Body>| async move {
            if request.uri().path().contains(".well-known") {
                let host = request
                    .headers()
                    .get(header::HOST)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_owned();
                return axum::Json(json!({
                    "issuer": "fake",
                    "authorization_endpoint": format!("http://{host}/authorize"),
                    "token_endpoint": format!("http://{host}/token"),
                    "jwks_uri": format!("http://{host}/keys"),
                }))
                .into_response();
            }
            (
                token_status,
                [(header::CONTENT_TYPE, "application/json")],
                token_body,
            )
                .into_response()
        },
    ))
}

fn last_test_ok(state: &SsoState, flavour: &str) -> Option<Value> {
    state
        .repo
        .get_settings_raw()
        .unwrap()
        .get("ssoLastTestOk")?
        .get(flavour)
        .cloned()
}

// go: internal/handlers/sso/sso_gate_test.go::TestHandleOidcTest_RecordsSSOTestOK
#[tokio::test]
async fn oidc_test_records_the_passing_fingerprint() {
    let (state, _dir) = sso_state();
    let idp = serve(idp_discovery_router(
        StatusCode::BAD_REQUEST,
        r#"{"error":"invalid_grant","error_description":"code is invalid"}"#,
    ))
    .await;
    let body = json!({"issuerUrl": idp, "clientId": "client-123", "clientSecret": "idp-client-secret-value"});
    let reply = send(
        &app(&state),
        Method::POST,
        "/api/auth/oidc/test",
        None,
        &[],
        json_post(&body.to_string()),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let recorded = last_test_ok(&state, "oidc").expect("pass recorded");
    assert_eq!(
        recorded["fingerprint"],
        fingerprint_oidc(&idp, "client-123", "idp-client-secret-value")
    );
    // Independently derived: SHA-256 over the newline-joined normalised fields.
    let want = hex::encode(Sha256::digest(
        format!("oidc\n{idp}\nclient-123\nidp-client-secret-value").as_bytes(),
    ));
    assert_eq!(recorded["fingerprint"], want);
    assert!(
        recorded["testedAt"]
            .as_str()
            .is_some_and(|stamp| !stamp.trim().is_empty()),
        "no testedAt"
    );
}

// go: internal/handlers/sso/sso_gate_test.go::TestHandleOidcTest_RejectedSecretRecordsNothing
#[tokio::test]
async fn oidc_test_rejected_secret_records_nothing() {
    let (state, _dir) = sso_state();
    let idp = serve(Router::new().fallback(axum::routing::any(
        |request: Request<Body>| async move {
            if request.uri().path().contains(".well-known") {
                let host = request
                    .headers()
                    .get(header::HOST)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_owned();
                return axum::Json(json!({"token_endpoint": format!("http://{host}/token")}))
                    .into_response();
            }
            (StatusCode::UNAUTHORIZED, r#"{"error":"invalid_client"}"#).into_response()
        },
    )))
    .await;
    let body = json!({"issuerUrl": idp, "clientId": "client-123", "clientSecret": "wrong-secret"});
    let reply = send(
        &app(&state),
        Method::POST,
        "/api/auth/oidc/test",
        None,
        &[],
        json_post(&body.to_string()),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert!(
        reply.body.contains(r#""ok":false"#),
        "expected ok:false, got {}",
        reply.body
    );
    assert!(
        !state
            .repo
            .get_settings_raw()
            .unwrap()
            .contains_key("ssoLastTestOk"),
        "a rejected secret must not record a pass"
    );
}

// go: internal/handlers/sso/sso_gate_test.go::TestHandleSamlTest_RecordsSSOTestOK
#[tokio::test]
async fn saml_test_records_the_issuer_default_in_the_fingerprint() {
    let (state, _dir) = sso_state();
    let entry = "https://idp.example.com/saml/sso";
    let body = json!({"samlEntryPoint": entry, "samlCert": EC_CERT});
    let reply = send(
        &app(&state),
        Method::POST,
        "/api/auth/saml/test",
        None,
        &[],
        json_post(&body.to_string()),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let recorded = last_test_ok(&state, "saml").expect("pass recorded");
    assert_eq!(
        recorded["fingerprint"],
        fingerprint_saml(entry, "urn:9router:sp", EC_CERT.trim())
    );
    let want = hex::encode(Sha256::digest(
        format!("saml\n{entry}\nurn:9router:sp\n{}", EC_CERT.trim()).as_bytes(),
    ));
    assert_eq!(recorded["fingerprint"], want);
}

// go: internal/handlers/sso/sso_test.go::TestHandleSamlTest_ValidatesConfiguration
#[tokio::test]
async fn saml_test_validates_configuration() {
    let (state, _dir) = sso_state();
    let app = app(&state);
    let post = |body: String| {
        let app = app.clone();
        async move {
            send(
                &app,
                Method::POST,
                "/api/auth/saml/test",
                None,
                &[],
                json_post(&body),
            )
            .await
        }
    };
    let reply = post("{}".into()).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.body);
    assert!(reply.body.contains("samlEntryPoint"), "{}", reply.body);
    let reply = post(r#"{"samlEntryPoint":"not-a-url","samlCert":"AAAA"}"#.into()).await;
    assert_eq!(
        reply.status,
        StatusCode::BAD_REQUEST,
        "malformed URL: {}",
        reply.body
    );
    let reply =
        post(r#"{"samlEntryPoint":"https://idp.example.com/sso","samlCert":"not-a-cert"}"#.into())
            .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.body);
    assert!(reply.body.contains("Certificate"), "{}", reply.body);
    let body = json!({"samlEntryPoint": "https://idp.example.com/sso", "samlIssuer": "urn:9router:sp", "samlCert": EC_CERT});
    let reply = send(
        &app,
        Method::POST,
        "/api/auth/saml/test",
        Some("localhost:20130"),
        &[],
        json_post(&body.to_string()),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert!(reply.body.contains(r#""certValid":true"#), "{}", reply.body);
    assert!(reply.body.contains("/api/auth/saml/acs"), "{}", reply.body);
}

// go: internal/handlers/sso/sso_test.go::TestHandleSamlMetadata_ServesServiceProviderXML
#[tokio::test]
async fn saml_metadata_serves_service_provider_xml() {
    let (state, _dir) = sso_state();
    let reply = send(
        &app(&state),
        Method::GET,
        "/api/auth/saml/metadata",
        None,
        &[],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.headers[header::CONTENT_TYPE], "application/xml");
    assert!(
        reply.body.contains(r#"entityID="urn:9router:sp""#),
        "{}",
        reply.body
    );
    assert!(reply.body.contains("/api/auth/saml/acs"), "{}", reply.body);
    assert!(reply.body.contains("md:EntityDescriptor"), "{}", reply.body);
}

// go: internal/handlers/sso/sso_test.go::TestHandleOidcTest_RequiresIssuer
#[tokio::test]
async fn oidc_test_requires_issuer() {
    let (state, _dir) = sso_state();
    let reply = send(
        &app(&state),
        Method::POST,
        "/api/auth/oidc/test",
        None,
        &[],
        json_post("{}"),
    )
    .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.body);
    assert!(
        reply.body.contains("Issuer URL is required"),
        "{}",
        reply.body
    );
}

// go: internal/handlers/sso/sso_test.go::TestFormatCertificate_AcceptsRawBase64
#[test]
fn format_certificate_accepts_pem_and_raw_base64() {
    assert!(saml::valid_certificate(EC_CERT));
    let der = saml::format_certificate(EC_CERT);
    assert!(!der.is_empty(), "expected DER bytes from PEM input");
    let raw = EC_CERT
        .trim_matches('\n')
        .replace("-----END CERTIFICATE-----", "")
        .trim_matches('\n')
        .trim_start_matches("-----BEGIN CERTIFICATE-----")
        .to_owned();
    assert!(
        !saml::format_certificate(&raw).is_empty(),
        "expected DER bytes from raw base64 input"
    );
    assert!(
        saml::format_certificate("").is_empty(),
        "empty certificate yields nothing"
    );
}

// go: internal/handlers/sso/sso_test.go::TestSSOUtils
#[tokio::test]
async fn sso_utils() {
    assert_eq!(
        super::first_non_empty(&["", "  ", "hello", "world"]),
        "hello"
    );
    assert_eq!(super::first_non_empty(&["", "   "]), "");
    let escaped = super::xml_escape("<hello & 'world' \"test\">");
    assert!(
        escaped.contains("&lt;") && escaped.contains("&amp;"),
        "{escaped}"
    );
    let response = super::write_metadata_error("something went wrong");
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let body = axum::body::to_bytes(response.into_body(), 1024)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&body).contains("<Error>something went wrong</Error>"));
}

// go: internal/handlers/sso/sso_test.go::TestOIDC_FetchDiscoveryAndProbeHonorContextCancel
#[tokio::test]
async fn oidc_calls_honor_cancellation() {
    let server = serve(Router::new().fallback(axum::routing::any(|| async {
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        "late"
    })))
    .await;
    let http = reqwest::Client::new();
    let started = std::time::Instant::now();
    let discovery = tokio::time::timeout(
        std::time::Duration::from_millis(40),
        oidc::fetch_discovery(&http, &server),
    )
    .await;
    assert!(
        discovery.is_err(),
        "fetch_discovery must stop when its future is dropped"
    );
    let probe = tokio::time::timeout(
        std::time::Duration::from_millis(40),
        oidc::probe_client_secret(
            &http,
            &format!("{server}/token"),
            "cid",
            "csec",
            "https://app.example/cb",
        ),
    )
    .await;
    assert!(
        probe.is_err(),
        "probe_client_secret must stop when its future is dropped"
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(1));
}

#[test]
fn gate_blocks_untested_sso_only_configurations() {
    use super::{check_sso_only_gate, needs_sso_gate};
    let object = |value: Value| value.as_object().unwrap().clone();
    assert!(needs_sso_gate(&object(json!({"authMode": "oidc"}))));
    assert!(needs_sso_gate(&object(json!({"samlCert": "x"}))));
    assert!(!needs_sso_gate(&object(
        json!({"authMode": "password", "theme": "dark"})
    )));
    assert!(check_sso_only_gate(&object(json!({"authMode": "password"}))).is_ok());
    let incomplete = check_sso_only_gate(&object(
        json!({"authMode": "oidc", "oidcIssuerUrl": "https://i"}),
    ))
    .unwrap_err();
    assert!(
        incomplete.contains("oidcClientId") && incomplete.contains("oidcClientSecret"),
        "{incomplete}"
    );
    let mut merged = object(json!({
        "authMode": "oidc", "oidcIssuerUrl": "https://i", "oidcClientId": "c", "oidcClientSecret": "s",
    }));
    assert!(
        check_sso_only_gate(&merged)
            .unwrap_err()
            .contains("has not passed a connection test")
    );
    merged.insert(
        "ssoLastTestOk".into(),
        json!({"oidc": {"fingerprint": fingerprint_oidc("https://i", "c", "s")}}),
    );
    assert!(check_sso_only_gate(&merged).is_ok());
    merged.insert("oidcClientSecret".into(), json!("changed"));
    assert!(
        check_sso_only_gate(&merged).is_err(),
        "a pass must not carry over to a different secret"
    );
}

#[test]
fn saml_admits_what_a_busbar_database_admits() {
    let idp = idp1();
    let mut settings = serde_json::Map::new();
    settings.insert("samlEntryPoint".into(), json!("https://idp.example.com/sso"));
    settings.insert("samlCert".into(), json!(idp.cert_pem));
    // Busbar's key, pointing the email at another attribute.
    settings.insert("samlAttributeEmail".into(), json!("name"));
    let cfg = super::saml::read_saml_settings(&settings).expect("configured");
    // Busbar's IdPs name the SP entity ID as audience, not the ACS URL.
    let sign = |audience: &str| {
        idp.signed_response("u@example.com", "other@example.com", audience, "_req1", five_minutes())
    };
    let profile = verify_saml_assertion(&sign("urn:9router:sp"), &cfg, ACS, "_req1").expect("admitted");
    assert_eq!(profile.email, "other@example.com");
    assert!(verify_saml_assertion(&sign("urn:another:sp"), &cfg, ACS, "_req1").is_err());
}

/// Runs a whole OIDC login (start, provider, callback) with these claims over the usual ones.
async fn oidc_login(state: &SsoState, claims: Value) -> Reply {
    let idp = TestIdp::start(IDP1_KEY).await;
    let jwks = idp.jwks_uri();
    let token = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let answer = token.clone();
    let issuer = serve(Router::new().fallback(axum::routing::any(
        move |request: Request<Body>| {
            let (jwks, answer) = (jwks.clone(), answer.clone());
            async move {
                if request.uri().path().contains(".well-known") {
                    let host = request.headers()[header::HOST].to_str().unwrap().to_owned();
                    return axum::Json(json!({
                        "issuer": ISSUER, "jwks_uri": jwks,
                        "authorization_endpoint": format!("http://{host}/auth"),
                        "token_endpoint": format!("http://{host}/token"),
                    }));
                }
                axum::Json(json!({"id_token": *answer.lock().unwrap()}))
            }
        },
    )))
    .await;
    let settings = json!({"authMode": "oidc", "oidcIssuerUrl": issuer, "oidcClientId": AUDIENCE, "oidcClientSecret": "fake-secret"});
    state.repo.update_settings_raw(settings.as_object().unwrap()).unwrap();
    let app = app(state);
    let start = send(&app, Method::GET, "/api/auth/oidc/start", None, &[], None).await;
    let Some(state_token) = start.cookie_value("oidc_state") else {
        return start;
    };
    let mut all = TestIdp::valid_claims();
    all["nonce"] = json!(start.cookie_value("oidc_nonce").unwrap());
    all.as_object_mut().unwrap().extend(claims.as_object().unwrap().clone());
    *token.lock().unwrap() = idp.sign(&all);
    let cookies = start
        .set_cookies()
        .iter()
        .map(|cookie| cookie.split(';').next().unwrap().to_owned())
        .collect::<Vec<_>>()
        .join("; ");
    let uri = format!("/api/auth/oidc/callback?code=abc&state={state_token}");
    send(&app, Method::GET, &uri, None, &[("cookie", &cookies)], None).await
}

fn allow(state: &SsoState, list: Value) {
    let update = json!({"ssoAllowedEmails": list});
    state.repo.update_settings_raw(update.as_object().unwrap()).unwrap();
}

fn assert_refused(reply: &Reply, reason: &str) {
    assert!(reply.cookie_value("auth_token").is_none(), "session issued, want {reason}");
    assert!(reply.location().contains(reason), "want {reason}, got {}", reply.location());
}

fn password_off(state: &SsoState) -> bool {
    crate::sso_password_disabled(&state.repo.get_settings_raw().unwrap()).is_some()
}

#[tokio::test]
async fn oidc_login_admits_only_verified_addresses_on_the_list() {
    let _env = EnvGuard::set(&[("BASE_URL", Some("https://gateway.example.com"))]).await;
    let (state, _dir) = sso_state();
    let verified = json!({"email_verified": true});
    // An install from before the list existed: SSO names the setting, the password works.
    assert_refused(&oidc_login(&state, verified.clone()).await, "ssoAllowedEmails");
    assert!(!password_off(&state), "locked out by an empty list");

    allow(&state, json!(["someone@example.com", "example.org"]));
    assert_refused(&oidc_login(&state, verified.clone()).await, "is+not+in");
    allow(&state, json!(["Operator@Example.com"]));
    assert_refused(&oidc_login(&state, json!({})).await, "marks+as+verified");
    assert_refused(&oidc_login(&state, json!({"email_verified": false})).await, "marks+as+verified");
    // A login name the user picked is not an address the provider verified.
    let name = json!({"email": "", "preferred_username": "operator@example.com", "email_verified": true});
    assert_refused(&oidc_login(&state, name).await, "marks+as+verified");
    assert!(!password_off(&state), "locked out before anyone on the list got in");

    let reply = oidc_login(&state, verified.clone()).await;
    assert_eq!(reply.location(), "/dashboard");
    assert!(reply.cookie_value("auth_token").is_some());
    assert!(password_off(&state));

    // A domain admits its addresses, not those of a subdomain or a look-alike.
    allow(&state, json!(["example.com"]));
    assert!(!password_off(&state), "a new list has to prove itself again");
    for email in ["a@sub.example.com", "a@notexample.com", "a@evil.com@example.com"] {
        let claims = json!({"email": email, "email_verified": "true"});
        assert_refused(&oidc_login(&state, claims).await, "error=");
    }
    assert_eq!(oidc_login(&state, verified).await.location(), "/dashboard");
}

#[tokio::test]
async fn saml_login_admits_only_addresses_on_the_list() {
    let _env = EnvGuard::set(&[("BASE_URL", Some("https://gateway.example.com"))]).await;
    let (state, _dir) = sso_state();
    let idp = idp1();
    let settings = json!({"authMode": "saml", "samlEntryPoint": "https://idp.example.com/sso", "samlCert": idp.cert_pem});
    state.repo.update_settings_raw(settings.as_object().unwrap()).unwrap();
    let app = app(&state);
    let login = |raw: Vec<u8>| {
        let app = app.clone();
        async move {
            let body = form(&[("SAMLResponse", &STANDARD.encode(raw))]);
            send(&app, Method::POST, "/api/auth/saml/acs", None, &[("cookie", "saml_state=_req1")], body).await
        }
    };
    let signed = |email: &str| idp.signed_response(email, "", ACS, "_req1", five_minutes());

    let start = send(&app, Method::GET, "/api/auth/saml/start", None, &[], None).await;
    assert_refused(&start, "ssoAllowedEmails");
    assert_refused(&login(signed("user@example.com")).await, "ssoAllowedEmails");
    assert!(!password_off(&state), "locked out by an empty list");

    allow(&state, json!(["example.com"]));
    assert_refused(&login(signed("user@example.org")).await, "is+not+in");
    let says_no = idp.assertion("_a", "user@example.com", "", Some(ACS), &SamlIdp::valid_conditions(five_minutes()))
        .replace("</saml:AttributeStatement>", r#"<saml:Attribute Name="email_verified"><saml:AttributeValue>false</saml:AttributeValue></saml:Attribute></saml:AttributeStatement>"#);
    let says_no = idp.sign(&idp.response("_req1", &says_no), "_resp1");
    assert_refused(&login(says_no.into_bytes()).await, "marks+as+verified");
    // Canonical XML leaves comments out, so one added later keeps the signature valid.
    let split = String::from_utf8(signed("user@example.com.evil.org")).unwrap();
    let split = split.replace("example.com.evil", "example.com<!---->.evil");
    assert_refused(&login(split.into_bytes()).await, "is+not+in");

    assert_eq!(login(signed("user@example.com")).await.location(), "/dashboard");
    assert!(password_off(&state));
}

#[test]
fn allowed_list_is_normalized_and_refuses_what_it_cannot_match() {
    use super::normalize_allowed;
    let list = normalize_allowed(&json!("You@Example.com, @example.org\nexample.org")).unwrap();
    assert_eq!(list, json!(["example.org", "you@example.com"]));
    for bad in ["*", "*.example.com", "example", "a@b", "a@b.com@c.com"] {
        assert!(normalize_allowed(&json!([bad])).unwrap_err().contains("ssoAllowedEmails"), "{bad}");
    }
}
