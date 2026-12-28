use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Mutex,
};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CheckinResult {
    pub outcome: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default)]
    pub credit: f64,
    #[serde(default)]
    pub streak: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub valid_until: Option<DateTime<Utc>>,
    pub checked_at: DateTime<Utc>,
    pub provider: String,
    pub account: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
}

impl CheckinResult {
    pub fn failed(
        provider: &str,
        account: &str,
        account_id: &str,
        message: impl Into<String>,
    ) -> Self {
        Self {
            outcome: "failed".into(),
            message: Some(message.into()),
            credit: 0.0,
            streak: 0,
            valid_until: None,
            checked_at: Utc::now(),
            provider: provider.into(),
            account: account.into(),
            account_id: (!account_id.is_empty()).then(|| account_id.into()),
        }
    }
}

static LEDGER_LOCK: std::sync::LazyLock<Mutex<()>> = std::sync::LazyLock::new(|| Mutex::new(()));

fn read_entries(path: &Path) -> Option<BTreeMap<String, CheckinResult>> {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
}

pub(super) struct CheckinLedger {
    path: PathBuf,
    entries: Mutex<BTreeMap<String, CheckinResult>>,
}

impl CheckinLedger {
    pub fn open(path: impl AsRef<Path>) -> Self {
        let path = path.as_ref().to_owned();
        let entries = std::fs::read(&path)
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or_default();
        Self {
            path,
            entries: Mutex::new(entries),
        }
    }

    pub fn results(&self) -> BTreeMap<String, CheckinResult> {
        let _guard = LEDGER_LOCK.lock().unwrap();
        let entries =
            read_entries(&self.path).unwrap_or_else(|| self.entries.lock().unwrap().clone());
        entries
            .into_values()
            .map(|result| {
                let key = result
                    .account_id
                    .as_deref()
                    .filter(|id| !id.is_empty())
                    .unwrap_or(&result.account);
                (key.to_owned(), result)
            })
            .collect()
    }

    pub fn record(&self, result: CheckinResult) -> std::io::Result<()> {
        let _guard = LEDGER_LOCK.lock().unwrap();
        let key = format!(
            "{}\0{}",
            result.provider,
            result
                .account_id
                .as_deref()
                .filter(|id| !id.is_empty())
                .unwrap_or(&result.account)
        );
        let mut entries =
            read_entries(&self.path).unwrap_or_else(|| self.entries.lock().unwrap().clone());
        entries.insert(key, result);
        *self.entries.lock().unwrap() = entries.clone();
        let bytes = serde_json::to_vec_pretty(&entries).map_err(std::io::Error::other)?;
        let parent = self.path.parent().unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent)?;
        let temp_path = parent.join(format!(".checkin-{}.tmp", uuid::Uuid::new_v4()));
        use std::io::Write;
        let mut temp = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)?;
        let write_result = (|| {
            temp.write_all(&bytes)?;
            temp.sync_all()?;
            std::fs::rename(&temp_path, &self.path)
        })();
        if write_result.is_err() {
            let _ = std::fs::remove_file(&temp_path);
        }
        write_result?;
        Ok(())
    }
}

#[cfg(test)]
mod api1_tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    // go: internal/autoclawcheckin/checkin_test.go::TestLedger_RecordAndResults
    fn ledger_record_and_results_reopen_and_update_without_duplicates() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("checkin.json");
        let ledger = CheckinLedger::open(&path);
        assert!(ledger.results().is_empty());
        let checked_at = Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap();
        let result = |account_id: &str, outcome: &str| CheckinResult {
            outcome: outcome.into(),
            message: None,
            credit: if outcome == "claimed" { 200.0 } else { 0.0 },
            streak: 0,
            valid_until: None,
            checked_at,
            provider: "autoclaw".into(),
            account: if account_id == "c1" { "a" } else { "b" }.into(),
            account_id: Some(account_id.into()),
        };
        ledger.record(result("c1", "claimed")).unwrap();
        ledger.record(result("c2", "done")).unwrap();
        let reopened = CheckinLedger::open(&path);
        assert_eq!(reopened.results().len(), 2);
        reopened.record(result("c1", "done")).unwrap();
        let results = reopened.results();
        assert_eq!(results.len(), 2);
        assert_eq!(results["c1"].outcome, "done");
    }
}
