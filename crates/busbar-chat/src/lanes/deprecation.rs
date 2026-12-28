//! Records models an upstream retired or cannot serve right now, which the dashboard badges
//! (Go `deprecation.go`).

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use chrono::Utc;
use busbar_db::repo::{ModelDeprecation, Repo, deprecation_key};
use busbar_providers::models;
use parking_lot::Mutex;

use crate::connections::canonical_lock_model;

/// How long a repeated failure of one model skips the identical write.
const RECORD_TTL: Duration = Duration::from_secs(60);
/// How long an account stays out of rotation for a model its upstream declared gone.
const RETIRED_LOCK_SEC: i64 = 24 * 60 * 60;

#[derive(Default)]
struct Filings {
    /// Keys with a stored record, read once, so a served request costs no database read.
    known: Option<HashSet<String>>,
    written: HashMap<(&'static str, String), Instant>,
}

/// The stored model records as this process knows them.
#[derive(Default)]
pub struct ModelFilings(Mutex<Filings>);

impl ModelFilings {
    /// The upstream said the model is gone: this account stops asking for it for a day.
    pub fn retired(&self, repo: &Repo, conn_id: &str, provider: &str, model: &str, body: &[u8]) {
        for key in HashSet::from([canonical_lock_model(provider, model), model.to_owned()]) {
            if let Err(error) = repo.lock_connection_model(conn_id, &key, RETIRED_LOCK_SEC, 0) {
                tracing::warn!(target: "deprecation", conn = conn_id, provider, model, %error, "model lock failed");
            }
        }
        self.record("gone", provider, model, || {
            let detail = models::parse_model_deprecation(body);
            repo.record_model_deprecation(ModelDeprecation {
                provider: provider.to_owned(),
                model: model.to_owned(),
                status: "gone".into(),
                message: detail.message,
                successor: detail.successor,
                ..ModelDeprecation::default()
            })
        });
    }

    /// The model failed in a way that passes. Only the badge is written: Go also locks the account
    /// for five minutes here, which takes a provider with one account offline after a single 500.
    pub fn cooling_down(&self, repo: &Repo, provider: &str, model: &str) {
        self.record("cooldown", provider, model, || repo.record_model_cooldown(provider, model));
    }

    /// The model answered: a recorded retirement or an elapsed cooldown is over.
    pub fn served(&self, repo: &Repo, provider: &str, model: &str) {
        let key = deprecation_key(provider, model);
        {
            let mut filings = self.0.lock();
            if filings.known.is_none() {
                filings.known = repo
                    .list_model_deprecations("")
                    .ok()
                    .map(|records| records.into_keys().collect());
            }
            if !filings.known.as_ref().is_some_and(|known| known.contains(&key)) {
                return;
            }
        }
        let Ok(record) = repo.get_model_deprecation(provider, model) else {
            return;
        };
        if record.as_ref().is_some_and(|record| record.is_active_cooldown(Utc::now())) {
            return;
        }
        match repo.clear_model_deprecation_filing(provider, model, record.as_ref()) {
            Ok(()) => {
                if let Some(known) = &mut self.0.lock().known {
                    known.remove(&key);
                }
            }
            Err(error) => {
                tracing::warn!(target: "deprecation", provider, model, %error, "clear failed")
            }
        }
    }

    fn record(
        &self,
        status: &'static str,
        provider: &str,
        model: &str,
        write: impl FnOnce() -> busbar_db::Result<()>,
    ) {
        let key = deprecation_key(provider, model);
        let slot = (status, key.clone());
        let mut filings = self.0.lock();
        filings.written.retain(|_, at| at.elapsed() < RECORD_TTL);
        if filings.written.contains_key(&slot) {
            return;
        }
        match write() {
            Ok(()) => {
                filings.written.insert(slot, Instant::now());
                if let Some(known) = &mut filings.known {
                    known.insert(key);
                }
            }
            Err(error) => {
                tracing::warn!(target: "deprecation", provider, model, status, %error, "record failed")
            }
        }
    }
}
