//! TTL- and capacity-bounded Gemini tool-call name memory.

use parking_lot::Mutex;
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

const MAX_ENTRIES: usize = 2_000;
const TTL: Duration = Duration::from_secs(60 * 60);

#[derive(Debug, Default)]
pub struct ToolNameStore {
    entries: Mutex<HashMap<String, (String, Instant)>>,
    order: Mutex<VecDeque<String>>,
}
impl ToolNameStore {
    /// Stores a name under raw/clean ID and optional session-qualified keys.
    pub fn insert(&self, id: &str, name: &str, session: &str) {
        if id.is_empty() || name.is_empty() {
            return;
        }
        let clean = id.split_once("__ts__").map_or(id, |(head, _)| head);
        let mut keys = vec![id.to_owned()];
        if clean != id {
            keys.push(clean.to_owned());
        }
        if !session.is_empty() {
            keys.push(format!("{session}:{id}"));
            if clean != id {
                keys.push(format!("{session}:{clean}"));
            }
        }
        let expires = Instant::now() + TTL;
        let mut entries = self.entries.lock();
        let mut order = self.order.lock();
        prune(&mut entries, &mut order, Instant::now());
        for key in keys {
            if !entries.contains_key(&key) {
                order.push_back(key.clone());
            }
            entries.insert(key, (name.to_owned(), expires));
        }
        while entries.len() > MAX_ENTRIES {
            if let Some(oldest) = order.pop_front() {
                entries.remove(&oldest);
            }
        }
    }
    /// Returns known tool name for raw or transport-suffixed call ID.
    pub fn get(&self, id: &str, session: &str) -> Option<String> {
        if id.is_empty() {
            return None;
        }
        let clean = id.split_once("__ts__").map_or(id, |(head, _)| head);
        let keys = [
            format!("{session}:{id}"),
            format!("{session}:{clean}"),
            id.to_owned(),
            clean.to_owned(),
        ];
        let now = Instant::now();
        let mut entries = self.entries.lock();
        let mut order = self.order.lock();
        prune(&mut entries, &mut order, now);
        keys.iter().find_map(|key| {
            entries
                .get(key)
                .filter(|(_, expires)| now < *expires)
                .map(|(name, _)| name.clone())
        })
    }
    /// Clears all in-memory name pairs.
    pub fn clear(&self) {
        self.entries.lock().clear();
        self.order.lock().clear();
    }
}
fn prune(
    entries: &mut HashMap<String, (String, Instant)>,
    order: &mut VecDeque<String>,
    now: Instant,
) {
    entries.retain(|_, (_, expires)| now < *expires);
    order.retain(|key| entries.contains_key(key));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn finds_names_by_raw_clean_and_session_scoped_ids() {
        let store = ToolNameStore::default();
        store.insert("call-1__ts__transport", "read_file", "session");
        assert_eq!(
            store.get("call-1__ts__transport", "session").as_deref(),
            Some("read_file")
        );
        assert_eq!(store.get("call-1", "session").as_deref(), Some("read_file"));
        assert_eq!(store.get("call-1", "other").as_deref(), Some("read_file"));
        store.clear();
        assert_eq!(store.get("call-1", "session"), None);
    }

    // go: internal/translator/gemini_tool_call_id_test.go::TestGeminiToolCallNameStoreOrderNeverExceedsEntries
    #[test]
    fn order_never_exceeds_entries_after_expiry() {
        let store = ToolNameStore::default();
        for i in 0..50 {
            store.insert(&format!("call_{i}"), "read_file", "msg");
        }
        // Expire everything, then write the same ids again.
        for (_, expires) in store.entries.lock().values_mut() {
            *expires = Instant::now() - Duration::from_secs(1);
        }
        for i in 0..50 {
            store.insert(&format!("call_{i}"), "read_file", "msg");
        }
        let (entries, order) = (store.entries.lock().len(), store.order.lock().len());
        assert!(
            order <= entries,
            "order holds {order} keys for {entries} entries: expired keys leaked into the FIFO queue"
        );
    }
}
