//! What a signed-in client may put into a connection of its own. A client's input reaches the
//! server's outbound requests, so only listed providers and listed fields are accepted.

use busbar_providers::registry::{AuthMode, Category, get_metadata, resolve_alias};
use serde_json::{Map, Value};

/// Providers that dial a server on the operator's own host.
const LOCAL_PROVIDERS: [&str; 6] = ["comfyui", "coqui", "ollama-local", "sdwebui", "searxng", "tortoise"];

/// `providerSpecificData` fields a client may set. URLs, proxies, local profiles and references
/// to other connections are absent: each would spend or reach what is the operator's.
const CLIENT_PSD_FIELDS: [&str; 8] = [
    "region",
    "accountId",
    "apiVersion",
    "deployment",
    "azureEndpoint",
    "projectId",
    "organization",
    "vertexApiVersion",
];

const AZURE_HOSTS: [&str; 3] = [".openai.azure.com", ".cognitiveservices.azure.com", ".services.ai.azure.com"];

/// The registry id and auth type of a provider a client may add by pasting a key or cookie.
pub(super) fn client_provider(provider: &str) -> Option<(&'static str, &'static str)> {
    let meta = get_metadata(resolve_alias(provider.trim()))?;
    let keyed = matches!(meta.category, Category::ApiKey | Category::FreeTier | Category::WebCookie)
        || meta.auth_modes.contains(&AuthMode::ApiKey);
    if !keyed || meta.no_auth || meta.hidden || LOCAL_PROVIDERS.contains(&meta.id) {
        return None;
    }
    let auth_type = if meta.category == Category::WebCookie { "cookie" } else { "apikey" };
    Some((meta.id, auth_type))
}

/// A value that can only fill a slot of a URL or a header, never redirect one.
fn plain(value: &str) -> bool {
    value.len() <= 128
        && !value.contains("..")
        && value.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn azure_endpoint(value: &str) -> bool {
    value
        .strip_prefix("https://")
        .map(|rest| rest.trim_end_matches('/'))
        .is_some_and(|host| {
            plain(host) && AZURE_HOSTS.iter().any(|suffix| host.ends_with(suffix))
        })
}

/// The listed fields of `raw`; an unlisted one is dropped, a bad value is refused by name.
pub(super) fn client_psd(raw: Option<&Value>) -> Result<Map<String, Value>, String> {
    let mut out = Map::new();
    for name in CLIENT_PSD_FIELDS {
        let Some(value) = raw.and_then(|raw| raw.get(name)) else {
            continue;
        };
        let text = value.as_str().map(str::trim).unwrap_or_default();
        let valid = match name {
            "azureEndpoint" => azure_endpoint(text),
            _ => plain(text),
        };
        if !value.is_string() || !(valid || text.is_empty()) {
            return Err(format!("Invalid {name}"));
        }
        out.insert(name.to_owned(), text.into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_client_cannot_name_a_host_of_its_choosing() {
        for bad in [
            "http://x.openai.azure.com",
            "https://127.0.0.1",
            "https://x.openai.azure.com.evil.example",
            "https://evil.example/.openai.azure.com",
            "https://evil.example#.openai.azure.com",
            "https://user@evil.example:1.openai.azure.com",
        ] {
            assert!(client_psd(Some(&json!({"azureEndpoint": bad}))).is_err(), "{bad}");
        }
        assert!(client_psd(Some(&json!({"region": "evil.example/x"}))).is_err());
        let kept = client_psd(Some(&json!({"azureEndpoint": "https://a.openai.azure.com/", "baseUrl": "http://10.0.0.1", "proxyPoolId": "p", "profile": "default", "sourceConnection": "c"}))).unwrap();
        assert_eq!(kept.keys().collect::<Vec<_>>(), ["azureEndpoint"]);
        assert!(client_provider("openai").is_some());
        for refused in ["ollama-local", "openai-compatible-abc", "claude"] {
            assert!(client_provider(refused).is_none(), "{refused}");
        }
    }
}
