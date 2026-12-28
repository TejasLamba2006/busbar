//! The URL an upstream request is sent to. Production URLs pass through unchanged; tests remap a
//! URL prefix to a loopback mock, the counterpart of Go tests reassigning package-level endpoint
//! variables. The mapping is task-local, so parallel tests never see each other's.

use std::borrow::Cow;

#[cfg(test)]
tokio::task_local! {
    /// (production URL prefix, loopback prefix) pairs for the running test.
    pub(crate) static TEST_ENDPOINTS: Vec<(&'static str, String)>;
}

#[cfg(test)]
pub(crate) fn endpoint(url: &str) -> Cow<'_, str> {
    TEST_ENDPOINTS
        .try_with(|pairs| {
            pairs
                .iter()
                .find_map(|(from, to)| url.strip_prefix(from).map(|rest| format!("{to}{rest}")))
        })
        .ok()
        .flatten()
        .map_or(Cow::Borrowed(url), Cow::Owned)
}

#[cfg(not(test))]
pub(crate) fn endpoint(url: &str) -> Cow<'_, str> {
    Cow::Borrowed(url)
}
