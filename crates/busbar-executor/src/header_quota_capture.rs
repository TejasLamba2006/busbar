use crate::ExecRequest;
use http::HeaderMap;
use busbar_resilience::headerquota;
use std::time::SystemTime;

pub(crate) fn capture_quota_headers(request: &ExecRequest, headers: &HeaderMap) {
    let configured = busbar_providers::registry::get(&request.provider)
        .map(|config| config.quota_headers)
        .unwrap_or_default();
    let names = headerquota::HeaderQuotaNames {
        limit: configured.limit.unwrap_or_default().to_owned(),
        used: configured.used.unwrap_or_default().to_owned(),
        remaining: configured.remaining.unwrap_or_default().to_owned(),
        reset: configured.reset.unwrap_or_default().to_owned(),
    };
    headerquota::capture(&request.connection_id, headers, &names, SystemTime::now());
}
