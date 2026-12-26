//! Per-request semantic-cache controls parsed from HTTP headers.

use http::HeaderMap;
use serde::Deserialize;
use std::time::Duration;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CacheControl {
    pub bypass: bool,
    pub force_refresh: bool,
    pub no_store: bool,
    pub ttl: Option<Duration>,
    pub namespace: Option<String>,
}

#[derive(Deserialize)]
struct TrueFoundryConfig {
    ttl: Option<u64>,
    namespace: Option<String>,
}

/// Parse cache controls; invalid optional values leave global defaults effective.
pub fn parse_cache_control(headers: &HeaderMap) -> CacheControl {
    let mut control = CacheControl::default();
    match header_text(headers, "x-9router-cache")
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "no-cache" | "bypass" => control.bypass = true,
        "force-refresh" => control.force_refresh = true,
        "no-store" => control.no_store = true,
        _ => {}
    }
    control.force_refresh |= header_text(headers, "x-portkey-cache-force-refresh")
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("true"));
    if let Some(ttl) = header_text(headers, "x-9router-cache-ttl")
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|ttl| *ttl > 0)
    {
        control.ttl = Some(Duration::from_secs(ttl));
    }
    if let Some(raw) = header_text(headers, "x-tfy-cache-config")
        && let Ok(parsed) = serde_json::from_str::<TrueFoundryConfig>(raw)
    {
        if control.ttl.is_none() {
            control.ttl = parsed.ttl.filter(|ttl| *ttl > 0).map(Duration::from_secs);
        }
        control.namespace = parsed
            .namespace
            .filter(|namespace| !namespace.trim().is_empty());
    }
    if let Some(namespace) =
        header_text(headers, "x-9router-cache-namespace").filter(|value| !value.trim().is_empty())
    {
        control.namespace = Some(namespace.to_owned());
    }
    control
}

fn header_text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok()
}
