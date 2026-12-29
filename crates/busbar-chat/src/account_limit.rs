//! Busbar `maxConcurrent`: the most requests an account answers at once. A request that finds
//! every account of its provider full waits in a short queue; when the queue is full too, or the
//! wait gets too long, it ends in a 429 with `Retry-After`.

use std::collections::{HashMap, VecDeque};
use std::sync::LazyLock;

use busbar_db::repo::ProviderConnection;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::time::{Duration, Instant};

use crate::retry::UpstreamFailure;

/// Requests that may wait for one account.
pub const MAX_WAITING: usize = 10;
/// The longest a request waits, over all accounts it tries.
pub const MAX_WAIT: Duration = Duration::from_secs(30);
const RETRY_AFTER_SECS: u64 = 5;

/// The account's cap, when it has one. An account without one costs a single text search.
pub(crate) fn max_concurrent(data: &str) -> Option<usize> {
    if !data.contains("maxConcurrent") {
        return None;
    }
    let value: Value = serde_json::from_str(data).ok()?;
    let cap = value
        .get("maxConcurrent")
        .or_else(|| value.pointer("/providerSpecificData/maxConcurrent"))?;
    let cap = cap.as_f64().or_else(|| cap.as_str()?.parse().ok())?;
    // The count is whole, so `count < 1.5` is `count < 2`.
    (cap > 0.0).then(|| cap.ceil() as usize)
}

/// An account at its cap: its id and the cap.
pub(crate) type FullAccount = (String, usize);

struct Waiter {
    accounts: Vec<FullAccount>,
    place: oneshot::Sender<InFlight>,
}

#[derive(Default)]
struct Gate {
    /// Requests in flight per capped account, counted until the answer's body is gone.
    counts: HashMap<String, usize>,
    /// In order of arrival.
    waiting: VecDeque<Waiter>,
}

static GATE: LazyLock<Mutex<Gate>> = LazyLock::new(Default::default);

impl Gate {
    fn enter(&mut self, id: &str, cap: usize) -> Option<InFlight> {
        if self.counts.get(id).is_some_and(|count| *count >= cap) {
            return None;
        }
        *self.counts.entry(id.to_owned()).or_default() += 1;
        Some(InFlight(id.to_owned()))
    }
}

/// One request in flight on a capped account; dropping it (answer finished, failed, or the
/// client gone) gives the place to the request that has waited longest for it.
pub(crate) struct InFlight(String);

impl InFlight {
    pub(crate) fn account(&self) -> &str {
        &self.0
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        let handed = {
            let mut gate = GATE.lock();
            if let Some(count) = gate.counts.get_mut(&self.0) {
                *count -= 1;
                if *count == 0 {
                    gate.counts.remove(&self.0);
                }
            }
            let next = gate.waiting.iter().position(|waiter| {
                !waiter.place.is_closed() && waiter.accounts.iter().any(|(id, _)| *id == self.0)
            });
            next.and_then(|at| {
                let cap = gate.waiting[at].accounts.iter().find(|(id, _)| *id == self.0)?.1;
                let place = gate.enter(&self.0, cap)?;
                Some((gate.waiting.remove(at)?, place))
            })
        };
        // Outside the lock: a client that left meanwhile hands the place back, which drops it
        // and lands here again for the next one.
        if let Some((waiter, place)) = handed {
            let _ = waiter.place.send(place);
        }
    }
}

pub(crate) enum Entry {
    /// The account has no cap: nothing needs counting.
    Unlimited,
    Entered(InFlight),
    Full(FullAccount),
}

pub(crate) fn enter(connection: &ProviderConnection) -> Entry {
    let Some(cap) = max_concurrent(&connection.data) else {
        return Entry::Unlimited;
    };
    match GATE.lock().enter(&connection.id, cap) {
        Some(place) => Entry::Entered(place),
        None => Entry::Full((connection.id.clone(), cap)),
    }
}

/// Whether the account is at its cap right now.
pub(crate) fn is_full(connection: &ProviderConnection) -> bool {
    max_concurrent(&connection.data).is_some_and(|cap| {
        GATE.lock().counts.get(&connection.id).is_some_and(|count| *count >= cap)
    })
}

/// Waits until one of `accounts` has room, and takes the place.
pub(crate) async fn wait_for_place(
    accounts: Vec<FullAccount>,
    deadline: Instant,
) -> Result<InFlight, UpstreamFailure> {
    let place = {
        let mut gate = GATE.lock();
        // One may have finished since it was found full.
        if let Some(place) = accounts.iter().find_map(|(id, cap)| gate.enter(id, *cap)) {
            return Ok(place);
        }
        gate.waiting.retain(|waiter| !waiter.place.is_closed());
        let ahead = gate
            .waiting
            .iter()
            .filter(|waiter| waiter.accounts.iter().any(|(id, _)| accounts.iter().any(|(mine, _)| mine == id)))
            .count();
        if ahead >= MAX_WAITING * accounts.len() {
            return Err(refusal("and the queue is full"));
        }
        let (sender, place) = oneshot::channel();
        gate.waiting.push_back(Waiter { accounts, place: sender });
        place
    };
    match tokio::time::timeout_at(deadline, place).await {
        Ok(Ok(place)) => Ok(place),
        _ => Err(refusal(&format!("and none got free within {} seconds", MAX_WAIT.as_secs()))),
    }
}

/// `local`: it says nothing about the account, so nothing is cooled down for it.
pub(crate) fn refusal(why: &str) -> UpstreamFailure {
    let message = format!("Every account of this provider is at its limit of concurrent requests {why}. Try again shortly.");
    let mut failure = UpstreamFailure::new(
        429,
        json!({"error": {"message": message, "type": "rate_limit_error", "code": "account_limit_reached"}}).to_string(),
    );
    failure.local = true;
    failure.headers.insert(http::header::RETRY_AFTER, RETRY_AFTER_SECS.into());
    failure
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(id: &str) -> InFlight {
        GATE.lock().enter(id, 1).expect("room")
    }

    fn soon() -> Instant {
        Instant::now() + MAX_WAIT
    }

    #[tokio::test]
    async fn a_wait_ends_at_its_deadline_and_leaves_the_queue() {
        let held = place("limit-timeout");
        let started = Instant::now();
        let deadline = started + Duration::from_millis(100);
        let refused = wait_for_place(vec![("limit-timeout".into(), 1)], deadline).await.err().expect("refused");
        assert!(started.elapsed() >= Duration::from_millis(100));
        assert_eq!((refused.status, refused.local), (429, true));
        assert!(refused.headers.contains_key(http::header::RETRY_AFTER));
        drop(held);
        drop(place("limit-timeout"));
    }

    #[tokio::test]
    async fn places_go_in_order_of_arrival_and_skip_a_client_that_left() {
        let (held, _other) = (place("limit-order"), place("limit-other"));
        let queue = |name: &'static str, log: std::sync::Arc<Mutex<Vec<&'static str>>>| async move {
            let place = wait_for_place(vec![("limit-other".into(), 1), ("limit-order".into(), 1)], soon()).await;
            log.lock().push(name);
            tokio::task::yield_now().await;
            drop(place.unwrap_or_else(|_| panic!("place")));
        };
        let log = std::sync::Arc::new(Mutex::new(Vec::new()));
        let mut tasks = Vec::new();
        for name in ["first", "gone", "second", "third"] {
            tasks.push(tokio::spawn(queue(name, log.clone())));
            tokio::task::yield_now().await;
        }
        tasks.remove(1).abort();
        tokio::task::yield_now().await;
        drop(held);
        for task in tasks {
            task.await.expect("task");
        }
        assert_eq!(*log.lock(), ["first", "second", "third"]);
        assert!(!GATE.lock().counts.contains_key("limit-order"), "a place leaked");
    }
}
