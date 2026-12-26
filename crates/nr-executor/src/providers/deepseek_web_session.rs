//! Session persistence: one upstream chat session per client conversation.
//!
//! `/api/v0/chat/completion` takes a single prompt string and a `parent_message_id`, and the site
//! keeps the conversation on its side. A gateway that opens a fresh session and re-sends the whole
//! transcript on every turn reproduces nothing a browser does: every message in the upstream
//! session then embeds every previous turn, a quadratic growth and the signal the sibling
//! implementation names as the main cause of account-level mutes.
//!
//! So a conversation is pinned to one upstream session and each turn sends only the part of the
//! prompt the previous turn did not already send. Three conditions have to hold, each falling back
//! to the plain behaviour rather than guessing: the client must name its conversation (or its
//! opening message stands in), the turn must reuse a session no other turn holds, and the new
//! prompt must extend what was already sent.

use parking_lot::Mutex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

/// One entry per live client conversation, so only a pathological client count reaches it.
pub const MAX_SESSIONS: usize = 512;
/// A conversation that goes quiet is done; keeping its chain would only let a later conversation
/// with the same fallback key inherit it.
pub const IDLE_TTL: Duration = Duration::from_secs(30 * 60);

#[derive(Debug, Clone)]
struct Entry {
    session_id: String,
    /// The full prompt handed to the upstream last turn; the next turn's tail is the part of its
    /// own prompt that follows this.
    sent_prompt: String,
    /// The upstream's own id for the answer it produced, and the parent the next turn threads on.
    parent_message_id: i64,
    /// Set while a turn holds the session: a second turn in the same conversation then starts its
    /// own session instead of forking this chain.
    busy: bool,
    last_used: Instant,
}

#[derive(Default)]
pub struct SessionStore {
    items: Mutex<HashMap<String, Entry>>,
}

pub static SESSIONS: LazyLock<SessionStore> = LazyLock::new(SessionStore::default);

/// Identifies one conversation. The client's streaming mode is not part of the key: the upstream
/// request always asks for a stream, so a streamed and a non-streamed turn are the same
/// conversation. A client that names its conversation uses its id; one that does not falls back
/// to the fingerprint of the opening message.
pub fn session_key(
    user_token: &str,
    client_session_id: &str,
    first_message_fingerprint: &str,
) -> String {
    if user_token.is_empty() {
        return String::new();
    }
    if !client_session_id.is_empty() {
        return format!("{user_token}|{client_session_id}");
    }
    if !first_message_fingerprint.is_empty() {
        return format!("{user_token}|anon|{first_message_fingerprint}");
    }
    String::new()
}

/// The stable identity of a conversation that sent no client session id: the conversation's first
/// USER message. The system prompt never stands in for it: most clients lead every conversation
/// with the same system message, and keying on it would put all of a client's conversations on
/// one key where each divergent turn evicts the other's chain.
pub fn first_message_fingerprint(messages: &[Value]) -> String {
    for message in messages {
        let role = message
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if role != "user" {
            continue;
        }
        let mut hasher = Sha256::new();
        hasher.update(role.as_bytes());
        hasher.update([0]);
        hasher.update(
            message
                .get("content")
                .map(Value::to_string)
                .unwrap_or_default()
                .as_bytes(),
        );
        return hex::encode(hasher.finalize())[..16].to_owned();
    }
    String::new()
}

/// The outcome of asking for a conversation's session.
#[derive(Debug, Clone, Default)]
pub struct SessionClaim {
    /// True when the caller must thread on the stored session and send only `tail`.
    pub reuse: bool,
    pub session_id: String,
    /// `None` when the upstream never named the previous answer's id (a new thread).
    pub parent_message_id: Option<i64>,
    /// The prompt to send: the part the previous turn did not send, or the whole prompt.
    pub tail: String,
    /// Whether this turn may write the conversation's entry. A turn that found the session busy
    /// holds its own, and writing the entry would overwrite the chain the turn in flight builds.
    pub pin: bool,
}

/// The part of `full` that `sent` does not already contain, and whether the upstream can be given
/// only that part. An appended turn yields the new part; an identical prompt is re-sent whole
/// (never an empty string the upstream would reject); a diverged history has no tail.
pub fn prompt_tail(sent: &str, full: &str, have_parent: bool) -> (String, bool) {
    if !have_parent {
        return (full.to_owned(), false);
    }
    if sent == full {
        return (full.to_owned(), true);
    }
    let Some(rest) = full.strip_prefix(sent) else {
        return (full.to_owned(), false);
    };
    let tail = rest.trim_start_matches('\n');
    if tail.is_empty() {
        (full.to_owned(), true)
    } else {
        (tail.to_owned(), true)
    }
}

impl SessionStore {
    /// Takes the conversation's session for one turn. It never blocks: a conversation whose
    /// session is already in use is served by a fresh, unpersisted session for that turn.
    pub fn claim(&self, key: &str, full_prompt: &str) -> SessionClaim {
        let plain = SessionClaim {
            tail: full_prompt.to_owned(),
            ..SessionClaim::default()
        };
        if key.is_empty() {
            return plain;
        }
        let mut items = self.items.lock();
        if let Some(entry) = items.get(key)
            && entry.busy
        {
            // The busy check comes before the idle TTL: an entry a turn is still building must
            // survive however long that turn runs.
            return plain;
        }
        if items
            .get(key)
            .is_some_and(|entry| entry.last_used.elapsed() > IDLE_TTL)
        {
            items.remove(key);
        }
        let Some(entry) = items.get_mut(key) else {
            return SessionClaim { pin: true, ..plain };
        };
        let (tail, reusable) =
            prompt_tail(&entry.sent_prompt, full_prompt, entry.parent_message_id > 0);
        if !reusable {
            items.remove(key);
            return SessionClaim { pin: true, ..plain };
        }
        entry.busy = true;
        entry.last_used = Instant::now();
        SessionClaim {
            reuse: true,
            session_id: entry.session_id.clone(),
            parent_message_id: Some(entry.parent_message_id),
            tail,
            pin: true,
        }
    }

    /// Records what the turn actually sent, so the next turn knows its tail. A turn that was not
    /// allowed to pin leaves the store alone; a turn the upstream never named an answer for
    /// leaves no entry (there is no parent to thread).
    pub fn commit(
        &self,
        claim: &SessionClaim,
        key: &str,
        session_id: &str,
        full_prompt: &str,
        response_message_id: Option<i64>,
    ) {
        if key.is_empty() || !claim.pin {
            return;
        }
        let mut items = self.items.lock();
        let (false, Some(message_id)) = (session_id.is_empty(), response_message_id) else {
            items.remove(key);
            return;
        };
        if !items.contains_key(key)
            && items.len() >= MAX_SESSIONS
            && let Some(oldest) = items
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone())
        {
            items.remove(&oldest);
        }
        items.insert(
            key.to_owned(),
            Entry {
                session_id: session_id.to_owned(),
                sent_prompt: full_prompt.to_owned(),
                parent_message_id: message_id,
                busy: false,
                last_used: Instant::now(),
            },
        );
    }

    /// Drops a conversation's entry, but never one another turn holds: an entry carrying a
    /// different session id belongs to a concurrent turn of the same conversation.
    pub fn forget(&self, key: &str, session_id: &str) {
        if key.is_empty() {
            return;
        }
        let mut items = self.items.lock();
        if let Some(entry) = items.get(key)
            && !session_id.is_empty()
            && entry.session_id != session_id
        {
            return;
        }
        items.remove(key);
    }

    /// Whether the conversation is still pinned to this session, which is how the caller knows
    /// whether the upstream copy may be closed.
    pub fn holds(&self, key: &str, session_id: &str) -> bool {
        !key.is_empty()
            && self
                .items
                .lock()
                .get(key)
                .is_some_and(|entry| entry.session_id == session_id)
    }

    #[cfg_attr(not(test), expect(dead_code, reason = "Go DeepSeek session store reset is used by parity tests"))]
    pub fn reset(&self) {
        self.items.lock().clear();
    }

    /// Ages an entry and optionally marks it busy, for the idle-TTL tests.
    #[cfg(test)]
    pub fn age_for_test(&self, key: &str, busy: bool) {
        if let Some(entry) = self.items.lock().get_mut(key) {
            entry.busy = busy;
            entry.last_used = Instant::now() - IDLE_TTL - Duration::from_secs(60);
        }
    }
}
