//! Explicit, independently synchronized translator stores.

use parking_lot::RwLock;
use std::collections::HashMap;

/// Thread-safe mapping between public and internally cloaked tool names.
#[derive(Debug, Default)]
pub struct ClaudeToolNameStore(RwLock<HashMap<String, String>>);
impl ClaudeToolNameStore {
    /// Creates an empty name store.
    pub fn new() -> Self {
        Self::default()
    }
    /// Records a public-to-wire name pair.
    pub fn insert(&self, public: impl Into<String>, wire: impl Into<String>) {
        self.0.write().insert(public.into(), wire.into());
    }
    /// Resolves either spelling to paired name, or returns input unchanged.
    pub fn resolve(&self, name: &str) -> String {
        let names = self.0.read();
        names
            .get(name)
            .cloned()
            .or_else(|| {
                names
                    .iter()
                    .find_map(|(public, wire)| (wire == name).then(|| public.clone()))
            })
            .unwrap_or_else(|| name.to_owned())
    }
}

/// Thread-safe bounded-by-caller thought-signature cache.
#[derive(Debug, Default)]
pub struct ThoughtSignatureStore(RwLock<HashMap<String, String>>);
impl ThoughtSignatureStore {
    /// Creates an empty signature store.
    pub fn new() -> Self {
        Self::default()
    }
    /// Stores signature associated with identifier.
    pub fn insert(&self, id: impl Into<String>, signature: impl Into<String>) {
        self.0.write().insert(id.into(), signature.into());
    }
    /// Returns cloned signature for identifier.
    pub fn get(&self, id: &str) -> Option<String> {
        self.0.read().get(id).cloned()
    }
    /// Removes signature after use.
    pub fn remove(&self, id: &str) -> Option<String> {
        self.0.write().remove(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names_resolve_in_both_directions() {
        let store = ClaudeToolNameStore::new();
        store.insert("public", "wire");
        assert_eq!(store.resolve("public"), "wire");
        assert_eq!(store.resolve("wire"), "public");
        assert_eq!(store.resolve("other"), "other");
    }
    #[test]
    fn signature_is_removed_after_reading() {
        let store = ThoughtSignatureStore::new();
        store.insert("call", "sig");
        assert_eq!(store.get("call").as_deref(), Some("sig"));
        assert_eq!(store.remove("call").as_deref(), Some("sig"));
        assert_eq!(store.get("call"), None);
    }
}
