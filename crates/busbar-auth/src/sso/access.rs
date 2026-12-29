//! Who may sign in through SSO. The identity provider proves who someone is; only the owner's
//! list says who becomes an admin here.

use super::{
    SsoState,
    gate::{fingerprint_for_settings, sso_type_for},
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

/// Settings key with the email addresses and domains that may sign in.
pub const SSO_ALLOWED_KEY: &str = "ssoAllowedEmails";
/// Settings key with the fingerprint of the configuration and list someone last signed in with.
/// Server-managed, like `ssoLastTestOk`.
pub const SSO_LOGIN_OK_KEY: &str = "ssoLoginOk";

pub(crate) const EMPTY_LIST: &str = "SSO login is refused because nobody is allowed yet. Sign in with the password and fill in \"Allowed emails or domains\" (ssoAllowedEmails) under Settings, Single Sign-On.";
const NOT_VERIFIED: &str = "SSO login is refused because the identity provider did not send an email address that it marks as verified.";
const NOT_LISTED: &str = "SSO login is refused because this email address is not in \"Allowed emails or domains\" (ssoAllowedEmails) under Settings, Single Sign-On.";

fn entries(value: Option<&Value>) -> Vec<String> {
    let texts: Vec<&str> = match value {
        Some(Value::String(text)) => vec![text],
        Some(Value::Array(items)) => items.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    texts
        .into_iter()
        .flat_map(|text| text.split(|ch: char| ch.is_whitespace() || matches!(ch, ',' | ';')))
        // `@example.com` is how some write a domain.
        .map(|entry| entry.trim_start_matches('@').to_lowercase())
        .filter(|entry| !entry.is_empty())
        .collect()
}

fn is_domain(text: &str) -> bool {
    text.contains('.')
        && text.split('.').all(|label| {
            !label.is_empty() && label.chars().all(|ch| ch.is_alphanumeric() || ch == '-')
        })
}

/// The domain of a plain `name@domain` address.
fn domain_of(email: &str) -> Option<&str> {
    let (name, domain) = email.split_once('@')?;
    let plain = !name.is_empty() && !name.contains(|ch: char| ch.is_whitespace() || ch.is_control());
    (plain && is_domain(domain)).then_some(domain)
}

/// The list as it is stored, or the entry that is neither an address nor a domain.
pub fn normalize_allowed(value: &Value) -> Result<Value, String> {
    let mut list = entries(Some(value));
    if let Some(bad) = list
        .iter()
        .find(|entry| !is_domain(entry) && domain_of(entry).is_none())
    {
        return Err(format!(
            "{SSO_ALLOWED_KEY}: {bad:?} is neither an email address nor a domain like example.com"
        ));
    }
    list.sort();
    list.dedup();
    Ok(json!(list))
}

pub(crate) fn list_is_empty(settings: &Map<String, Value>) -> bool {
    entries(settings.get(SSO_ALLOWED_KEY)).is_empty()
}

/// Admits an address the provider vouches for (`None` when it does not) if the list names it or
/// its exact domain; a subdomain needs its own entry.
pub(crate) fn check_allowed(
    settings: &Map<String, Value>,
    verified_email: Option<&str>,
) -> Result<(), &'static str> {
    let list = entries(settings.get(SSO_ALLOWED_KEY));
    if list.is_empty() {
        return Err(EMPTY_LIST);
    }
    let email = verified_email.unwrap_or_default().trim().to_lowercase();
    let domain = domain_of(&email).ok_or(NOT_VERIFIED)?;
    if list.iter().any(|entry| *entry == email || entry == domain) {
        Ok(())
    } else {
        Err(NOT_LISTED)
    }
}

/// What [`SSO_LOGIN_OK_KEY`] holds after a login through this configuration and list.
pub fn login_fingerprint(settings: &Map<String, Value>, sso_type: &str) -> String {
    let mut list = entries(settings.get(SSO_ALLOWED_KEY));
    list.sort();
    let text = format!(
        "{}\n{}",
        fingerprint_for_settings(settings, sso_type),
        list.join("\n")
    );
    hex::encode(Sha256::digest(text.as_bytes()))
}

/// Whether someone on the list has signed in with exactly this configuration. Until then the
/// password stays on in an SSO-only mode, so a missing or mistyped list, or a provider that does
/// not mark addresses as verified, cannot lock the owner out.
pub fn sso_login_proven(settings: &Map<String, Value>) -> bool {
    !list_is_empty(settings)
        && settings.get(SSO_LOGIN_OK_KEY).and_then(Value::as_str)
            == Some(login_fingerprint(settings, sso_type_for(settings)).as_str())
}

/// Remembers a login that got through, for [`sso_login_proven`].
pub(crate) async fn record_login(state: &SsoState, settings: &Map<String, Value>, sso_type: &str) {
    let fingerprint = json!(login_fingerprint(settings, sso_type));
    if settings.get(SSO_LOGIN_OK_KEY) == Some(&fingerprint) {
        return;
    }
    let repo = state.repo.clone();
    let update = Map::from_iter([(SSO_LOGIN_OK_KEY.to_owned(), fingerprint)]);
    let saved = tokio::task::spawn_blocking(move || repo.update_settings_raw(&update)).await;
    if !matches!(saved, Ok(Ok(_))) {
        tracing::warn!("could not record the SSO login; password login stays on");
    }
}
