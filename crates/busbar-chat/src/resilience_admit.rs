//! Provider-level admission control (Go `resilience_admit.go`): the circuit breaker answers "is
//! this provider healthy at all?" and the account semaphore "may THIS account take another
//! concurrent request?". Keys are derived at the one point every lane converges on, so no lane
//! can quietly bypass them.

use std::collections::BTreeMap;

use busbar_resilience::resilience::{Controller, Permit, is_provider_failure_status};
use sha2::{Digest, Sha256};

use crate::conn_data::ConnectionData;

/// What the admission keys read from a provider config.
#[derive(Clone, Debug, Default)]
pub struct GateConfig {
    pub base_url: String,
    pub default_api_key: String,
    /// The proxy pool the connection routed through; keys the gate so one dead pool cannot take
    /// the provider's other egresses with it.
    pub proxy_pool_id: String,
    /// Forwarded upstream, so it never carries the gateway's own identity; only a legacy
    /// `x-9router-proxy-pool` spelling is still read.
    pub header_overrides: BTreeMap<String, String>,
}

/// The config the admission layer keys on for one connection of `provider`.
pub fn provider_gate_config(provider: &str, data: &ConnectionData) -> GateConfig {
    let registry = busbar_providers::registry::get(provider);
    GateConfig {
        base_url: if data.base_url.is_empty() {
            registry
                .and_then(|config| config.base_url)
                .unwrap_or_default()
                .to_owned()
        } else {
            data.base_url.clone()
        },
        default_api_key: registry
            .and_then(|config| config.default_api_key)
            .unwrap_or_default()
            .to_owned(),
        proxy_pool_id: data.proxy_pool_id.clone(),
        header_overrides: BTreeMap::new(),
    }
}

/// A held account slot; dropping it releases the slot.
pub struct Admission {
    _permit: Option<Permit>,
}

/// Consults the breaker, then reserves the account's slot. `None` means the request must not go
/// out. A missing controller admits everything.
pub async fn resilience_admit(
    controller: Option<&Controller>,
    provider: &str,
    config: &GateConfig,
) -> Option<Admission> {
    let Some(controller) = controller else {
        return Some(Admission { _permit: None });
    };
    let account = resilience_account_key(config, &config.default_api_key);
    let proxy = resilience_proxy_key(config);
    controller
        .reserve(
            busbar_providers::registry::resolve_alias(provider),
            &account,
            &proxy,
        )
        .await
        .ok()
        .map(|permit| Admission {
            _permit: Some(permit),
        })
}

/// Charges a provider-level outcome to the breaker. Only provider statuses count: a 401, 429
/// or plain 400 says something about the account or the request. Status 0 means no response was
/// produced, which counts exactly as a 503 does.
pub fn resilience_report(
    controller: Option<&Controller>,
    provider: &str,
    config: &GateConfig,
    status: u16,
) {
    let Some(controller) = controller else {
        return;
    };
    let provider = busbar_providers::registry::resolve_alias(provider);
    let proxy = resilience_proxy_key(config);
    if status == 0 {
        controller.report_failure(provider, &proxy, None);
    } else if is_provider_failure_status(status) {
        controller.report_failure(provider, &proxy, Some(status));
    } else if (200..300).contains(&status) {
        controller.report_success(provider, &proxy);
    }
}

/// The status an attempt charges to the breaker: 0 when the provider never answered, `None` when
/// the gateway itself refused the request (bad input, a local fault), which says nothing about the
/// provider.
pub fn attempt_status(result: &busbar_core::Result<busbar_executor::ExecResponse>) -> Option<u16> {
    match result {
        Ok(response) => Some(response.status),
        Err(busbar_core::Error::Upstream { status, .. }) => Some(*status),
        Err(busbar_core::Error::Transport(_) | busbar_core::Error::Io(_)) => Some(0),
        Err(_) => None,
    }
}

/// Digest of the credential so the key can be logged without disclosing it; with no credential
/// the endpoint host keeps separate compatible nodes on separate gates.
pub fn resilience_account_key(config: &GateConfig, api_key: &str) -> String {
    if api_key.is_empty() {
        return format!("host:{}", resilience_host(config));
    }
    format!(
        "key:{}",
        hex::encode(&Sha256::digest(api_key.as_bytes())[..8])
    )
}

/// The proxy component of the gate key: the stamped pool, else the legacy header spelling, else
/// `direct`.
pub fn resilience_proxy_key(config: &GateConfig) -> String {
    if !config.proxy_pool_id.is_empty() {
        return config.proxy_pool_id.clone();
    }
    ["x-busbar-proxy-pool", "X-Busbar-Proxy-Pool", "x-9router-proxy-pool", "X-9Router-Proxy-Pool"]
        .iter()
        .find_map(|name| {
            config
                .header_overrides
                .get(*name)
                .filter(|value| !value.is_empty())
        })
        .cloned()
        .unwrap_or_else(|| "direct".into())
}

fn resilience_host(config: &GateConfig) -> String {
    if config.base_url.is_empty() {
        return "unknown".into();
    }
    match url::Url::parse(&config.base_url) {
        Ok(url) if url.host_str().is_some() => match url.port() {
            Some(port) => format!("{}:{port}", url.host_str().unwrap_or_default()),
            None => url.host_str().unwrap_or_default().to_owned(),
        },
        _ => config.base_url.clone(),
    }
}
