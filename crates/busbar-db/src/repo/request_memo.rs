use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use super::{ClientScope, ProviderConnection, Repo};
use crate::Error;
use crate::Result;

#[derive(Default)]
struct RequestData {
    connections: HashMap<(String, bool), std::result::Result<Vec<ProviderConnection>, String>>,
    availability: HashMap<(String, String), bool>,
    /// The one settings row read of this request; the raw object is its `raw` member.
    settings: Option<Arc<crate::settings::SettingsData>>,
    extensions: HashMap<std::any::TypeId, Arc<dyn std::any::Any + Send + Sync>>,
    /// The client account the request is made under; no client means the operator's connections.
    client: Option<ClientScope>,
}

#[derive(Clone, Default)]
pub struct RequestMemo(Arc<Mutex<RequestData>>);

impl std::fmt::Debug for RequestMemo {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("RequestMemo")
    }
}

impl RequestMemo {
    pub fn new() -> Self {
        Self::default()
    }

    /// A memo for a request made by `client`: every connection read through it is confined to
    /// the connections that client account may use (`None`: the operator's).
    pub fn scoped(client: Option<ClientScope>) -> Self {
        let memo = Self::new();
        memo.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).client = client;
        memo
    }

    /// [`Self::scoped`] for the client account of `key`, if it has one.
    pub fn for_key(key: Option<&super::ApiKey>) -> Self {
        Self::scoped(key.and_then(super::ApiKey::client_scope))
    }

    /// The client account this request is confined to, `None` for the operator's connections.
    pub fn client(&self) -> Option<ClientScope> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .client
            .clone()
    }

    /// The request-scoped value of type `T`, created on first use. Clones of the memo share it, so
    /// a combo member or a retry inherits the state its request already carries.
    pub fn extension<T: std::any::Any + Send + Sync + Default>(&self) -> Arc<T> {
        let mut state = self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = state
            .extensions
            .entry(std::any::TypeId::of::<T>())
            .or_insert_with(|| Arc::new(T::default()));
        Arc::clone(entry)
            .downcast::<T>()
            .expect("an extension is stored under its own TypeId")
    }
}

impl Repo {
    pub fn provider_connections_for_request(
        &self,
        memo: &RequestMemo,
        provider: &str,
        active_only: bool,
    ) -> Result<Vec<ProviderConnection>> {
        let mut state = memo
            .0
            .lock()
            .map_err(|_| Error::Internal("request memo poisoned".into()))?;
        let client = state.client.as_ref().map(|client| client.key_id.clone());
        // The operator's active switch applies to no client, so a client reads every row.
        let key = (provider.to_owned(), active_only && client.is_none());
        if !state.connections.contains_key(&key) {
            let result = self
                .get_provider_connections(provider, key.1)
                .map_err(|error| error.to_string());
            state.connections.insert(key.clone(), result);
        }
        match state.connections.get(&key) {
            Some(Ok(connections)) => Ok(connections
                .iter()
                .filter(|connection| connection.in_scope(client.as_deref()))
                .cloned()
                .collect()),
            Some(Err(error)) => Err(Error::Db(error.clone())),
            None => Err(Error::Internal("request connections memo missing".into())),
        }
    }

    pub fn provider_available_for_request(
        &self,
        memo: &RequestMemo,
        provider: &str,
        model: &str,
    ) -> bool {
        let key = (provider.to_owned(), model.to_owned());
        if let Ok(mut state) = memo.0.lock() {
            if let Some(available) = state.availability.get(&key) {
                return *available;
            }
            let client = state.client.as_ref().map(|client| client.key_id.clone());
            let available = self
                .is_provider_available(provider, model, client.as_deref())
                .unwrap_or(true);
            state.availability.insert(key, available);
            available
        } else {
            self.is_provider_available(provider, model, None).unwrap_or(true)
        }
    }

    /// The settings row this request read, shared with every other reader of the request: no
    /// caller pays a copy, none may write into it. `None` when the row cannot be read.
    pub fn settings_for_request(
        &self,
        memo: &RequestMemo,
    ) -> Option<Arc<crate::settings::SettingsData>> {
        self.settings_shared(memo).ok()
    }

    pub fn settings_raw_for_request(
        &self,
        memo: &RequestMemo,
    ) -> Result<serde_json::Map<String, serde_json::Value>> {
        Ok(self.settings_shared(memo)?.raw.clone())
    }

    /// The typed and the raw reader share the one row read.
    fn settings_shared(&self, memo: &RequestMemo) -> Result<Arc<crate::settings::SettingsData>> {
        let mut state = memo
            .0
            .lock()
            .map_err(|_| Error::Internal("request memo poisoned".into()))?;
        if let Some(settings) = &state.settings {
            return Ok(Arc::clone(settings));
        }
        let settings = Arc::new(crate::settings::settings_from_raw(
            crate::settings::get_settings_raw(self.db())?,
        ));
        state.settings = Some(Arc::clone(&settings));
        Ok(settings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::fixtures;

    // Go `SettingsForRequest` / `SettingsRawForRequest`: one row read per request, fresh on the next.
    #[test]
    fn request_memo_reads_the_settings_row_once_per_request() {
        let (_file, repo) = fixtures::repo().expect("fixture");
        let set = |value: bool| {
            let update = serde_json::json!({"requireLogin": value});
            repo.update_settings_raw(update.as_object().unwrap()).expect("write");
        };
        set(true);
        let memo = RequestMemo::new();
        assert!(repo.settings_for_request(&memo).expect("typed").require_login);
        assert_eq!(repo.settings_raw_for_request(&memo).expect("raw")["requireLogin"], true);
        set(false);
        assert!(repo.settings_for_request(&memo).expect("typed again").require_login);
        assert_eq!(repo.settings_raw_for_request(&memo).expect("raw again")["requireLogin"], true);
        let fresh = RequestMemo::new();
        assert!(!repo.settings_for_request(&fresh).expect("fresh").require_login);
    }

    #[test]
    fn request_memo_keeps_reads_per_call_scope() {
        let (_file, repo) = fixtures::repo().expect("fixture");
        let memo = RequestMemo::new();
        repo.create_provider_connection(
            "first",
            "provider",
            "api",
            "first",
            None,
            &super::super::Obj::new(),
        )
        .expect("create");
        assert_eq!(
            repo.provider_connections_for_request(&memo, "provider", true)
                .expect("memo first")
                .len(),
            1
        );
        repo.create_provider_connection(
            "second",
            "provider",
            "api",
            "second",
            None,
            &super::super::Obj::new(),
        )
        .expect("create second");
        assert_eq!(
            repo.provider_connections_for_request(&memo, "provider", true)
                .expect("memo repeat")
                .len(),
            1
        );
        assert_eq!(
            repo.provider_connections_for_request(&RequestMemo::new(), "provider", true)
                .expect("fresh memo")
                .len(),
            2
        );
    }
}
