use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const DEFAULT_SESSIONS: usize = 500;
const DEFAULT_ENTRIES: usize = 50;
const DEFAULT_TTL: Duration = Duration::from_secs(24 * 60 * 60);
#[derive(Debug, Clone, PartialEq)]
pub struct MemoryEntry {
    pub prefix_hash: String,
    pub length: usize,
    pub compressed_messages: Vec<Value>,
    pub tokens_saved: i64,
}

pub trait HeadroomMemory: Send + Sync {
    fn store(&self, session_id: &str, prefix: &[Value], result: &[Value], tokens_saved: i64);
    fn lookup(&self, session_id: &str, prefix: &[Value]) -> Option<MemoryEntry>;
}

struct Session {
    entries: Vec<(MemoryEntry, Instant)>,
    last_used: Instant,
    sequence: u64,
}

pub struct MemoryStore {
    sessions: Mutex<BTreeMap<String, Session>>,
    max_sessions: usize,
    max_entries: usize,
    ttl: Duration,
    access_sequence: Mutex<u64>,
}

impl Default for MemoryStore {
    fn default() -> Self {
        Self::new(0, 0, Duration::ZERO)
    }
}

impl MemoryStore {
    pub fn new(max_sessions: usize, max_entries: usize, ttl: Duration) -> Self {
        Self {
            sessions: Mutex::new(BTreeMap::new()),
            max_sessions: if max_sessions == 0 {
                DEFAULT_SESSIONS
            } else {
                max_sessions
            },
            max_entries: if max_entries == 0 {
                DEFAULT_ENTRIES
            } else {
                max_entries
            },
            ttl: if ttl.is_zero() { DEFAULT_TTL } else { ttl },
            access_sequence: Mutex::new(0),
        }
    }

    pub fn prefix_hash(messages: &[Value]) -> String {
        let bytes = serde_json::to_vec(messages).expect("Value serialization cannot fail");
        format!("{:x}", Sha256::digest(bytes))
    }

    pub fn prefix_hashes(prefix: &[Value], lengths: &[isize]) -> BTreeMap<usize, String> {
        let wanted: std::collections::BTreeSet<usize> = lengths
            .iter()
            .filter_map(|length| usize::try_from(*length).ok())
            .filter(|length| *length <= prefix.len())
            .collect();
        let Some(max_length) = wanted.last().copied() else {
            return BTreeMap::new();
        };
        let mut hashes = BTreeMap::new();
        let mut hasher = Sha256::new();
        hasher.update(b"[");
        if wanted.contains(&0) {
            hashes.insert(0, format!("{:x}", Sha256::digest(b"[]")));
        }
        for (index, message) in prefix.iter().take(max_length).enumerate() {
            if index > 0 {
                hasher.update(b",");
            }
            hasher.update(serde_json::to_vec(message).expect("Value serialization cannot fail"));
            let length = index + 1;
            if wanted.contains(&length) {
                let mut complete = hasher.clone();
                complete.update(b"]");
                hashes.insert(length, format!("{:x}", complete.finalize()));
            }
        }
        hashes
    }

    pub fn evict_expired(&self) -> usize {
        let now = Instant::now();
        let mut sessions = self.sessions.lock().expect("headroom memory lock poisoned");
        let before = sessions.len();
        sessions.retain(|_, session| now.duration_since(session.last_used) <= self.ttl);
        before - sessions.len()
    }

    fn touch(&self, session: &mut Session) {
        let mut sequence = self
            .access_sequence
            .lock()
            .expect("headroom sequence lock poisoned");
        *sequence = sequence.wrapping_add(1);
        session.sequence = *sequence;
        session.last_used = Instant::now();
    }
}

// go: internal/headroom/memory_test.go::TestMemoryStoreDefaults
#[cfg(test)]
mod go_default_tests {
    use super::*;

    #[test]
    fn memory_store_defaults_use_default_limits() {
        let store = MemoryStore::new(0, 0, Duration::ZERO);
        assert_eq!(store.max_sessions, DEFAULT_SESSIONS);
        assert_eq!(store.max_entries, DEFAULT_ENTRIES);
        assert_eq!(store.ttl, DEFAULT_TTL);
    }
}
impl HeadroomMemory for MemoryStore {
    fn store(&self, session_id: &str, prefix: &[Value], result: &[Value], tokens_saved: i64) {
        let now = Instant::now();
        let entry = MemoryEntry {
            prefix_hash: Self::prefix_hash(prefix),
            length: prefix.len(),
            compressed_messages: result.to_vec(),
            tokens_saved,
        };
        let mut sessions = self.sessions.lock().expect("headroom memory lock poisoned");
        sessions.retain(|_, session| now.duration_since(session.last_used) <= self.ttl);
        if !sessions.contains_key(session_id)
            && sessions.len() >= self.max_sessions
            && let Some(oldest) = sessions
                .iter()
                .min_by_key(|(_, session)| session.sequence)
                .map(|(id, _)| id.clone())
        {
            sessions.remove(&oldest);
        }
        let session = sessions
            .entry(session_id.to_owned())
            .or_insert_with(|| Session {
                entries: Vec::new(),
                last_used: now,
                sequence: 0,
            });
        self.touch(session);
        if let Some((existing, stored_at)) = session
            .entries
            .iter_mut()
            .find(|(existing, _)| existing.prefix_hash == entry.prefix_hash)
        {
            *existing = entry;
            *stored_at = now;
            return;
        }
        if session.entries.len() >= self.max_entries {
            session.entries.remove(0);
        }
        let index = session
            .entries
            .partition_point(|(existing, _)| existing.length <= entry.length);
        session.entries.insert(index, (entry, now));
    }

    fn lookup(&self, session_id: &str, prefix: &[Value]) -> Option<MemoryEntry> {
        let now = Instant::now();
        let mut sessions = self.sessions.lock().expect("headroom memory lock poisoned");
        let session = sessions.get_mut(session_id)?;
        if now.duration_since(session.last_used) > self.ttl {
            sessions.remove(session_id);
            return None;
        }
        self.touch(session);
        let lengths: Vec<isize> = session
            .entries
            .iter()
            .map(|(entry, _)| entry.length as isize)
            .collect();
        let hashes = Self::prefix_hashes(prefix, &lengths);
        session
            .entries
            .iter()
            .rev()
            .filter(|(entry, _)| entry.length <= prefix.len())
            .find(|(entry, _)| hashes.get(&entry.length) == Some(&entry.prefix_hash))
            .map(|(entry, _)| entry.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn remembers_longest_matching_prefix_and_replaces_same_decision() {
        let store = MemoryStore::new(3, 4, Duration::from_secs(60));
        let one = vec![json!({"role":"user","content":"one"})];
        let two = [
            one.clone(),
            vec![json!({"role":"assistant","content":"two"})],
        ]
        .concat();
        store.store("session", &one, &[json!({"compressed":1})], 2);
        store.store("session", &two, &[json!({"compressed":2})], 4);
        assert_eq!(store.lookup("session", &two).unwrap().tokens_saved, 4);
        assert_eq!(
            store
                .lookup(
                    "session",
                    &[
                        two[0].clone(),
                        two[1].clone(),
                        json!({"role":"user","content":"three"})
                    ]
                )
                .unwrap()
                .tokens_saved,
            4
        );
        store.store("session", &one, &[json!({"compressed":3})], 6);
        assert_eq!(store.lookup("session", &one).unwrap().tokens_saved, 6);
        assert_eq!(
            MemoryStore::prefix_hash(&one),
            MemoryStore::prefix_hash(&one)
        );
        assert!(store.lookup("missing", &one).is_none());
    }

    #[test]
    fn bounds_sessions_and_entries() {
        let store = MemoryStore::new(1, 1, Duration::from_secs(60));
        let first = vec![json!({"n":1})];
        let second = vec![json!({"n":2})];
        store.store("old", &first, &first, 1);
        store.store("new", &second, &second, 2);
        assert!(store.lookup("old", &first).is_none());
        assert!(store.lookup("new", &second).is_some());
        store.store("new", &first, &first, 3);
        assert!(store.lookup("new", &second).is_none());
        assert_eq!(store.lookup("new", &first).unwrap().tokens_saved, 3);
    }
}
