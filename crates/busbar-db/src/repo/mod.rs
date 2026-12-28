//! Repositories over the shared SQLite file: one [`Repo`] groups every table's queries.
//!
//! Queries are synchronous and run on pooled connections ([`Db::with`]); async callers wrap
//! them in `tokio::task::spawn_blocking`. Row `data` columns are parsed once into JSON maps whose
//! unknown members round-trip untouched.

mod access;
mod accounts;
mod agent_sessions;
mod aliases;
mod api_admin;
mod api_admin_combos;
mod apikey_busbar;
mod apikey_import;
mod apikey_read;
mod apikey_selfservice;
mod apikey_usage;
mod apikeys;
mod assessment;
mod audit;
mod batches;
mod blocked_ips;
mod budget_spend;
mod key_ledger;
pub(crate) use key_ledger::{KeyRows, has_owner_column};
mod capability_evidence;
mod combo_dashboard;
mod combo_maintenance;
mod combo_rules;
mod combos;
mod connection_expiry;
mod connections;
mod dashboard_settings;
mod deprecations;
mod extra_body;
mod files;
mod guardrails;
mod jailbreak;
mod jailbreak_keywords;
mod jailbreak_model_bindings;
mod jobregistry;
mod keytemplates;
mod migrate;
mod misc;
mod model_cap_overrides;
mod no_rows;
mod node_rename;
mod nodes;
mod plans;
mod policy_store;
mod pools;
mod prompt_templates;
mod provider_ids;
mod provider_limits;
mod repos;
mod request_memo;
mod rotation;
mod teams;
mod thought_signatures;
mod variant;
mod vault;

#[cfg(test)]
pub(crate) mod fixtures;
#[cfg(test)]
mod go_tests_db;

use chrono::{DateTime, SecondsFormat, Utc};
use busbar_policy::audit::Recorder;
use parking_lot::RwLock;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use crate::Db;
use busbar_core::Result;

pub use crate::Error;
pub use access::*;
pub use accounts::*;
pub(crate) use agent_sessions::upsert_agent_session_on;
pub use agent_sessions::*;
pub use aliases::*;
pub use apikey_busbar::{
    ClientScope, KeyLimits, KeyRules, NativeLimits, is_endpoint_entry, normalize_allow_list,
};
pub use apikey_import::*;
pub use apikey_selfservice::*;
pub use apikeys::*;
pub use assessment::*;
pub use audit::*;
pub use batches::*;
pub use capability_evidence::CapabilityEvidence;
pub use blocked_ips::*;
pub use combo_rules::*;
pub use combos::*;
pub use connection_expiry::*;
pub use connections::*;
pub use provider_ids::{canonical_provider, stored_provider_ids};
pub use dashboard_settings::*;
pub use deprecations::*;
pub use extra_body::*;
pub use files::*;
pub use guardrails::*;
pub use jailbreak::*;
pub use jailbreak_keywords::{
    KeywordRule, canonical_binding_id, register_provider_alias, word_matches,
};
pub use jobregistry::*;
pub use keytemplates::*;
pub use migrate::{
    BATCH_SIZE, export, import, insert_chunk_sql, is_integer_type, migration_files, read_jsonl,
};
pub use misc::{
    JailbreakDoc, JailbreakKeyword, JailbreakModelConfig, normalize_jailbreak_keywords,
};
pub use model_cap_overrides::*;
pub use no_rows::{is_no_rows, is_no_rows_error};
pub use nodes::*;
pub use plans::*;
pub use policy_store::{GuardrailPolicyStore, SemanticCacheBackend};
pub use pools::*;
pub use prompt_templates::*;
pub use provider_limits::*;
pub use repos::{database_error, optional_row};
pub use request_memo::*;
pub use rotation::*;
pub use teams::*;
pub use thought_signatures::*;
pub use variant::*;
pub use vault::*;

#[derive(Clone, Copy)]
pub(crate) struct ProviderSpendEntry {
    pub(crate) mark: i64,
    pub(crate) carryover: i64,
    pub(crate) upto_id: i64,
    pub(crate) total: i64,
    pub(crate) built_at: std::time::Instant,
}

/// JSON object, the shape of every `data` column.
pub type Obj = Map<String, Value>;

/// Handle every query hangs off. Cheap to share behind an `Arc`.
pub struct Repo {
    db: Db,
    vault: RwLock<Option<Arc<dyn Vault>>>,
    active_pool_ids: RwLock<Option<Arc<[String]>>>,
    api_key_usage: Mutex<HashMap<String, (u64, String, Instant)>>,
    pub(crate) provider_usage: Mutex<HashMap<String, ProviderSpendEntry>>,
    audit_recorder: Mutex<Option<Arc<AtomicBool>>>,
    audit_writer: Mutex<Option<Arc<Recorder>>>,
    extra_body_cache: extra_body::ExtraBodyCache,
    guardrail_epoch: std::sync::atomic::AtomicU64,
}

impl Repo {
    /// Wrap a database handle. No vault is attached: credentials stay plaintext until
    /// [`Repo::set_vault`] is called.
    pub fn new(db: Db) -> Self {
        Self {
            db,
            vault: RwLock::new(None),
            active_pool_ids: RwLock::new(None),
            api_key_usage: Mutex::new(HashMap::new()),
            provider_usage: Mutex::new(HashMap::new()),
            audit_recorder: Mutex::new(None),
            audit_writer: Mutex::new(None),
            extra_body_cache: extra_body::ExtraBodyCache::default(),
            guardrail_epoch: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// Changes whenever this process writes a guardrail policy, so a reader that cached the
    /// policy table knows when to read it again.
    pub fn guardrail_policy_epoch(&self) -> u64 {
        self.guardrail_epoch.load(std::sync::atomic::Ordering::Acquire)
    }

    pub(crate) fn bump_guardrail_epoch(&self) {
        self.guardrail_epoch
            .fetch_add(1, std::sync::atomic::Ordering::Release);
    }

    /// The underlying pooled handle, for direct queries.
    pub fn db(&self) -> &Db {
        &self.db
    }

    pub fn set_audit_recorder(&self, enabled: bool) -> Result<()> {
        let mut recorder = self
            .audit_recorder
            .lock()
            .map_err(|_| crate::Error::Internal("audit recorder lock poisoned".into()))?;
        *recorder = enabled.then(|| Arc::new(AtomicBool::new(true)));
        Ok(())
    }

    pub fn set_audit_writer(&self, recorder: Option<Arc<Recorder>>) -> Result<()> {
        let enabled = recorder.is_some();
        *self
            .audit_writer
            .lock()
            .map_err(|_| crate::Error::Internal("audit writer lock poisoned".into()))? = recorder;
        self.set_audit_recorder(enabled)
    }

    pub fn audit_writer(&self) -> Option<Arc<Recorder>> {
        self.audit_recorder_enabled().ok().filter(|enabled| *enabled)?;
        self.audit_writer.lock().ok()?.clone()
    }

    pub fn audit_recorder_enabled(&self) -> Result<bool> {
        let recorder = self
            .audit_recorder
            .lock()
            .map_err(|_| crate::Error::Internal("audit recorder lock poisoned".into()))?;
        Ok(recorder
            .as_ref()
            .is_some_and(|state| state.load(Ordering::Relaxed)))
    }
}

/// Timestamp every write stamps: UTC RFC 3339 with second precision (`time.RFC3339` in Go).
pub(crate) fn now_utc() -> String {
    fmt_ts(Utc::now())
}

pub(crate) fn fmt_ts(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// Parse an RFC 3339 timestamp; anything else is `None` so a malformed field fails open.
pub(crate) fn parse_ts(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

/// Parse a JSON object payload; anything else (empty, scalar, list, malformed) is `None`.
pub(crate) fn decode_object(raw: &str) -> Option<Obj> {
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(m)) => Some(m),
        _ => None,
    }
}

/// Parse a `data` column into a map, treating an unreadable blob as empty like the Go readers.
pub(crate) fn data_map(raw: &str) -> Obj {
    decode_object(raw).unwrap_or_default()
}

/// Serde adapter for the `0`/`1` integers Go uses for boolean flags on the wire.
pub mod int_bool {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &bool, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u8(u8::from(*v))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Flag {
            Bool(bool),
            Int(i64),
        }
        Ok(match Flag::deserialize(d)? {
            Flag::Bool(b) => b,
            Flag::Int(i) => i != 0,
        })
    }
}
