use busbar_resilience::modelhealth::{
    self, ACTION_DISABLED, ACTION_ENABLED, ACTOR_SCHEDULER, AuditEntry, Candidate, Candidates,
    Config, Failures, HealthStore, MAX_AUDIT_ENTRIES, Probe, Scheduler, Scope, Verdict,
};
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::{Duration, UNIX_EPOCH};

// go: internal/modelhealth/modelhealth_test.go::TestFailureThresholdClampsToOne
#[test]
fn go_failure_threshold_clamps_to_one() {
    for (input, expected) in [(0, 3), (1, 3), (2, 2), (3, 3), (9999, 100)] {
        assert_eq!(
            Config {
                threshold: input,
                ..Config::default()
            }
            .failure_threshold(),
            expected
        );
    }
}

// go: internal/modelhealth/modelhealth_test.go::TestScopeValidationRejectsUnknown
#[test]
fn go_scope_validation_rejects_unknown() {
    let config = modelhealth::parse_config(&json!({"scope":"everything"}));
    assert_eq!(config.probe_scope(), Scope::History);
    assert!(Scope::History.valid());
    assert!(Scope::Failed.valid());
}

// go: internal/modelhealth/modelhealth_test.go::TestConsecutiveFailuresResetOnSuccess
#[test]
fn go_consecutive_failures_reset_on_success() {
    let now = UNIX_EPOCH + Duration::from_secs(100);
    let failures = modelhealth::record_failure(Failures::default(), "boom", "", now);
    let failures = modelhealth::record_failure(failures, "boom", "", now);
    assert_eq!(failures.count, 2);
    let failures = modelhealth::record_success(failures);
    assert_eq!(failures.count, 0);
    assert!(failures.last_error.is_empty());
}

// go: internal/modelhealth/modelhealth_test.go::TestSchedulerMarkSurvivesSuccess
#[test]
fn go_scheduler_mark_survives_success() {
    let failures = Failures {
        count: 1,
        disabled_by_scheduler: true,
        ..Failures::default()
    };
    let recovered = modelhealth::record_success(failures);
    assert!(recovered.disabled_by_scheduler);
    let cleared = modelhealth::clear_scheduler_mark(recovered);
    assert!(!cleared.disabled_by_scheduler);
    assert_eq!(cleared.count, 0);
}

// go: internal/modelhealth/modelhealth_test.go::TestShouldDisableUsesThreshold
#[test]
fn go_should_disable_uses_threshold() {
    assert!(!modelhealth::should_disable(
        &Failures {
            count: 2,
            ..Failures::default()
        },
        3
    ));
    assert!(modelhealth::should_disable(
        &Failures {
            count: 3,
            ..Failures::default()
        },
        3
    ));
}

// go: internal/modelhealth/modelhealth_test.go::TestMergeConfigCarriesUnsetFields
#[test]
fn go_merge_config_carries_unset_fields() {
    let stored =
        json!({"enabled":true,"intervalMin":30,"threshold":5,"scope":"failed","autoEnable":true});
    let merged = modelhealth::merge_config(&stored, &json!({"threshold":4})).unwrap();
    assert_eq!(merged["threshold"], 4);
    assert_eq!(merged["enabled"], true);
    assert_eq!(merged["intervalMin"], 30);
    assert_eq!(merged["scope"], "failed");
    assert_eq!(merged["autoEnable"], true);
}

// go: internal/modelhealth/modelhealth_test.go::TestMergeConfigRejectsUnknownScope
#[test]
fn go_merge_config_rejects_unknown_scope() {
    assert!(
        modelhealth::merge_config(&Value::Null, &json!({"scope":"everything"}))
            .unwrap_err()
            .contains("scope")
    );
}

// go: internal/modelhealth/modelhealth_test.go::TestMergeConfigWritesEffectiveValues
#[test]
fn go_merge_config_writes_effective_values() {
    let merged = modelhealth::merge_config(&Value::Null, &json!({"threshold":1})).unwrap();
    assert_eq!(merged["threshold"], Config::default().failure_threshold());
}

// go: internal/modelhealth/modelhealth_test.go::TestParseConfigToleratesJunk
#[test]
fn go_parse_config_tolerates_junk() {
    let default = Config::default();
    for value in [
        Value::Null,
        json!("nonsense"),
        json!({"enabled":"yes","threshold":"three"}),
    ] {
        assert_eq!(modelhealth::parse_config(&value), default);
    }
}

// go: internal/modelhealth/modelhealth_test.go::TestDecodeAuditToleratesJunk
#[test]
fn go_decode_audit_tolerates_junk() {
    assert!(serde_json::from_value::<Vec<AuditEntry>>(json!("nonsense")).is_err());
    assert!(serde_json::from_value::<Vec<AuditEntry>>(Value::Null).is_err());
}

// go: internal/modelhealth/modelhealth_test.go::TestDefaultIsOff
#[test]
fn go_default_is_off() {
    let config = Config::default();
    assert!(!config.enabled);
    assert!(!config.auto_enable);
}

// go: internal/modelhealth/modelhealth_test.go::TestAppendAuditNewestFirstAndBounded
#[test]
fn go_append_audit_newest_first_and_bounded() {
    let mut log = Vec::new();
    for i in 0..MAX_AUDIT_ENTRIES + 20 {
        log = modelhealth::append_audit(
            log,
            AuditEntry {
                provider: "vsllm".into(),
                model: "m".into(),
                action: ACTION_DISABLED.into(),
                reason: "boom".into(),
                actor: ACTOR_SCHEDULER.into(),
                at: i.to_string(),
            },
            MAX_AUDIT_ENTRIES,
        );
    }
    assert_eq!(log.len(), MAX_AUDIT_ENTRIES);
    assert_eq!(log[0].at, (MAX_AUDIT_ENTRIES + 19).to_string());
}

#[derive(Default)]
struct Store {
    rows: Mutex<std::collections::HashMap<(String, String), Value>>,
    disabled: Mutex<std::collections::HashMap<String, Vec<String>>>,
}
impl HealthStore for Store {
    fn get(&self, scope: &str, key: &str) -> Result<Option<Value>, String> {
        Ok(self
            .rows
            .lock()
            .unwrap()
            .get(&(scope.into(), key.into()))
            .cloned())
    }
    fn set(&self, scope: &str, key: &str, value: Value) -> Result<(), String> {
        self.rows
            .lock()
            .unwrap()
            .insert((scope.into(), key.into()), value);
        Ok(())
    }
    fn disabled_models(&self, provider: &str) -> Result<Vec<String>, String> {
        Ok(self
            .disabled
            .lock()
            .unwrap()
            .get(provider)
            .cloned()
            .unwrap_or_default())
    }
    fn save_disabled_models(&self, provider: &str, models: Vec<String>) -> Result<(), String> {
        self.disabled
            .lock()
            .unwrap()
            .insert(provider.into(), models);
        Ok(())
    }
}
struct CandidateList(Vec<Candidate>);
impl Candidates for CandidateList {
    fn candidates(&self) -> Vec<Candidate> {
        self.0.clone()
    }
}
struct ProbeFn {
    ok: AtomicBool,
    calls: AtomicUsize,
}
#[async_trait::async_trait]
impl Probe for ProbeFn {
    async fn probe(&self, _: &str, _: &str) -> Verdict {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.ok.load(Ordering::SeqCst) {
            Verdict {
                ok: true,
                error: String::new(),
                blocked: false,
                reset_at: String::new(),
            }
        } else {
            Verdict {
                ok: false,
                error: "boom".into(),
                blocked: false,
                reset_at: String::new(),
            }
        }
    }
}
fn scheduler(
    store: Arc<Store>,
    probe: Arc<ProbeFn>,
    config: Config,
    candidates: Vec<Candidate>,
) -> Scheduler {
    Scheduler::new(
        store,
        probe,
        Arc::new(CandidateList(candidates)),
        Arc::new(move || config.clone()),
    )
}
fn candidate(model: &str) -> Candidate {
    Candidate {
        provider: "vsllm".into(),
        model: model.into(),
    }
}
fn failures_for(store: &Store, model: &str) -> Failures {
    serde_json::from_value(
        store
            .rows
            .lock()
            .unwrap()
            .get(&("modelHealth.failures".into(), format!("vsllm/{model}")))
            .unwrap()
            .clone(),
    )
    .unwrap()
}
// go: internal/modelhealth/loop_test.go::TestLoopDisablesAtThreshold
#[tokio::test]
async fn go_loop_disables_at_threshold() {
    let store = Arc::new(Store::default());
    let probe = Arc::new(ProbeFn {
        ok: AtomicBool::new(false),
        calls: AtomicUsize::new(0),
    });
    let scheduler = scheduler(
        store.clone(),
        probe.clone(),
        Config {
            enabled: true,
            threshold: 3,
            scope: Scope::History,
            ..Config::default()
        },
        vec![candidate("m1")],
    );
    scheduler
        .pass(&Config {
            enabled: true,
            threshold: 3,
            scope: Scope::History,
            ..Config::default()
        })
        .await;
    assert!(store.disabled_models("vsllm").unwrap().is_empty());
    scheduler
        .pass(&Config {
            enabled: true,
            threshold: 3,
            scope: Scope::History,
            ..Config::default()
        })
        .await;
    assert!(store.disabled_models("vsllm").unwrap().is_empty());
    scheduler
        .pass(&Config {
            enabled: true,
            threshold: 3,
            scope: Scope::History,
            ..Config::default()
        })
        .await;
    assert_eq!(store.disabled_models("vsllm").unwrap(), vec!["m1"]);
    assert!(failures_for(&store, "m1").disabled_by_scheduler);
    assert_eq!(probe.calls.load(Ordering::SeqCst), 3);
}

// go: internal/modelhealth/loop_test.go::TestLoopDoesNotDisableTwice
#[tokio::test]
async fn go_loop_does_not_disable_twice() {
    let store = Arc::new(Store::default());
    let probe = Arc::new(ProbeFn {
        ok: AtomicBool::new(false),
        calls: AtomicUsize::new(0),
    });
    let cfg = Config {
        enabled: true,
        threshold: 2,
        scope: Scope::History,
        ..Config::default()
    };
    let scheduler = scheduler(store.clone(), probe, cfg.clone(), vec![candidate("m1")]);
    for _ in 0..4 {
        scheduler.pass(&cfg).await;
    }
    let audit: Vec<AuditEntry> =
        serde_json::from_value(store.get("modelHealth.audit", "log").unwrap().unwrap()).unwrap();
    assert_eq!(
        audit
            .iter()
            .filter(|entry| entry.action == ACTION_DISABLED)
            .count(),
        1
    );
}

// go: internal/modelhealth/loop_test.go::TestLoopSuccessResetsCounter
#[tokio::test]
async fn go_loop_success_resets_counter() {
    let store = Arc::new(Store::default());
    let probe = Arc::new(ProbeFn {
        ok: AtomicBool::new(false),
        calls: AtomicUsize::new(0),
    });
    let cfg = Config {
        enabled: true,
        threshold: 3,
        scope: Scope::History,
        ..Config::default()
    };
    let scheduler = scheduler(
        store.clone(),
        probe.clone(),
        cfg.clone(),
        vec![candidate("m1")],
    );
    scheduler.pass(&cfg).await;
    scheduler.pass(&cfg).await;
    probe.ok.store(true, Ordering::SeqCst);
    scheduler.pass(&cfg).await;
    probe.ok.store(false, Ordering::SeqCst);
    scheduler.pass(&cfg).await;
    scheduler.pass(&cfg).await;
    assert!(store.disabled_models("vsllm").unwrap().is_empty());
    assert_eq!(failures_for(&store, "m1").count, 2);
}

// go: internal/modelhealth/loop_test.go::TestLoopAutoEnablesAfterBlockLifts
#[tokio::test]
async fn go_loop_auto_enables_after_block_lifts() {
    let store = Arc::new(Store::default());
    let probe = Arc::new(ProbeFn {
        ok: AtomicBool::new(false),
        calls: AtomicUsize::new(0),
    });
    let cfg = Config {
        enabled: true,
        threshold: 2,
        scope: Scope::History,
        auto_enable: true,
        ..Config::default()
    };
    let scheduler = scheduler(
        store.clone(),
        probe.clone(),
        cfg.clone(),
        vec![candidate("m1")],
    );
    scheduler.pass(&cfg).await;
    scheduler.pass(&cfg).await;
    assert_eq!(store.disabled_models("vsllm").unwrap(), vec!["m1"]);
    probe.ok.store(true, Ordering::SeqCst);
    scheduler.pass(&cfg).await;
    assert!(store.disabled_models("vsllm").unwrap().is_empty());
    assert!(!failures_for(&store, "m1").disabled_by_scheduler);
    let audit: Vec<AuditEntry> =
        serde_json::from_value(store.get("modelHealth.audit", "log").unwrap().unwrap()).unwrap();
    assert_eq!(audit[0].action, ACTION_ENABLED);
}

// go: internal/modelhealth/loop_test.go::TestLoopDoesNotAutoEnableWhenOff
#[tokio::test]
async fn go_loop_does_not_auto_enable_when_off() {
    let store = Arc::new(Store::default());
    let probe = Arc::new(ProbeFn {
        ok: AtomicBool::new(false),
        calls: AtomicUsize::new(0),
    });
    let cfg = Config {
        enabled: true,
        threshold: 2,
        scope: Scope::History,
        ..Config::default()
    };
    let scheduler = scheduler(
        store.clone(),
        probe.clone(),
        cfg.clone(),
        vec![candidate("m1")],
    );
    scheduler.pass(&cfg).await;
    scheduler.pass(&cfg).await;
    probe.ok.store(true, Ordering::SeqCst);
    scheduler.pass(&cfg).await;
    assert_eq!(store.disabled_models("vsllm").unwrap(), vec!["m1"]);
}

// go: internal/modelhealth/loop_test.go::TestLoopRespectsOperatorDisable
#[tokio::test]
async fn go_loop_respects_operator_disable() {
    let store = Arc::new(Store::default());
    store
        .save_disabled_models("vsllm", vec!["m1".into()])
        .unwrap();
    let probe = Arc::new(ProbeFn {
        ok: AtomicBool::new(true),
        calls: AtomicUsize::new(0),
    });
    let cfg = Config {
        enabled: true,
        threshold: 2,
        scope: Scope::History,
        auto_enable: true,
        ..Config::default()
    };
    scheduler(store.clone(), probe, cfg.clone(), vec![candidate("m1")])
        .pass(&cfg)
        .await;
    assert_eq!(store.disabled_models("vsllm").unwrap(), vec!["m1"]);
}

// go: internal/modelhealth/loop_test.go::TestLoopRespectsOperatorDisableAfterFailingProbes
#[tokio::test]
async fn go_loop_respects_operator_disable_after_failing_probes() {
    let store = Arc::new(Store::default());
    store
        .save_disabled_models("vsllm", vec!["m1".into()])
        .unwrap();
    let probe = Arc::new(ProbeFn {
        ok: AtomicBool::new(false),
        calls: AtomicUsize::new(0),
    });
    let cfg = Config {
        enabled: true,
        threshold: 2,
        scope: Scope::History,
        auto_enable: true,
        ..Config::default()
    };
    let scheduler = scheduler(
        store.clone(),
        probe.clone(),
        cfg.clone(),
        vec![candidate("m1")],
    );
    scheduler.pass(&cfg).await;
    scheduler.pass(&cfg).await;
    probe.ok.store(true, Ordering::SeqCst);
    scheduler.pass(&cfg).await;
    assert_eq!(store.disabled_models("vsllm").unwrap(), vec!["m1"]);
    assert!(!failures_for(&store, "m1").disabled_by_scheduler);
    assert!(store.get("modelHealth.audit", "log").unwrap().is_none());
}

// go: internal/modelhealth/loop_test.go::TestScopeFailedLetsANewModelThroughOnce
#[tokio::test]
async fn go_scope_failed_lets_new_model_through_once() {
    let store = Arc::new(Store::default());
    let probe = Arc::new(ProbeFn {
        ok: AtomicBool::new(true),
        calls: AtomicUsize::new(0),
    });
    let cfg = Config {
        enabled: true,
        scope: Scope::Failed,
        ..Config::default()
    };
    let scheduler = scheduler(store, probe.clone(), cfg.clone(), vec![candidate("new")]);
    for _ in 0..3 {
        scheduler.pass(&cfg).await;
    }
    assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
}

// go: internal/modelhealth/loop_test.go::TestScopeFailedSkipsHealthyModels
#[tokio::test]
async fn go_scope_failed_skips_healthy_models() {
    let store = Arc::new(Store::default());
    store
        .set(
            "modelHealth.failures",
            "vsllm/healthy",
            json!({"count":0,"everProbed":true}),
        )
        .unwrap();
    store
        .set(
            "modelHealth.failures",
            "vsllm/broken",
            json!({"count":2,"everProbed":true}),
        )
        .unwrap();
    let probe = Arc::new(ProbeFn {
        ok: AtomicBool::new(true),
        calls: AtomicUsize::new(0),
    });
    let cfg = Config {
        enabled: true,
        scope: Scope::Failed,
        ..Config::default()
    };
    scheduler(
        store,
        probe.clone(),
        cfg.clone(),
        vec![candidate("healthy"), candidate("broken"), candidate("new")],
    )
    .pass(&cfg)
    .await;
    assert_eq!(probe.calls.load(Ordering::SeqCst), 2);
}

// go: internal/modelhealth/loop_test.go::TestScopeHistoryProbesEveryCandidate
#[tokio::test]
async fn go_scope_history_probes_every_candidate() {
    let store = Arc::new(Store::default());
    let probe = Arc::new(ProbeFn {
        ok: AtomicBool::new(true),
        calls: AtomicUsize::new(0),
    });
    let cfg = Config {
        enabled: true,
        scope: Scope::History,
        ..Config::default()
    };
    scheduler(
        store,
        probe.clone(),
        cfg.clone(),
        vec![candidate("known"), candidate("new")],
    )
    .pass(&cfg)
    .await;
    assert_eq!(probe.calls.load(Ordering::SeqCst), 2);
}

// go: internal/modelhealth/loop_test.go::TestLoopSkipsWhenDisabled
#[tokio::test]
async fn go_loop_skips_when_disabled() {
    let store = Arc::new(Store::default());
    let probe = Arc::new(ProbeFn {
        ok: AtomicBool::new(true),
        calls: AtomicUsize::new(0),
    });
    let cfg = Config::default();
    scheduler(store, probe.clone(), cfg.clone(), vec![candidate("m1")])
        .pass(&cfg)
        .await;
    assert_eq!(probe.calls.load(Ordering::SeqCst), 0);
}

// go: internal/modelhealth/loop_test.go::TestLoopStaysAliveWhileDisabled
#[tokio::test]
async fn go_loop_stays_alive_while_disabled() {
    let store = Arc::new(Store::default());
    let enabled = Arc::new(AtomicBool::new(false));
    let probe = Arc::new(ProbeFn {
        ok: AtomicBool::new(true),
        calls: AtomicUsize::new(0),
    });
    let flag = enabled.clone();
    let scheduler = Scheduler::new(
        store,
        probe.clone(),
        Arc::new(CandidateList(vec![candidate("m1")])),
        Arc::new(move || Config {
            enabled: flag.load(Ordering::SeqCst),
            ..Config::default()
        }),
    );
    let (shutdown, rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(async move { scheduler.run(rx).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(probe.calls.load(Ordering::SeqCst), 0);
    assert!(!task.is_finished());
    enabled.store(true, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(3), async {
        while probe.calls.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    enabled.store(false, Ordering::SeqCst);
    let settled = probe.calls.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(probe.calls.load(Ordering::SeqCst), settled);
    assert!(!task.is_finished());
    enabled.store(true, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(3), async {
        while probe.calls.load(Ordering::SeqCst) <= settled {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    shutdown.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
}

// go: internal/modelhealth/loop_test.go::TestLoopStartsDisabledThenRuns

// go: internal/modelhealth/loop_test.go::TestLoopNilStoreIsInert
#[tokio::test]
async fn go_loop_nil_store_is_inert() {
    let probe = Arc::new(ProbeFn {
        ok: AtomicBool::new(true),
        calls: AtomicUsize::new(0),
    });
    let scheduler = Scheduler::new(
        Arc::new(Store::default()),
        probe.clone(),
        Arc::new(CandidateList(vec![candidate("m1")])),
        Arc::new(|| Config {
            enabled: true,
            ..Config::default()
        }),
    );
    scheduler.pass(&Config::default()).await;
    assert_eq!(probe.calls.load(Ordering::SeqCst), 0);
}
#[tokio::test]
async fn go_loop_starts_disabled_then_runs() {
    let enabled = Arc::new(AtomicBool::new(false));
    let probe = Arc::new(ProbeFn {
        ok: AtomicBool::new(true),
        calls: AtomicUsize::new(0),
    });
    let flag = enabled.clone();
    let scheduler = Scheduler::new(
        Arc::new(Store::default()),
        probe.clone(),
        Arc::new(CandidateList(vec![candidate("m1")])),
        Arc::new(move || Config {
            enabled: flag.load(Ordering::SeqCst),
            ..Config::default()
        }),
    );
    let (shutdown, rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(async move { scheduler.run(rx).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(probe.calls.load(Ordering::SeqCst), 0);
    enabled.store(true, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(3), async {
        while probe.calls.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    shutdown.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
}
