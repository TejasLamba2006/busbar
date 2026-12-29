//! SAML 2.0 SP: configuration test, SP metadata, redirect-binding login start and the ACS that
//! verifies the signed assertion (Go `sso.go`, `saml_flow.go`).
//!
//! The signature is verified with xml-sec rather than by hand: XML Signature Wrapping is the
//! attack this flow exists to survive, and a hand-rolled verifier is how that bug ships. The
//! assertion the claims are read from must be one a valid signature covers.

use super::{
    MAX_SSO_BODY_BYTES, SAML_ACS_PATH, SAML_METADATA_PATH, SsoState, append_cookie, expired_cookie,
    first_non_empty, flow_cookie, is_secure_request, origin_is_trustworthy, public_origin,
    random_url_token, read_cookie, read_settings, redirect, redirect_to_login_error,
    session_cookie_for, setting_str, write_error, write_metadata_error, xml_escape,
};
use crate::sso::access::{EMPTY_LIST, check_allowed, list_is_empty, record_login};
use crate::sso::gate::{DEFAULT_SAML_ISSUER, fingerprint_saml, record_sso_test_ok};
use axum::{
    Json,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use chrono::{DateTime, Duration, Utc};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::io::Write;

const STATE_COOKIE: &str = "saml_state";
const ASSERTION_NS: &str = "urn:oasis:names:tc:SAML:2.0:assertion";

pub(crate) struct SamlSettings {
    pub entry_point: String,
    pub issuer: String,
    pub cert: String,
    /// Assertion attributes read first for the identity; the common claim names follow.
    pub email_attribute: String,
    pub name_attribute: String,
}

/// Busbar `pickSamlEmail` / `pickSamlDisplayName` claim names, in its order, then the OIDs Go
/// knew. `nameid` stands for the subject's `NameID`.
const EMAIL_CLAIMS: &[&str] = &[
    "email",
    "emailaddress",
    "mail",
    "nameid",
    "upn",
    "http://schemas.xmlsoap.org/ws/2005/05/identity/claims/emailaddress",
    "http://schemas.xmlsoap.org/ws/2005/05/identity/claims/nameidentifier",
    "http://schemas.xmlsoap.org/ws/2005/05/identity/claims/upn",
    "urn:oid:0.9.2342.19200300.100.1.3",
];
/// The claims that hold an email address and not only a login name.
const ADDRESS_CLAIMS: &[&str] = &[
    "email",
    "emailaddress",
    "mail",
    "http://schemas.xmlsoap.org/ws/2005/05/identity/claims/emailaddress",
    "urn:oid:0.9.2342.19200300.100.1.3",
];
const EMAIL_NAME_ID: &str = "urn:oasis:names:tc:SAML:1.1:nameid-format:emailAddress";
const NAME_CLAIMS: &[&str] = &[
    "displayname",
    "name",
    "cn",
    "commonname",
    "http://schemas.xmlsoap.org/ws/2005/05/identity/claims/name",
    "http://schemas.xmlsoap.org/ws/2005/05/identity/claims/givenname",
    "urn:oid:2.16.840.1.113730.3.1.241",
];

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct SamlProfile {
    pub name_id: String,
    pub email: String,
    pub name: String,
    /// The address the provider vouches for by signing it as an email address. SAML has no
    /// standard "verified" claim, but one that says no is believed.
    pub verified_email: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct TestRequest {
    saml_entry_point: String,
    saml_issuer: String,
    saml_cert: String,
}

/// The configured SAML client, or `None` when the install has not configured one.
pub(crate) fn read_saml_settings(settings: &Map<String, Value>) -> Option<SamlSettings> {
    let trimmed = |key: &str| setting_str(settings, key).trim().to_owned();
    let (entry_point, cert) = (trimmed("samlEntryPoint"), trimmed("samlCert"));
    if entry_point.is_empty() || cert.is_empty() {
        return None;
    }
    // Go's key, else Busbar's.
    let attribute = |go: &str, busbar: &str, default: &str| {
        [trimmed(go), trimmed(busbar)]
            .into_iter()
            .find(|value| !value.is_empty())
            .unwrap_or_else(|| default.to_owned())
    };
    Some(SamlSettings {
        entry_point,
        issuer: trimmed("samlIssuer"),
        cert,
        email_attribute: attribute("samlEmailAttribute", "samlAttributeEmail", "email"),
        name_attribute: attribute("samlNameAttribute", "samlAttributeName", "name"),
    })
}

/// Busbar's `settings.baseUrl`, else `BASE_URL`: the two origins an operator pins. `None` leaves
/// only the request's own `Host`, which a caller can forge.
fn pinned_origin(settings: &Map<String, Value>, headers: &HeaderMap) -> Option<String> {
    let configured = setting_str(settings, "baseUrl");
    let configured = configured.trim().trim_end_matches('/');
    if !configured.is_empty() {
        return Some(configured.to_owned());
    }
    origin_is_trustworthy().then(|| public_origin(headers))
}

// ---------- certificates ----------

/// Normalises a certificate to DER bytes: strips the PEM armour, keeps the base64 alphabet, then
/// decodes (mirrors Next's `formatX509Certificate`). Empty when nothing usable remains.
pub(crate) fn format_certificate(cert: &str) -> Vec<u8> {
    if cert.trim().is_empty() {
        return Vec::new();
    }
    let body: String = cert
        .replace("-----BEGIN CERTIFICATE-----", "")
        .replace("-----END CERTIFICATE-----", "")
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '/' | '='))
        .collect();
    STANDARD.decode(body).unwrap_or_default()
}

fn parses_as_certificate(der: &[u8]) -> bool {
    !der.is_empty()
        && xml_sec::xmldsig::parse_x509_certificate_with_resources(der, &Default::default()).is_ok()
}

/// Accepts a PEM block or raw base64 DER and reports whether it parses as an X.509 certificate.
pub(crate) fn valid_certificate(cert: &str) -> bool {
    parses_as_certificate(&format_certificate(cert))
}

/// A PEM certificate with or without the armour, and with literal `\n` from a settings row
/// pasted from JSON. Returns DER.
pub(crate) fn parse_saml_cert(raw: &str) -> Result<Vec<u8>, String> {
    let text = raw.replace("\\n", "\n");
    let body: String = text
        .replace("-----BEGIN CERTIFICATE-----", "")
        .replace("-----END CERTIFICATE-----", "")
        .split_whitespace()
        .collect();
    let der = STANDARD
        .decode(body)
        .map_err(|_| "saml: certificate is not PEM".to_owned())?;
    if !parses_as_certificate(&der) {
        return Err("saml: parse certificate: not an X.509 certificate".into());
    }
    Ok(der)
}

// ---------- settings endpoints ----------

/// POST /api/auth/saml/test: validates the SSO URL, SP issuer and IdP certificate.
pub(super) async fn handle_test(
    State(state): State<SsoState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let request: TestRequest =
        serde_json::from_slice(&body[..body.len().min(MAX_SSO_BODY_BYTES)]).unwrap_or_default();
    let settings = read_settings(&state).await.unwrap_or_default();
    let entry_point = first_non_empty(&[
        &request.saml_entry_point,
        &setting_str(&settings, "samlEntryPoint"),
    ])
    .trim()
    .to_owned();
    let issuer = first_non_empty(&[
        &request.saml_issuer,
        &setting_str(&settings, "samlIssuer"),
        DEFAULT_SAML_ISSUER,
    ])
    .trim()
    .to_owned();
    let cert = first_non_empty(&[&request.saml_cert, &setting_str(&settings, "samlCert")])
        .trim()
        .to_owned();
    if entry_point.is_empty() {
        return write_error(
            StatusCode::BAD_REQUEST,
            "Single Sign-On Service URL (samlEntryPoint) is required",
        );
    }
    if !is_request_uri(&entry_point) {
        return write_error(
            StatusCode::BAD_REQUEST,
            "Single Sign-On Service URL must be a valid URL",
        );
    }
    if issuer.is_empty() {
        return write_error(
            StatusCode::BAD_REQUEST,
            "SP Entity ID / Issuer (samlIssuer) is required",
        );
    }
    if cert.is_empty() {
        return write_error(
            StatusCode::BAD_REQUEST,
            "IdP X.509 Certificate (samlCert) is required",
        );
    }
    if !valid_certificate(&cert) {
        return write_error(
            StatusCode::BAD_REQUEST,
            "Invalid IdP X.509 Certificate format",
        );
    }
    // Record the pass so the SSO-only gate can allow this exact configuration later.
    let repo = state.repo.clone();
    let fingerprint = fingerprint_saml(&entry_point, &issuer, &cert);
    let recorded =
        tokio::task::spawn_blocking(move || record_sso_test_ok(&repo, "saml", &fingerprint)).await;
    if !matches!(recorded, Ok(Ok(()))) {
        return write_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to record the SSO test result",
        );
    }
    let origin = pinned_origin(&settings, &headers).unwrap_or_else(|| public_origin(&headers));
    Json(json!({
        "ok": true,
        "samlEntryPoint": entry_point,
        "samlIssuer": issuer,
        "certValid": true,
        "acsUrl": format!("{origin}{SAML_ACS_PATH}"),
        "metadataUrl": format!("{origin}{SAML_METADATA_PATH}"),
        "message": "SAML 2.0 configuration verified successfully.",
    }))
    .into_response()
}

/// Go's `url.ParseRequestURI`: an absolute URI or an absolute path.
fn is_request_uri(value: &str) -> bool {
    url::Url::parse(value).is_ok() || value.starts_with('/')
}

/// The SP metadata document IdPs expect.
pub(crate) fn sp_metadata_xml(issuer: &str, acs_url: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<md:EntityDescriptor xmlns:md=\"urn:oasis:names:tc:SAML:2.0:metadata\" entityID=\"{}\">\n  <md:SPSSODescriptor AuthnRequestsSigned=\"false\" WantAssertionsSigned=\"false\" protocolSupportEnumeration=\"urn:oasis:names:tc:SAML:2.0:protocol\">\n    <md:NameIDFormat>urn:oasis:names:tc:SAML:1.1:nameid-format:emailAddress</md:NameIDFormat>\n    <md:AssertionConsumerService Binding=\"urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST\" Location=\"{}\" index=\"0\"/>\n  </md:SPSSODescriptor>\n</md:EntityDescriptor>\n",
        xml_escape(issuer),
        xml_escape(acs_url)
    )
}

/// GET /api/auth/saml/metadata
pub(super) async fn handle_metadata(State(state): State<SsoState>, headers: HeaderMap) -> Response {
    let Some(settings) = read_settings(&state).await else {
        return write_metadata_error("failed to read settings");
    };
    let issuer = match setting_str(&settings, "samlIssuer") {
        issuer if issuer.is_empty() => DEFAULT_SAML_ISSUER.to_owned(),
        issuer => issuer,
    };
    let origin = pinned_origin(&settings, &headers).unwrap_or_else(|| public_origin(&headers));
    let acs_url = format!("{origin}{SAML_ACS_PATH}");
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/xml"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        sp_metadata_xml(&issuer, &acs_url),
    )
        .into_response()
}

// ---------- login flow ----------

/// Raw-deflate then base64, which is what the SAML redirect binding specifies.
pub(crate) fn deflate_base64(payload: &[u8]) -> Option<String> {
    let mut encoder =
        flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(payload).ok()?;
    let deflated = encoder.finish().ok()?;
    (!deflated.is_empty()).then(|| STANDARD.encode(deflated))
}

/// GET /api/auth/saml/start: builds an AuthnRequest and redirects to the IdP.
pub(super) async fn handle_start(State(state): State<SsoState>, headers: HeaderMap) -> Response {
    let settings = read_settings(&state).await.unwrap_or_default();
    let Some(cfg) = read_saml_settings(&settings) else {
        return redirect_to_login_error("saml_not_configured");
    };
    // The AssertionConsumerServiceURL is what the IdP puts in the assertion's Audience: deriving
    // it from a request header lets a forged Host move the audience to an attacker's host.
    let Some(origin) = pinned_origin(&settings, &headers) else {
        return redirect_to_login_error("saml_base_url_required");
    };
    if list_is_empty(&settings) {
        return redirect_to_login_error(EMPTY_LIST);
    }
    let acs_url = format!("{origin}{SAML_ACS_PATH}");
    let request_id = format!("_{}", random_url_token(24));
    let issue_instant = Utc::now().format("%Y-%m-%dT%H:%M:%SZ");
    let issuer = entity_id(&cfg);
    let authn_request = format!(
        "<samlp:AuthnRequest xmlns:samlp=\"urn:oasis:names:tc:SAML:2.0:protocol\" xmlns:saml=\"urn:oasis:names:tc:SAML:2.0:assertion\" ID=\"{}\" Version=\"2.0\" IssueInstant=\"{issue_instant}\" Destination=\"{}\" ProtocolBinding=\"urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST\" AssertionConsumerServiceURL=\"{}\"><saml:Issuer>{}</saml:Issuer><samlp:NameIDPolicy Format=\"urn:oasis:names:tc:SAML:1.1:nameid-format:emailAddress\" AllowCreate=\"true\"/></samlp:AuthnRequest>",
        xml_escape(&request_id),
        xml_escape(&cfg.entry_point),
        xml_escape(&acs_url),
        xml_escape(issuer),
    );
    let Some(encoded) = deflate_base64(authn_request.as_bytes()) else {
        return redirect_to_login_error("saml_request_build_failed");
    };
    let separator = if cfg.entry_point.contains('?') {
        '&'
    } else {
        '?'
    };
    let mut response = redirect(&format!(
        "{}{separator}SAMLRequest={}",
        cfg.entry_point,
        urlencoding_component(&encoded)
    ));
    append_cookie(
        &mut response,
        &flow_cookie(STATE_COOKIE, &request_id, is_secure_request(&headers)),
    );
    response
}

/// Go's `url.QueryEscape`.
fn urlencoding_component(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

/// POST /api/auth/saml/acs: verifies the assertion and opens a dashboard session.
pub(super) async fn handle_acs(
    State(state): State<SsoState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let mut response = acs(&state, &headers, &body).await;
    append_cookie(
        &mut response,
        &expired_cookie(STATE_COOKIE, is_secure_request(&headers)),
    );
    response
}

async fn acs(state: &SsoState, headers: &HeaderMap, body: &[u8]) -> Response {
    let stored_request_id = read_cookie(headers, STATE_COOKIE);
    let form: std::collections::HashMap<String, String> =
        url::form_urlencoded::parse(&body[..body.len().min(10 << 20)])
            .into_owned()
            .collect();
    let encoded = form
        .get("SAMLResponse")
        .map(String::as_str)
        .unwrap_or_default();
    if encoded.is_empty() {
        return redirect_to_login_error("saml_missing_response");
    }
    let Ok(raw) = STANDARD.decode(encoded) else {
        return redirect_to_login_error("saml_bad_response");
    };
    let settings = read_settings(state).await.unwrap_or_default();
    let Some(cfg) = read_saml_settings(&settings) else {
        return redirect_to_login_error("saml_not_configured");
    };
    let Some(origin) = pinned_origin(&settings, headers) else {
        tracing::warn!("saml acs refused: BASE_URL is unset");
        return redirect_to_login_error("saml_base_url_required");
    };
    let acs_url = format!("{origin}{SAML_ACS_PATH}");
    let profile = match verify_saml_assertion(&raw, &cfg, &acs_url, &stored_request_id) {
        Ok(profile) => profile,
        Err(error) => {
            tracing::warn!(%error, "saml assertion rejected");
            return redirect_to_login_error("saml_invalid_response");
        }
    };
    if let Err(reason) = check_allowed(&settings, profile.verified_email.as_deref()) {
        tracing::warn!(reason, "saml login refused");
        return redirect_to_login_error(reason);
    }
    let email = profile.verified_email.unwrap_or(profile.email);
    let Ok(cookie) = session_cookie_for(state, headers, false, email, profile.name).await
    else {
        return redirect_to_login_error("saml_session_failed");
    };
    record_login(state, &settings, "saml").await;
    let mut response = redirect("/dashboard");
    append_cookie(&mut response, &cookie);
    response
}

// ---------- assertion verification ----------

struct ParsedAssertion {
    identity: xml_sec::NodeIdentity,
    name_id: String,
    name_id_format: String,
    not_before: String,
    not_on_or_after: String,
    audiences: Vec<String>,
    attributes: Vec<(String, Vec<String>)>,
    in_response_to: String,
}

fn parse_assertion(doc: &xml_sec::XmlDocument) -> Result<ParsedAssertion, String> {
    // The DOM node type is not nameable outside xml-sec, hence macros instead of helper fns.
    macro_rules! is {
        ($node:expr, $name:expr) => {
            $node.has_tag_name((Some(ASSERTION_NS), $name))
        };
    }
    macro_rules! text {
        ($node:expr) => {
            // Every text child: a comment, which the signature does not cover, splits the text,
            // and `me@corp.com<!---->.evil.com` must not read as `me@corp.com`.
            $node
                .children()
                .filter_map(|child| child.is_text().then(|| child.text().unwrap_or_default()))
                .collect::<String>()
        };
    }
    doc.with_view(|view| {
        let root = view.document().root_element();
        // The first InResponseTo found, root first.
        let in_response_to = root
            .descendants()
            .find_map(|node| {
                node.attribute("InResponseTo")
                    .filter(|value| !value.is_empty())
            })
            .unwrap_or_default()
            .to_owned();
        let mut assertions = root.descendants().filter(|node| is!(node, "Assertion"));
        let assertion = assertions
            .next()
            .ok_or("saml: response carries no assertion")?;
        if assertions.next().is_some() {
            return Err("saml: response carries more than one assertion".to_owned());
        }
        let name_id_node = assertion
            .descendants()
            .find(|node| is!(node, "Subject"))
            .and_then(|subject| subject.descendants().find(|node| is!(node, "NameID")));
        let name_id_format = name_id_node
            .and_then(|node| node.attribute("Format"))
            .unwrap_or_default()
            .to_owned();
        let name_id = name_id_node.map(|node| text!(node)).unwrap_or_default();
        let conditions = assertion.descendants().find(|node| is!(node, "Conditions"));
        let not_before = conditions
            .and_then(|node| node.attribute("NotBefore"))
            .unwrap_or_default()
            .to_owned();
        let not_on_or_after = conditions
            .and_then(|node| node.attribute("NotOnOrAfter"))
            .unwrap_or_default()
            .to_owned();
        let audiences = assertion
            .descendants()
            .filter(|node| is!(node, "Audience"))
            .map(|node| text!(node))
            .collect();
        let attributes = assertion
            .descendants()
            .filter(|node| is!(node, "Attribute"))
            .map(|attribute| {
                let values = attribute
                    .children()
                    .filter(|child| is!(child, "AttributeValue"))
                    .map(|child| text!(child))
                    .collect();
                (
                    attribute.attribute("Name").unwrap_or_default().to_owned(),
                    values,
                )
            })
            .collect();
        Ok(ParsedAssertion {
            identity: view
                .identity_of(assertion)
                .map_err(|error| format!("saml: {error}"))?,
            name_id: name_id.trim().to_owned(),
            name_id_format,
            not_before,
            not_on_or_after,
            audiences,
            attributes,
            in_response_to,
        })
    })
}

/// The validity window, fail-closed: `NotBefore` is optional (two minutes of skew), `NotOnOrAfter`
/// is mandatory.
fn check_conditions(assertion: &ParsedAssertion) -> Result<(), String> {
    let now = Utc::now();
    let not_before = assertion.not_before.trim();
    if !not_before.is_empty() {
        let parsed = DateTime::parse_from_rfc3339(not_before)
            .map_err(|error| format!("saml: malformed NotBefore condition: {error}"))?;
        if now < parsed.with_timezone(&Utc) - Duration::minutes(2) {
            return Err("saml: assertion is not valid yet".into());
        }
    }
    let not_after = assertion.not_on_or_after.trim();
    if not_after.is_empty() {
        return Err("saml: assertion carries no NotOnOrAfter condition".into());
    }
    let parsed = DateTime::parse_from_rfc3339(not_after)
        .map_err(|error| format!("saml: malformed NotOnOrAfter condition: {error}"))?;
    if now >= parsed.with_timezone(&Utc) {
        return Err("saml: assertion has expired".into());
    }
    Ok(())
}

/// Our SP entity ID, which an IdP names as issuer of the request and audience of the answer.
fn entity_id(cfg: &SamlSettings) -> &str {
    if cfg.issuer.is_empty() {
        DEFAULT_SAML_ISSUER
    } else {
        &cfg.issuer
    }
}

/// Fail-closed on a missing restriction: an assertion with no `<Audience>` is the shape an
/// attacker controls most cheaply, and accepting it would let the signature alone authorise a
/// session at every SP that shares the IdP's signing key (SAML Core §2.5.1.4).
fn check_audience(
    assertion: &ParsedAssertion,
    acs_url: &str,
    entity_id: &str,
) -> Result<(), String> {
    if assertion.audiences.is_empty() {
        return Err("saml: assertion carries no AudienceRestriction".into());
    }
    // Go names the ACS URL, Busbar (node-saml) the entity ID.
    if assertion
        .audiences
        .iter()
        .any(|audience| [acs_url, entity_id].contains(&audience.trim()))
    {
        Ok(())
    } else {
        Err("saml: audience does not include this service".into())
    }
}

/// Validates the signature and reads the identity out of the assertion. The signature is checked
/// against the document before any claim is trusted, and the assertion read is the one it covers.
pub(crate) fn verify_saml_assertion(
    raw: &[u8],
    cfg: &SamlSettings,
    acs_url: &str,
    expected_request_id: &str,
) -> Result<SamlProfile, String> {
    let cert = parse_saml_cert(&cfg.cert)?;
    // One parse: node identities are only meaningful within the document that produced them.
    let document = xml_sec::XmlDocument::parse_bytes(raw)
        .map_err(|error| format!("saml: parse response: {error}"))?;
    let assertion = parse_assertion(&document)?;
    let resolver = xml_sec::xmldsig::DefaultKeyResolver::new(xml_sec::xmldsig::KeyResolverConfig {
        trusted_certs: vec![cert],
        ..Default::default()
    });
    let verified = xml_sec::xmldsig::VerifyContext::new()
        .policy(xml_sec::policy::VerificationPolicy::default())
        .key_resolver(&resolver)
        .verify_all(&document)
        .map_err(|error| format!("saml: signature does not verify: {error}"))?;
    if verified.signatures().is_empty() || !verified.all_valid() {
        return Err("saml: signature does not verify".into());
    }
    if !verified
        .covers_element(&document, assertion.identity)
        .map_err(|error| format!("saml: signature does not verify: {error}"))?
    {
        return Err("saml: signature does not cover the assertion".into());
    }
    // Replay: an assertion from a different login attempt is not this login. Fail-closed: an
    // assertion that does not name the request this server started was not minted for it.
    if !expected_request_id.is_empty() {
        if assertion.in_response_to.is_empty() {
            return Err("saml: assertion carries no InResponseTo".into());
        }
        if assertion.in_response_to != expected_request_id {
            return Err(
                "saml: InResponseTo does not match the request that started this login".into(),
            );
        }
    }
    check_conditions(&assertion)?;
    check_audience(&assertion, acs_url, entity_id(cfg))?;

    // The first non-empty value of the first of `names` the assertion carries.
    let claim = |configured: &str, names: &[&str]| {
        std::iter::once(configured)
            .chain(names.iter().copied())
            .find_map(|wanted| {
                if wanted.eq_ignore_ascii_case("nameid") {
                    return Some(assertion.name_id.clone()).filter(|id| !id.is_empty());
                }
                assertion
                    .attributes
                    .iter()
                    .filter(|(name, _)| name.trim().eq_ignore_ascii_case(wanted))
                    .find_map(|(_, values)| values.first().map(|value| value.trim()))
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned)
            })
    };
    let email = claim(&cfg.email_attribute, EMAIL_CLAIMS).unwrap_or_default();
    let name = claim(&cfg.name_attribute, NAME_CLAIMS)
        .or_else(|| {
            let part = |names: &[&str]| claim(names[0], &names[1..]).unwrap_or_default();
            let full = format!("{} {}", part(&["givenName"]), part(&["sn", "surname"]));
            Some(full.trim().to_owned()).filter(|full| !full.is_empty())
        })
        .unwrap_or_else(|| email.clone());
    let denied = claim("email_verified", &["emailVerified"])
        .is_some_and(|value| !value.eq_ignore_ascii_case("true"));
    let verified_email = claim(&cfg.email_attribute, ADDRESS_CLAIMS)
        .or_else(|| {
            (assertion.name_id_format == EMAIL_NAME_ID).then(|| assertion.name_id.clone())
        })
        .filter(|_| !denied);
    let profile = SamlProfile {
        name_id: assertion.name_id.clone(),
        email,
        name,
        verified_email,
    };
    if profile.email.is_empty() && profile.name_id.is_empty() {
        return Err("saml: assertion carries no identity".into());
    }
    Ok(profile)
}
