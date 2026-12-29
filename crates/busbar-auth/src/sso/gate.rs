//! SSO-only lockout gate (Go `sso_gate.go`): a settings write may only switch to an SSO-only auth
//! mode when the IdP configuration is complete and has passed a connection test.

use chrono::{SecondsFormat, Utc};
use busbar_db::repo::Repo;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

/// Settings key recording the last configuration each SSO test endpoint proved. Server-managed:
/// the dashboard can neither write nor read it back, so a test pass cannot be forged.
pub const SSO_LAST_TEST_OK_KEY: &str = "ssoLastTestOk";
/// SP entity id the SAML test answers with when `samlIssuer` is blank.
pub(crate) const DEFAULT_SAML_ISSUER: &str = "urn:9router:sp";

const IDP_SETTING_KEYS: [&str; 7] = [
    "samlEntryPoint",
    "samlIssuer",
    "samlCert",
    "oidcIssuerUrl",
    "oidcClientId",
    "oidcClientSecret",
    "ssoType",
];

/// Modes that reject password login: where a broken IdP configuration locks the operator out.
fn is_sso_only_mode(mode: &str) -> bool {
    matches!(
        mode.trim().to_ascii_lowercase().as_str(),
        "sso" | "saml" | "oidc"
    )
}

fn setting<'a>(settings: &'a Map<String, Value>, key: &str) -> &'a str {
    settings
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// A settings payload must pass [`check_sso_only_gate`] when it switches to an SSO-only mode or
/// edits an IdP field.
pub fn needs_sso_gate(updates: &Map<String, Value>) -> bool {
    is_sso_only_mode(setting(updates, "authMode"))
        || IDP_SETTING_KEYS
            .iter()
            .any(|key| updates.contains_key(*key))
}

/// The active SSO flavour: an explicit `ssoType` wins, the legacy `saml` authMode implies saml.
pub(super) fn sso_type_for(merged: &Map<String, Value>) -> &'static str {
    match setting(merged, "ssoType")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "saml" => "saml",
        "oidc" => "oidc",
        _ if setting(merged, "authMode")
            .trim()
            .eq_ignore_ascii_case("saml") =>
        {
            "saml"
        }
        _ => "oidc",
    }
}

fn required_fields(merged: &Map<String, Value>, sso_type: &str) -> Vec<&'static str> {
    let keys: [&'static str; 3] = if sso_type == "saml" {
        ["samlEntryPoint", "samlIssuer", "samlCert"]
    } else {
        ["oidcIssuerUrl", "oidcClientId", "oidcClientSecret"]
    };
    keys.into_iter()
        .filter(|key| setting(merged, key).trim().is_empty())
        .collect()
}

/// SHA-256 over the trimmed field values joined by newlines. The client secret itself is never
/// stored, only this hash.
fn fingerprint(parts: &[&str]) -> String {
    let joined = parts
        .iter()
        .map(|part| part.trim())
        .collect::<Vec<_>>()
        .join("\n");
    hex::encode(Sha256::digest(joined.as_bytes()))
}

pub fn fingerprint_oidc(issuer_url: &str, client_id: &str, client_secret: &str) -> String {
    fingerprint(&["oidc", issuer_url, client_id, client_secret])
}

pub fn fingerprint_saml(entry_point: &str, issuer: &str, cert: &str) -> String {
    fingerprint(&["saml", entry_point, issuer, cert])
}

/// Hashes the merged settings for the flavour with the same defaults the test endpoints resolve.
pub(super) fn fingerprint_for_settings(merged: &Map<String, Value>, sso_type: &str) -> String {
    if sso_type == "saml" {
        let issuer = match setting(merged, "samlIssuer").trim() {
            "" => DEFAULT_SAML_ISSUER,
            issuer => issuer,
        };
        return fingerprint_saml(
            setting(merged, "samlEntryPoint"),
            issuer,
            setting(merged, "samlCert"),
        );
    }
    fingerprint_oidc(
        setting(merged, "oidcIssuerUrl"),
        setting(merged, "oidcClientId"),
        setting(merged, "oidcClientSecret"),
    )
}

fn recorded_fingerprint<'a>(merged: &'a Map<String, Value>, sso_type: &str) -> &'a str {
    merged
        .get(SSO_LAST_TEST_OK_KEY)
        .and_then(|last| last.get(sso_type))
        .and_then(|entry| entry.get("fingerprint"))
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// Errors when the merged settings describe an SSO-only instance whose IdP configuration is
/// incomplete or has not passed a connection test. A merged mode that still allows password
/// login passes by construction.
pub fn check_sso_only_gate(merged: &Map<String, Value>) -> Result<(), String> {
    if !is_sso_only_mode(setting(merged, "authMode")) {
        return Ok(());
    }
    let sso_type = sso_type_for(merged);
    let missing = required_fields(merged, sso_type);
    if !missing.is_empty() {
        return Err(format!(
            "SSO configuration is incomplete ({}). Fill in the missing fields and test the connection first, or keep password login to avoid a lockout",
            missing.join(", ")
        ));
    }
    let recorded = recorded_fingerprint(merged, sso_type);
    if recorded.is_empty() || recorded != fingerprint_for_settings(merged, sso_type) {
        return Err("this SSO configuration has not passed a connection test. Test the connection first, or keep password login to avoid a lockout".into());
    }
    Ok(())
}

/// Stores the fingerprint of a configuration a test endpoint just proved, next to the other
/// flavour's pass so enabling one flavour does not erase the other's.
pub(crate) fn record_sso_test_ok(
    repo: &Repo,
    sso_type: &str,
    fingerprint: &str,
) -> Result<(), String> {
    let existing = repo.get_settings_raw().unwrap_or_default();
    let mut last = existing
        .get(SSO_LAST_TEST_OK_KEY)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    last.insert(
        sso_type.to_owned(),
        json!({
            "fingerprint": fingerprint,
            "testedAt": Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
        }),
    );
    let mut update = Map::new();
    update.insert(SSO_LAST_TEST_OK_KEY.into(), Value::Object(last));
    repo.update_settings_raw(&update)
        .map_err(|error| error.to_string())
}
