//! The guardrail policy table as the request path reads it: one snapshot shared by every
//! request, so an install with no policies pays an atomic load and nothing else.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use busbar_db::repo::{GuardrailPolicyStore, Repo};
use busbar_policy::guardrails::{
    Engine, PolicyRow, PolicyStore, PolicyStoreError, ScopeKey, Target, resolve,
};
use parking_lot::RwLock;

/// Writes through this process invalidate the snapshot at once (the repo's policy epoch); this
/// bound only covers another process editing the same database file.
const MAX_AGE: Duration = Duration::from_secs(5);

type Rows = HashMap<ScopeKey, Vec<PolicyRow>>;

struct Snapshot {
    epoch: u64,
    loaded: Instant,
    rows: Arc<Rows>,
}

pub struct PolicyCache {
    repo: Arc<Repo>,
    snapshot: RwLock<Option<Snapshot>>,
}

impl PolicyCache {
    pub fn new(repo: Arc<Repo>) -> Self {
        Self {
            repo,
            snapshot: RwLock::new(None),
        }
    }

    fn rows(&self) -> Result<Arc<Rows>, PolicyStoreError> {
        // Read before the table: a write that lands mid-load bumps the epoch again and the next
        // call reloads.
        let epoch = self.repo.guardrail_policy_epoch();
        if let Some(fresh) = self
            .snapshot
            .read()
            .as_ref()
            .filter(|s| s.epoch == epoch && s.loaded.elapsed() < MAX_AGE)
        {
            return Ok(fresh.rows.clone());
        }
        let rows = GuardrailPolicyStore(self.repo.clone())
            .list_all_guardrail_policies()
            .unwrap_or_else(|| Ok(Rows::new()))?;
        let rows = Arc::new(rows);
        *self.snapshot.write() = Some(Snapshot {
            epoch,
            loaded: Instant::now(),
            rows: rows.clone(),
        });
        Ok(rows)
    }

    /// Whether any enabled policy exists. A read error counts as none: an unreadable table must
    /// not take traffic down with it.
    pub fn has_policies(&self) -> bool {
        self.rows().is_ok_and(|rows| !rows.is_empty())
    }

    /// The engine governing `target`, `None` when no policy enables anything.
    pub fn engine_for(&self, target: &Target) -> Option<Engine> {
        if !self.has_policies() {
            return None;
        }
        resolve(Some(self), target).ok().flatten()
    }
}

impl PolicyStore for PolicyCache {
    fn list_guardrail_policies(
        &self,
        scope: &str,
        scope_id: &str,
    ) -> Result<Vec<PolicyRow>, PolicyStoreError> {
        Ok(self
            .rows()?
            .get(&(scope.to_owned(), scope_id.to_owned()))
            .cloned()
            .unwrap_or_default())
    }

    fn list_all_guardrail_policies(&self) -> Option<Result<Rows, PolicyStoreError>> {
        Some(self.rows().map(|rows| (*rows).clone()))
    }
}
