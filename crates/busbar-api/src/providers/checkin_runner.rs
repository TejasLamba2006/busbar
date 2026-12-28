use std::{future::Future, time::Duration};

use serde_json::Value;

use super::{checkin_ledger::CheckinLedger, minimax_checkin, qoder_checkin};
use crate::ApiState;

/// Starts the Qoder and MiniMax Code periodic check-ins (a pass on boot, then every 30 minutes,
/// only while the operator's `qoderCheckin` / `minimaxCheckin` setting is on). AutoClaw has no
/// loop by design: its claim is operator-triggered (Go `app/server.go`). Call once from
/// busbar-server startup; repeated calls are guarded process-wide. Tasks stop when the shared
/// shutdown channel receives a signal.
pub fn spawn_checkins(state: ApiState) {
    static STARTED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    if STARTED.set(()).is_err() {
        return;
    }
    let (tx, _) = tokio::sync::broadcast::channel::<()>(1);
    let mut shutdown = state.shutdown.subscribe();
    let shutdown_tx = tx.clone();
    tokio::spawn(async move {
        let _ = shutdown.recv().await;
        let _ = shutdown_tx.send(());
    });
    for provider in ["qoder", "minimax"] {
        let state = state.clone();
        let mut stop = tx.subscribe();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(30 * 60));
            loop {
                tokio::select! { _ = stop.recv() => break, _ = interval.tick() => check_provider(&state, provider).await }
            }
        });
    }
}

async fn check_provider(state: &ApiState, provider: &str) {
    match provider {
        "qoder" => {
            tick(state, provider, |provider, id, account, data| async move {
                qoder_checkin::check(state, &provider, &id, &account, qoder_checkin::token(&data))
                    .await;
            })
            .await
        }
        _ => {
            tick(state, provider, |provider, id, account, data| async move {
                let result =
                    minimax_checkin::perform(state, &provider, &id, &account, &data).await;
                let ledger = CheckinLedger::open(state.config.data_dir.join("minimax-checkin.json"));
                let _ = ledger.record(result);
            })
            .await
        }
    }
}

/// Whether the operator switched the `qoderCheckin` / `minimaxCheckin` setting on. Read fresh
/// each pass so a dashboard toggle applies on the next one; no readable setting means off.
fn checkin_enabled(state: &ApiState, provider: &str) -> bool {
    let setting = match provider {
        "qoder" => "qoderCheckin",
        _ => "minimaxCheckin",
    };
    state
        .repo
        .get_settings_raw()
        .ok()
        .and_then(|settings| settings.get(setting).and_then(Value::as_bool))
        .unwrap_or(false)
}

/// Stored connections a check-in runs for: every Qoder site with a token, and MiniMax Code
/// OAuth sign-ins only (a desktop lease stores no token). Each yields `(provider, id, account,
/// data)`.
fn checkin_accounts(state: &ApiState, provider: &str) -> Vec<(String, String, String, Value)> {
    let ids: &[&str] = match provider {
        "qoder" => &["qoder", "qoder-cn", "qoder-team"],
        _ => &["minimax-code", "minimax-code-global"],
    };
    let Ok(rows) = state.repo.get_provider_connections_in_scope("", true, None) else {
        return Vec::new();
    };
    rows.into_iter()
        .filter(|row| ids.contains(&row.provider.as_str()) && !row.id.trim().is_empty())
        .filter_map(|row| {
            let data: Value = serde_json::from_str(&row.data).unwrap_or(Value::Null);
            let has_token = if provider == "qoder" {
                !qoder_checkin::token(&data).is_empty()
            } else {
                row.auth_type == "oauth" && minimax_checkin::access_token(&data).is_some()
            };
            let id = row.id;
            let account = row.name.or(row.email).unwrap_or_else(|| id.clone());
            has_token.then_some((row.provider, id, account, data))
        })
        .collect()
}

/// One pass: nothing when the setting is off, else `check` once per eligible account.
async fn tick<F, Fut>(state: &ApiState, provider: &str, check: F)
where
    F: Fn(String, String, String, Value) -> Fut,
    Fut: Future<Output = ()>,
{
    if !checkin_enabled(state, provider) {
        return;
    }
    for (site, id, account, data) in checkin_accounts(state, provider) {
        check(site, id, account, data).await;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use chrono::Utc;
    use serde_json::json;

    use super::*;
    use crate::providers::{checkin_ledger::CheckinResult, tests::test_state};

    fn set_setting(state: &ApiState, name: &str, enabled: bool) {
        let mut updates = serde_json::Map::new();
        updates.insert(name.into(), json!(enabled));
        state.repo.update_settings_raw(&updates).unwrap();
    }

    fn connection(state: &ApiState, id: &str, provider: &str, auth_type: &str, data: Value) {
        let data = data.as_object().unwrap().clone();
        state
            .repo
            .create_provider_connection(id, provider, auth_type, id, None, &data)
            .unwrap();
    }

    #[tokio::test]
    // go: internal/minimaxcheckin/checkin_test.go::TestLoop_TickClaimsEnabledAccounts
    async fn tick_checks_in_every_enabled_minimax_account() {
        let (_file, state) = test_state();
        set_setting(&state, "minimaxCheckin", true);
        connection(&state, "c1", "minimax-code", "oauth", json!({"accessToken":"t"}));
        connection(&state, "c2", "minimax-code-global", "oauth", json!({"accessToken":"t"}));
        let dir = tempfile::tempdir().unwrap();
        let ledger = CheckinLedger::open(dir.path().join("checkin.json"));
        let calls = AtomicUsize::new(0);
        let (ledger_ref, calls_ref) = (&ledger, &calls);
        tick(&state, "minimax", |provider, id, account, _| async move {
            calls_ref.fetch_add(1, Ordering::SeqCst);
            let mut result = CheckinResult::failed(&provider, &account, &id, "");
            result.outcome = "claimed".into();
            result.message = None;
            result.credit = 20.0;
            result.checked_at = Utc::now();
            ledger_ref.record(result).unwrap();
        })
        .await;
        assert_eq!(calls.load(Ordering::SeqCst), 2, "checker call count");
        assert_eq!(ledger.results().len(), 2, "ledger results");
    }

    #[tokio::test]
    // go: internal/minimaxcheckin/checkin_test.go::TestLoop_DisabledDoesNothing
    async fn disabled_tick_never_calls_the_checker() {
        let (_file, state) = test_state();
        set_setting(&state, "minimaxCheckin", false);
        connection(&state, "c1", "minimax-code", "oauth", json!({"accessToken":"t"}));
        let calls = AtomicUsize::new(0);
        let calls_ref = &calls;
        tick(&state, "minimax", |_, _, _, _| async move {
            calls_ref.fetch_add(1, Ordering::SeqCst);
        })
        .await;
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    // go: internal/minimaxcheckin/checkin_test.go::TestConfigFromRepo_NilIsDisabled
    fn missing_checkin_setting_is_disabled() {
        let (_file, state) = test_state();
        assert!(!checkin_enabled(&state, "minimax"));
        assert!(!checkin_enabled(&state, "qoder"));
        set_setting(&state, "minimaxCheckin", true);
        assert!(checkin_enabled(&state, "minimax"), "a toggle applies on the next read");
        assert!(!checkin_enabled(&state, "qoder"));
    }

    #[test]
    // go: internal/minimaxcheckin/checkin_test.go::TestRepoAccounts_NilIsEmpty
    fn empty_repo_has_no_minimax_accounts_and_leases_are_skipped() {
        let (_file, state) = test_state();
        assert!(checkin_accounts(&state, "minimax").is_empty());
        connection(&state, "lease", "minimax-code", "oauth", json!({}));
        connection(&state, "key", "minimax-code", "apikey", json!({"accessToken":"t"}));
        assert!(checkin_accounts(&state, "minimax").is_empty());
    }
}
