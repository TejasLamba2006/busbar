//! Per-session spend and iteration counters for agent loops, keyed by API key and
//! session id, in memory only: a session is a short-lived runaway guard, not
//! accounting, so it is not worth a ledger write. Idle sessions are evicted.

use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

/// Idle time after which a session's counters are forgotten, so a long-running
/// gateway does not grow a map entry for every session it ever saw.
pub const SESSION_IDLE_EVICT_TTL: Duration = Duration::from_secs(24 * 3600);

struct Usage {
    micros: i64,
    iterations: usize,
    last_active: Instant,
}

static STATE: LazyLock<Mutex<HashMap<String, Usage>>> = LazyLock::new(Mutex::default);

/// Canonical dimension spelling of one key/session pair.
pub fn session_dim(raw_key: &str, session: &str) -> String {
    format!("session\x1f{raw_key}\x1f{session}")
}

/// What a session has used so far.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionUsage {
    pub micros: i64,
    pub iterations: usize,
}

fn prune(state: &mut HashMap<String, Usage>, now: Instant, ttl: Duration) {
    state.retain(|_, s| now.duration_since(s.last_active) < ttl);
}

/// Counters of a session; zero for an unknown session or a missing key or id.
pub fn session_usage_for(raw_key: &str, session: &str) -> SessionUsage {
    session_usage_for_ttl(raw_key, session, SESSION_IDLE_EVICT_TTL)
}

/// [`session_usage_for`] with an explicit idle TTL.
pub fn session_usage_for_ttl(raw_key: &str, session: &str, ttl: Duration) -> SessionUsage {
    if raw_key.is_empty() || session.is_empty() {
        return SessionUsage::default();
    }
    let mut st = STATE.lock();
    prune(&mut st, Instant::now(), ttl);
    st.get(&session_dim(raw_key, session))
        .map_or_else(SessionUsage::default, |s| SessionUsage {
            micros: s.micros,
            iterations: s.iterations,
        })
}

/// Add a turn's cost to a session. Non-positive costs (free turns, nonsense) are ignored.
pub fn charge_session(raw_key: &str, session: &str, micros: i64) {
    charge_session_ttl(raw_key, session, micros, SESSION_IDLE_EVICT_TTL);
}

/// [`charge_session`] with an explicit idle TTL.
pub fn charge_session_ttl(raw_key: &str, session: &str, micros: i64, ttl: Duration) {
    if raw_key.is_empty() || session.is_empty() || micros <= 0 {
        return;
    }
    let mut st = STATE.lock();
    let now = Instant::now();
    prune(&mut st, now, ttl);
    let s = st.entry(session_dim(raw_key, session)).or_insert(Usage {
        micros: 0,
        iterations: 0,
        last_active: now,
    });
    s.micros += micros;
    s.last_active = now;
}

/// Count one iteration against the cap and report whether it may proceed. The
/// check and the increment happen under one lock, so concurrent requests cannot
/// both take the last slot. A refusal charges nothing; a zero or negative cap is
/// unarmed.
pub fn admit_session_iteration(raw_key: &str, session: &str, max: i64) -> bool {
    admit_session_iteration_ttl(raw_key, session, max, SESSION_IDLE_EVICT_TTL)
}

/// [`admit_session_iteration`] with an explicit idle TTL.
pub fn admit_session_iteration_ttl(raw_key: &str, session: &str, max: i64, ttl: Duration) -> bool {
    if raw_key.is_empty() || session.is_empty() || max <= 0 {
        return true;
    }
    let mut st = STATE.lock();
    let now = Instant::now();
    prune(&mut st, now, ttl);
    let s = st.entry(session_dim(raw_key, session)).or_insert(Usage {
        micros: 0,
        iterations: 0,
        last_active: now,
    });
    if s.iterations as i64 >= max {
        return false;
    }
    s.iterations += 1;
    s.last_active = now;
    true
}
