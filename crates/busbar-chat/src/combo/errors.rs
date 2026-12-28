use busbar_core::Error;

pub fn response_scoped(error: &Error, fallback_status_codes: &[u16]) -> bool {
    let Error::Upstream { status, body } = error else {
        return false;
    };
    // A prompt too big for this member says nothing about the request itself: the next member may
    // take it, so it is never the pass's terminal refusal (Go `IsModelFitError`).
    (400..500).contains(status)
        && !fallback_status_codes.contains(status)
        && *status != 429
        && !busbar_providers::errors::is_model_fit_error(*status, body.as_bytes())
}
