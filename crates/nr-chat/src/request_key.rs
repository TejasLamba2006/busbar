//! The id of the API key whose request is being served, for work an executor does on that
//! request's behalf (the hosted web tools) and that must run under the same key rules.

use std::future::Future;

tokio::task_local! {
    static KEY_ID: String;
}

/// The key id of the request being served; `None` outside a request.
pub fn current_key_id() -> Option<String> {
    KEY_ID.try_with(Clone::clone).ok().filter(|id| !id.is_empty())
}

pub(crate) async fn scope<F: Future>(key_id: String, future: F) -> F::Output {
    KEY_ID.scope(key_id, future).await
}
