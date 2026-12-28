//! Exclusive connection leases (Go `exclusive_lease.go`): per-process, TTL-bound, one connection
//! per owner. A lease never outlives its TTL, and every request ends its own lease.

use crate::retry::UpstreamFailure;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// One live lease: who holds which connection, and since which generation.
#[derive(Clone, Debug)]
pub struct Held {
    pub owner: String,
    pub key_id: String,
    pub generation: u64,
    pub connection_id: String,
    expires_at: SystemTime,
}

#[derive(Default)]
struct Tracker {
    by_connection: HashMap<String, Held>,
    generations: HashMap<String, u64>,
}

static TRACKER: LazyLock<Mutex<Tracker>> = LazyLock::new(Default::default);

impl Tracker {
    /// A lease past its TTL reads as absent, so a crashed holder never wedges an account.
    fn prune(&mut self, now: SystemTime) {
        self.by_connection.retain(|_, held| held.expires_at > now);
    }
}

pub const OWNER_HEADER: &str = "x-omniroute-lease-owner";
pub const GENERATION_HEADER: &str = "x-omniroute-lease-generation";
pub const EXCLUSIVE_SCOPE: &str = "lease:exclusive";
pub const DEFAULT_TTL: Duration = Duration::from_secs(120);
pub const MIN_TTL: Duration = Duration::from_secs(1);
pub const MAX_TTL: Duration = Duration::from_secs(30 * 60);

/// The request-scoped lease state: the parsed owner, the key that presented it and the key's
/// allowed connections. `generation` 0 is acquire mode; above 0 the request is fenced.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RequestLease {
    pub owner: String,
    pub key_id: String,
    pub generation: u64,
    pub allowed: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ClaimResult {
    Acquired,
    Reused,
    Busy,
}

/// A typed refusal at the request entry (Go `leaseRefusal` through `writeLeaseRefusal`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Refusal {
    pub status: u16,
    pub code: &'static str,
    pub message: &'static str,
}

/// Parse required owner ID form for scoped lease claims.
pub fn valid_owner_id(owner: &str) -> bool {
    let Some(suffix) = owner.strip_prefix("vlo_") else {
        return false;
    };
    suffix.len() == 43
        && suffix
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

/// Reads the lease headers of an authenticated request (Go `withExclusiveLeaseRequest`). A key
/// without the `lease:exclusive` scope ignores them, which leaves the request unmanaged.
pub fn request_lease(
    owner: Option<&str>,
    generation: Option<&str>,
    key_id: &str,
    metadata: Option<&Value>,
) -> Result<Option<RequestLease>, Refusal> {
    let owner = owner.map(str::trim).unwrap_or_default();
    let generation = generation.map(str::trim).unwrap_or_default();
    if owner.is_empty() && generation.is_empty() {
        return Ok(None);
    }
    let (scoped, allowed) = key_scope(metadata);
    if !scoped {
        return Ok(None);
    }
    let refuse = |status, code, message| Err(Refusal { status, code, message });
    if allowed.is_empty() {
        return refuse(
            403,
            "LEASE_KEY_CONFIGURATION_INVALID",
            "exclusive lease keys require explicit allowed connections",
        );
    }
    if owner.is_empty() {
        return refuse(400, "LEASE_CONTEXT_REQUIRED", "explicit lease owner required");
    }
    if !valid_owner_id(owner) {
        return refuse(400, "LEASE_CONTEXT_INVALID", "malformed lease owner");
    }
    let generation = if generation.is_empty() {
        0
    } else if generation.starts_with('0') || !generation.bytes().all(|byte| byte.is_ascii_digit()) {
        return refuse(400, "LEASE_CONTEXT_INVALID", "positive lease generation required");
    } else {
        match generation.parse() {
            Ok(value) => value,
            Err(_) => {
                return refuse(400, "LEASE_CONTEXT_INVALID", "positive lease generation required");
            }
        }
    };
    Ok(Some(RequestLease {
        owner: owner.to_owned(),
        key_id: key_id.to_owned(),
        generation,
        allowed,
    }))
}

/// A lease failure no account was exercised for, so failover never cools anything over it.
pub fn failure(status: u16, code: &str, message: &str) -> UpstreamFailure {
    let mut failure = UpstreamFailure::new(
        status,
        json!({"error":{"message":message,"type":"lease_error","code":code}}).to_string(),
    );
    failure.local = true;
    failure
}

/// Every candidate is leased: 429 with the soonest expiry as `Retry-After` (Go
/// `leaseErrorWithRetry`).
pub fn capacity_failure() -> UpstreamFailure {
    let mut refusal = failure(
        429,
        "LEASE_CAPACITY_UNAVAILABLE",
        "exclusive managed session capacity is temporarily unavailable",
    );
    if let Some(seconds) = retry_after_secs() {
        refusal.headers.insert(http::header::RETRY_AFTER, seconds.into());
    }
    refusal
}

/// Seconds until the earliest live expiry, whole-second resolution like Go's RFC 3339 carrier,
/// clamped to 1..=3600.
fn retry_after_secs() -> Option<u64> {
    let soonest = TRACKER
        .lock()
        .by_connection
        .values()
        .map(|held| held.expires_at)
        .min()?;
    let expiry = soonest.duration_since(UNIX_EPOCH).ok()?.as_secs();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs_f64();
    Some(((expiry as f64 - now) as i64).clamp(1, 3600) as u64)
}

/// Parse key metadata's exclusive scope and connection allowlist.
pub fn key_scope(metadata: Option<&Value>) -> (bool, Vec<String>) {
    // The key row stores its metadata as JSON text; a malformed blob reads as unscoped.
    let parsed;
    let metadata = match metadata {
        Some(Value::String(raw)) => {
            parsed = serde_json::from_str::<Value>(raw).ok();
            parsed.as_ref()
        }
        other => other,
    };
    let Some(metadata) = metadata else {
        return (false, Vec::new());
    };
    let scoped = metadata
        .get("scopes")
        .and_then(Value::as_array)
        .is_some_and(|scopes| {
            scopes
                .iter()
                .any(|scope| scope.as_str() == Some(EXCLUSIVE_SCOPE))
        });
    let allowed = metadata
        .get("allowedConnections")
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(Value::as_str)
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    (scoped, allowed)
}

/// The live lease on a connection.
pub fn holder_of(connection_id: &str) -> Option<Held> {
    let mut tracker = TRACKER.lock();
    tracker.prune(SystemTime::now());
    tracker.by_connection.get(connection_id).cloned()
}

/// The owner's live lease.
pub fn active_for(owner: &str) -> Option<Held> {
    let mut tracker = TRACKER.lock();
    tracker.prune(SystemTime::now());
    tracker.by_connection.values().find(|held| held.owner == owner).cloned()
}

/// Drops the connections leased by anyone but `owner`; unmanaged traffic (`None`) sees every
/// leased connection as occupied (Go `filterCandidates`).
pub fn retain_visible<T>(items: &mut Vec<T>, owner: Option<&str>, id: impl Fn(&T) -> &str) {
    let mut tracker = TRACKER.lock();
    tracker.prune(SystemTime::now());
    if tracker.by_connection.is_empty() {
        return;
    }
    items.retain(|item| {
        tracker
            .by_connection
            .get(id(item))
            .is_none_or(|held| Some(held.owner.as_str()) == owner)
    });
}

/// Binds (or re-binds) a connection to an owner for the lease TTL. An owner holds exactly one
/// connection: moving to another ends the old lease first, even when the new one is busy.
pub fn claim(owner: &str, key_id: &str, connection_id: &str) -> ClaimResult {
    let mut tracker = TRACKER.lock();
    let now = SystemTime::now();
    tracker.prune(now);
    let expires_at = now + clamp_ttl(DEFAULT_TTL);
    if let Some(active) = tracker.by_connection.get_mut(connection_id)
        && active.owner == owner
    {
        active.expires_at = expires_at;
        return ClaimResult::Reused;
    }
    tracker.by_connection.retain(|_, held| held.owner != owner);
    if tracker.by_connection.contains_key(connection_id) {
        return ClaimResult::Busy;
    }
    let generation = tracker.generations.entry(owner.to_owned()).or_default();
    *generation += 1;
    let generation = *generation;
    tracker.by_connection.insert(
        connection_id.to_owned(),
        Held {
            owner: owner.to_owned(),
            key_id: key_id.to_owned(),
            generation,
            connection_id: connection_id.to_owned(),
            expires_at,
        },
    );
    ClaimResult::Acquired
}

/// Ends the owner's lease while its generation still matches (0 matches any), so a request that
/// lost its lease never closes the newer one.
pub fn end(owner: &str, generation: u64) -> bool {
    let mut tracker = TRACKER.lock();
    let Some(connection_id) = tracker
        .by_connection
        .values()
        .find(|held| held.owner == owner && (generation == 0 || held.generation == generation))
        .map(|held| held.connection_id.clone())
    else {
        return false;
    };
    tracker.by_connection.remove(&connection_id);
    true
}

/// Request-mode fence: the owner must hold the lease it presents, and the pick is pinned to the
/// leased connection unless the caller pinned exactly it (Go `applyExclusiveLeaseFence`).
pub fn apply_fence(lease: &RequestLease, pinned: &str) -> Result<String, UpstreamFailure> {
    if lease.generation == 0 {
        return Ok(pinned.to_owned());
    }
    let Some(active) = active_for(&lease.owner) else {
        return Err(failure(409, "LEASE_REQUIRED", "exclusive lease required"));
    };
    if active.generation != lease.generation || active.key_id != lease.key_id {
        return Err(failure(409, "LEASE_FENCE_STALE", "exclusive lease fence stale"));
    }
    if pinned.is_empty() {
        return Ok(active.connection_id);
    }
    if pinned != active.connection_id {
        return Err(failure(
            409,
            "LEASE_CONNECTION_MISMATCH",
            "exclusive lease connection mismatch",
        ));
    }
    Ok(pinned.to_owned())
}

/// A pin on a connection someone else leased fails closed (Go `selectConnection`); the owner's
/// own lease passes.
pub fn pin_refusal(connection_id: &str, lease: Option<&RequestLease>) -> Option<UpstreamFailure> {
    let held = holder_of(connection_id)?;
    (lease.map(|lease| lease.owner.as_str()) != Some(held.owner.as_str())).then(|| {
        failure(
            409,
            "LEASE_CAPACITY_UNAVAILABLE",
            &format!("connection {connection_id} is exclusively leased"),
        )
    })
}

/// Records the pick under the request's lease (Go `claimForRequest`): a fenced request renews
/// its lease, an acquiring one claims the connection inside the key's allowlist.
pub fn claim_for_request(lease: &RequestLease, connection_id: &str) -> Result<(), UpstreamFailure> {
    if connection_id.is_empty() {
        return Ok(());
    }
    if lease.generation > 0 {
        claim(&lease.owner, &lease.key_id, connection_id);
        return Ok(());
    }
    if !lease.allowed.is_empty() && !connection_allowed(&lease.allowed, connection_id) {
        return Err(failure(
            403,
            "LEASE_CONNECTION_NOT_ALLOWED",
            "leased connection is outside this key's allowed connections",
        ));
    }
    match claim(&lease.owner, &lease.key_id, connection_id) {
        ClaimResult::Busy => Err(capacity_failure()),
        ClaimResult::Acquired | ClaimResult::Reused => Ok(()),
    }
}

/// Ends the request's lease when it is dropped: after the response body finished, after a client
/// hang-up dropped it, or when the handler future was cancelled.
pub struct Guard(Arc<RequestLease>);

impl Guard {
    pub fn new(lease: Arc<RequestLease>) -> Self {
        Self(lease)
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        end(&self.0.owner, self.0.generation);
    }
}

/// Lease claim is permitted only for a configured connection.
pub fn connection_allowed(allowed: &[String], connection_id: &str) -> bool {
    allowed.iter().any(|candidate| candidate == connection_id)
}

/// Clamp operator-provided lease TTL to supported bounds.
pub fn clamp_ttl(ttl: Duration) -> Duration {
    ttl.clamp(MIN_TTL, MAX_TTL)
}

/// A lease is available after its expiration; expiration is exclusive.
pub fn expired(expires_at: SystemTime, now: SystemTime) -> bool {
    expires_at <= now
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unmanaged_activity_skips_leased_connection_and_fails_closed_when_full() {
        let (a, b) = (owner('a'), owner('b'));
        assert_eq!(claim(&a, "key-a", "batch-c03-a"), ClaimResult::Acquired);
        let mut visible = vec!["batch-c03-a", "batch-c03-free"];
        retain_visible(&mut visible, None, |id| id);
        assert_eq!(visible, ["batch-c03-free"]);
        assert_eq!(claim(&b, "key-b", "batch-c03-free"), ClaimResult::Acquired);
        let mut full = vec!["batch-c03-a", "batch-c03-free"];
        retain_visible(&mut full, None, |id| id);
        assert!(full.is_empty(), "unmanaged traffic cannot use leased connections");
        assert!(pin_refusal("batch-c03-a", None).is_some());
        end(&a, 0);
        end(&b, 0);
    }

    #[test]
    fn lease_owner_sticks_and_generation_fence_rejects_stale_requests() {
        let who = owner('d');
        assert_eq!(claim(&who, "key-d", "batch-c03-fence"), ClaimResult::Acquired);
        assert_eq!(claim(&who, "key-d", "batch-c03-fence"), ClaimResult::Reused);
        let generation = active_for(&who).expect("active lease").generation;
        let current = RequestLease { owner: who.clone(), key_id: "key-d".into(), generation, allowed: Vec::new() };
        assert_eq!(apply_fence(&current, "").expect("current fence"), "batch-c03-fence");
        let stale = RequestLease { generation: generation + 99, ..current.clone() };
        let failure = apply_fence(&stale, "").expect_err("stale generation refused");
        assert!(String::from_utf8_lossy(&failure.body).contains("LEASE_FENCE_STALE"));
        end(&who, 0);
    }

    #[test]
    fn lease_headers_apply_only_to_scoped_keys_and_allowed_connections() {
        let who = owner('e');
        assert_eq!(request_lease(Some(&who), None, "plain", None), Ok(None));
        let metadata = Value::String(r#"{"scopes":["lease:exclusive"],"allowedConnections":["batch-c03-allowed"]}"#.into());
        let lease = request_lease(Some(&who), None, "scoped", Some(&metadata)).expect("scoped key").expect("lease context");
        assert_eq!(claim_for_request(&lease, "batch-c03-forbidden").expect_err("outside allowlist").status, 403);
        assert_eq!(claim_for_request(&lease, "batch-c03-allowed"), Ok(()));
        end(&who, 0);
    }

    fn owner(letter: char) -> String {
        format!("vlo_{}", letter.to_string().repeat(43))
    }

    #[test]
    fn claims_are_exclusive_and_hidden_from_everyone_else() {
        let (a, b, c) = (owner('1'), owner('2'), owner('3'));
        assert_eq!(claim(&a, "k1", "unit-conn-a"), ClaimResult::Acquired);
        assert_eq!(claim(&a, "k1", "unit-conn-a"), ClaimResult::Reused);
        assert_eq!(claim(&b, "k2", "unit-conn-a"), ClaimResult::Busy);
        let mut seen = vec!["unit-conn-a".to_owned(), "unit-conn-free".to_owned()];
        retain_visible(&mut seen, None, |id| id);
        assert_eq!(seen, ["unit-conn-free"]);
        let mut seen = vec!["unit-conn-a".to_owned()];
        retain_visible(&mut seen, Some(&a), |id| id);
        assert_eq!(seen, ["unit-conn-a"]);
        assert!(pin_refusal("unit-conn-a", None).is_some());
        assert!(pin_refusal("unit-conn-a", Some(&lease(&a, 0))).is_none());
        assert_eq!(claim(&c, "k3", "unit-conn-c"), ClaimResult::Acquired);
        end(&a, 0);
        end(&c, 0);
        assert!(holder_of("unit-conn-a").is_none());
    }

    fn lease(owner: &str, generation: u64) -> RequestLease {
        RequestLease {
            owner: owner.to_owned(),
            key_id: "k1".into(),
            generation,
            allowed: vec!["unit-fence-a".into()],
        }
    }

    #[test]
    fn fence_requires_the_presented_generation_on_the_leased_connection() {
        let who = owner('4');
        assert_eq!(claim(&who, "k1", "unit-fence-a"), ClaimResult::Acquired);
        let generation = active_for(&who).expect("lease").generation;
        assert_eq!(apply_fence(&lease(&who, generation), "").unwrap(), "unit-fence-a");
        let code = |result: Result<String, UpstreamFailure>| {
            String::from_utf8_lossy(&result.expect_err("refused").body).into_owned()
        };
        assert!(code(apply_fence(&lease(&owner('5'), 1), "")).contains("LEASE_REQUIRED"));
        assert!(code(apply_fence(&lease(&who, generation + 98), "")).contains("LEASE_FENCE_STALE"));
        assert!(
            code(apply_fence(&lease(&who, generation), "unit-fence-b"))
                .contains("LEASE_CONNECTION_MISMATCH")
        );
        assert!(!end(&who, generation + 98));
        assert!(end(&who, generation));
    }

    #[test]
    fn only_a_scoped_key_with_an_allowlist_leases() {
        let metadata = |text: &str| Some(Value::String(text.to_owned()));
        let who = owner('6');
        let scoped = metadata(r#"{"scopes":["lease:exclusive"],"allowedConnections":["c"]}"#);
        assert_eq!(request_lease(Some(&who), None, "k", None), Ok(None));
        assert_eq!(request_lease(Some(&who), None, "k", metadata("{").as_ref()), Ok(None));
        let bad = metadata(r#"{"scopes":["lease:exclusive"]}"#);
        let refusal = request_lease(Some(&who), None, "k", bad.as_ref()).unwrap_err();
        assert_eq!((refusal.status, refusal.code), (403, "LEASE_KEY_CONFIGURATION_INVALID"));
        let refusal = request_lease(None, Some("1"), "k", scoped.as_ref()).unwrap_err();
        assert_eq!((refusal.status, refusal.code), (400, "LEASE_CONTEXT_REQUIRED"));
        let refusal = request_lease(Some("nope"), None, "k", scoped.as_ref()).unwrap_err();
        assert_eq!((refusal.status, refusal.code), (400, "LEASE_CONTEXT_INVALID"));
        for generation in ["0", "+1", "01", "x"] {
            assert!(request_lease(Some(&who), Some(generation), "k", scoped.as_ref()).is_err());
        }
        let lease = request_lease(Some(&who), Some("7"), "k", scoped.as_ref()).unwrap().unwrap();
        assert_eq!((lease.generation, lease.allowed.as_slice()), (7, ["c".to_owned()].as_slice()));
        assert_eq!(
            claim_for_request(&request_lease(Some(&who), None, "k", scoped.as_ref()).unwrap().unwrap(), "other")
                .unwrap_err()
                .status,
            403
        );
    }
}
