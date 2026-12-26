//! In-flight spend holds.
//!
//! A hard budget read from the ledger alone lets a burst of concurrent requests
//! all pass the same check before any of them has been recorded. A hold is the
//! estimated cost of a request admitted but not yet finished; checks add the
//! holds on their dimension to the ledger spend, and the request settles its hold
//! when it ends. Process-global like the Go registry: every handler shares it.

use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicI64, Ordering};

struct Hold {
    dims: Vec<String>,
    micros: i64,
}

#[derive(Default)]
struct Registry {
    next: i64,
    holds: HashMap<i64, Hold>,
    dims: HashMap<String, i64>,
}

static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(Mutex::default);
/// Number of live holds, so the common no-hold read skips the lock.
static LIVE: AtomicI64 = AtomicI64::new(0);

/// Dimension of a key-wide budget.
pub fn key_dim(raw_key: &str) -> String {
    format!("key\x1f{raw_key}")
}

/// Dimension of one tag of a key.
pub fn tag_dim(raw_key: &str, tag: &str) -> String {
    format!("tag\x1f{raw_key}\x1f{tag}")
}

/// Dimension of a model budget. The spellings are sorted, so the same set in any
/// order is the same dimension.
pub fn model_dim(raw_key: &str, models: &[String]) -> String {
    let mut ordered: Vec<&str> = models.iter().map(String::as_str).collect();
    ordered.sort_unstable();
    format!("model\x1f{raw_key}\x1f{}", ordered.join("\x1f"))
}

/// Micros currently held on a dimension.
pub fn held_micros(dim: &str) -> i64 {
    if LIVE.load(Ordering::Acquire) == 0 {
        return 0;
    }
    REGISTRY.lock().dims.get(dim).copied().unwrap_or(0)
}

/// Hold `micros` on every dimension and return the hold id, or 0 when there is
/// nothing to hold.
pub fn reserve(dims: &[String], micros: i64) -> i64 {
    if micros <= 0 || dims.is_empty() {
        return 0;
    }
    let mut r = REGISTRY.lock();
    r.next += 1;
    let id = r.next;
    r.holds.insert(
        id,
        Hold {
            dims: dims.to_vec(),
            micros,
        },
    );
    for d in dims {
        *r.dims.entry(d.clone()).or_default() += micros;
    }
    LIVE.fetch_add(1, Ordering::Release);
    id
}

/// Release a hold and return the micros it held; 0 for an unknown or already
/// settled id, so settling twice is harmless.
pub fn settle(id: i64) -> i64 {
    if id == 0 {
        return 0;
    }
    let mut r = REGISTRY.lock();
    let Some(hold) = r.holds.remove(&id) else {
        return 0;
    };
    for d in &hold.dims {
        if let Some(v) = r.dims.get_mut(d) {
            *v -= hold.micros;
            if *v <= 0 {
                r.dims.remove(d);
            }
        }
    }
    LIVE.fetch_sub(1, Ordering::Release);
    hold.micros
}
