//! Busbar's global outbound proxy (settings `outboundProxyEnabled`, `outboundProxyUrl`,
//! `outboundNoProxy`), held process-wide so a settings write reaches every client at once and a
//! switch needs no restart. The settings layer feeds it; the HTTP clients read it per request.

use std::sync::{Arc, PoisonError, RwLock};

use serde_json::{Map, Value};

/// The setting while it is on. Either member may be empty: a URL-less entry only replaces the
/// environment's `NO_PROXY`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OutboundProxy {
    pub url: String,
    pub no_proxy: String,
}

static CURRENT: RwLock<Option<Arc<OutboundProxy>>> = RwLock::new(None);

impl OutboundProxy {
    /// `None` when the setting is off or names nothing. A settings row older than the switch
    /// that has a URL counts as on (Busbar `mergeWithDefaults`).
    pub fn from_settings(raw: &Map<String, Value>) -> Option<Self> {
        let text = |key: &str| {
            raw.get(key)
                .and_then(Value::as_str)
                .map_or_else(String::new, |value| value.trim().to_owned())
        };
        let (url, no_proxy) = (text("outboundProxyUrl"), text("outboundNoProxy"));
        let enabled = match raw.get("outboundProxyEnabled") {
            None => !url.is_empty(),
            Some(value) => value.as_bool().unwrap_or(false),
        };
        (enabled && !(url.is_empty() && no_proxy.is_empty())).then_some(Self { url, no_proxy })
    }
}

/// Replaces the setting from a settings object; call after every settings write and at boot.
pub fn apply_settings(raw: &Map<String, Value>) {
    let next = OutboundProxy::from_settings(raw).map(Arc::new);
    *CURRENT.write().unwrap_or_else(PoisonError::into_inner) = next;
}

/// The setting as last applied, `None` while it is off.
pub fn current() -> Option<Arc<OutboundProxy>> {
    CURRENT.read().unwrap_or_else(PoisonError::into_inner).clone()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn parse(value: Value) -> Option<OutboundProxy> {
        OutboundProxy::from_settings(value.as_object().unwrap())
    }

    #[test]
    fn follows_busbar_defaults() {
        assert_eq!(parse(json!({})), None);
        assert_eq!(parse(json!({"outboundProxyEnabled": false, "outboundProxyUrl": "http://p:1"})), None);
        assert_eq!(parse(json!({"outboundProxyEnabled": true})), None);
        assert_eq!(
            parse(json!({"outboundProxyUrl": " http://p:1 "})),
            Some(OutboundProxy { url: "http://p:1".into(), no_proxy: String::new() })
        );
        assert_eq!(
            parse(json!({"outboundProxyEnabled": true, "outboundNoProxy": "a.test, b.test"})),
            Some(OutboundProxy { url: String::new(), no_proxy: "a.test, b.test".into() })
        );
        assert_eq!(parse(json!({"outboundProxyEnabled": null, "outboundProxyUrl": "http://p:1"})), None);
    }
}
