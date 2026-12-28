use chrono::{DateTime, Duration as Cd, SecondsFormat, TimeZone, Utc};
use busbar_policy::budget::session::{
    SessionUsage, admit_session_iteration, admit_session_iteration_ttl, charge_session,
    charge_session_ttl, session_dim, session_usage_for, session_usage_for_ttl,
};
use busbar_policy::budget::teams::{
    TeamLimits, TeamReader, assess_team, resolve_team_window, usd_to_micros,
};
use busbar_policy::budget::{
    Assessment, Limits, ModelReader, PERIOD_DAILY, PERIOD_MONTHLY, PERIOD_TOTAL, PERIOD_WEEKLY,
    ProviderReader, Reader, Spend, Status, TagReader, Window, assess, assess_provider, check,
    check_model, check_provider, check_tag, decide, format_micros, held_micros, key_dim, model_dim,
    reserve, resolve_window, settle, spend_for_tag, tag_dim,
};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::time::Duration;

fn t(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, mo, d, h, mi, s).unwrap()
}

fn lim(micros: i64, tokens: i64, period: &str, alert: i32, hard: bool) -> Limits {
    Limits {
        limit_micros: micros,
        limit_tokens: tokens,
        period: period.into(),
        alert_pct: alert,
        hard_cutoff: hard,
    }
}

// ---------- budget_test.go ----------

// go: internal/budget/budget_test.go::TestResolveWindow
#[test]
fn resolve_window_cases() {
    let now = t(2026, 11, 4, 14, 30, 0);
    let monthly = (
        "2026-11-01T00:00:00Z",
        "2026-12-01T00:00:00Z",
        Some(t(2026, 12, 1, 0, 0, 0)),
    );
    for (name, period, since, until, reset) in [
        (
            "daily",
            PERIOD_DAILY,
            "2026-11-04T00:00:00Z",
            "2026-11-05T00:00:00Z",
            Some(t(2026, 11, 5, 0, 0, 0)),
        ),
        (
            "weekly starts Monday",
            PERIOD_WEEKLY,
            "2026-11-02T00:00:00Z",
            "2026-11-09T00:00:00Z",
            Some(t(2026, 11, 9, 0, 0, 0)),
        ),
        ("monthly", PERIOD_MONTHLY, monthly.0, monthly.1, monthly.2),
        ("total is unbounded", PERIOD_TOTAL, "", "", None),
        (
            "unknown falls back to monthly",
            "yerly",
            monthly.0,
            monthly.1,
            monthly.2,
        ),
        (
            "empty falls back to monthly",
            "",
            monthly.0,
            monthly.1,
            monthly.2,
        ),
    ] {
        let got = resolve_window(period, now);
        assert_eq!(
            (got.since.as_str(), got.until.as_str()),
            (since, until),
            "{name}"
        );
        assert_eq!(got.reset_at, reset, "{name}");
    }
}

// go: internal/budget/budget_test.go::TestResolveWindow_SundayRollsBack
#[test]
fn resolve_window_sunday_rolls_back() {
    let got = resolve_window(PERIOD_WEEKLY, t(2026, 11, 8, 9, 0, 0));
    assert_eq!(got.since, "2026-11-02T00:00:00Z");
}

// go: internal/budget/budget_test.go::TestLimitsArmed
#[test]
fn limits_armed() {
    for (name, l, want) in [
        ("nothing configured", Limits::default(), false),
        ("cost only", lim(1_000_000, 0, "", 0, false), true),
        ("tokens only", lim(0, 1000, "", 0, false), true),
        ("both", lim(1, 1, "", 0, false), true),
        (
            "alert pct alone is not a budget",
            lim(0, 0, "", 80, false),
            false,
        ),
    ] {
        assert_eq!(l.armed(), want, "{name}");
    }
}

// go: internal/budget/budget_test.go::TestDecide
#[test]
fn decide_cases() {
    let sp = |micros, tokens| Spend { micros, tokens };
    // (name, spend, limits, refuse, alerting, axis)
    let cases = [
        (
            "under both ceilings passes",
            sp(500_000, 400),
            lim(1_000_000, 1000, PERIOD_MONTHLY, 80, false),
            false,
            false,
            "",
        ),
        (
            "cost ceiling reached without hard cutoff alerts",
            sp(1_000_000, 10),
            lim(1_000_000, 0, PERIOD_MONTHLY, 80, false),
            false,
            true,
            "",
        ),
        (
            "cost ceiling with hard cutoff refuses",
            sp(1_500_000, 10),
            lim(1_000_000, 0, PERIOD_MONTHLY, 0, true),
            true,
            false,
            "cost",
        ),
        (
            "token ceiling with hard cutoff refuses",
            sp(10, 2000),
            lim(0, 1000, PERIOD_DAILY, 0, true),
            true,
            false,
            "tokens",
        ),
        (
            "cost wins when both are exhausted",
            sp(2_000_000, 5000),
            lim(1_000_000, 1000, "", 0, true),
            true,
            false,
            "cost",
        ),
        (
            "alert threshold crossed on tokens",
            sp(0, 850),
            lim(0, 1000, PERIOD_MONTHLY, 80, false),
            false,
            true,
            "",
        ),
        (
            "alert threshold not yet crossed",
            sp(100_000, 100),
            lim(1_000_000, 0, PERIOD_MONTHLY, 80, false),
            false,
            false,
            "",
        ),
        (
            "alert threshold is inclusive",
            sp(0, 800),
            lim(0, 1000, PERIOD_MONTHLY, 80, false),
            false,
            true,
            "",
        ),
    ];
    let now = t(2026, 11, 4, 14, 30, 0);
    for (name, spend, limits, refuse, alerting, axis) in cases {
        let reset = resolve_window(&limits.period, now).reset_at;
        let got = decide(spend, limits, reset);
        assert_eq!(
            (got.refuse, got.alerting, got.axis.as_str()),
            (refuse, alerting, axis),
            "{name}"
        );
        assert_eq!(got.spend, spend, "{name}");
        assert_eq!(got.reset_at, reset, "{name}");
    }
}

/// Stub ledger reader answering every dimension and counting reads.
struct Stub {
    spend: Spend,
    err: Option<String>,
    calls: AtomicUsize,
}

impl Stub {
    fn new(spend: Spend) -> Self {
        Self {
            spend,
            err: None,
            calls: AtomicUsize::new(0),
        }
    }
    fn failing(msg: &str) -> Self {
        Self {
            err: Some(msg.into()),
            ..Self::new(Spend::default())
        }
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
    fn read(&self) -> Result<Spend, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.err.clone().map_or(Ok(self.spend), Err)
    }
}

impl Reader for Stub {
    fn spend_for_key_since(&self, _: &str, _: &str) -> Result<Spend, String> {
        self.read()
    }
}

// go: internal/budget/budget_test.go::TestCheck
#[test]
fn check_cases() {
    let now = t(2026, 11, 4, 14, 30, 0);
    // unarmed key costs no read
    let r = Stub::new(Spend {
        micros: 9_999_999,
        tokens: 0,
    });
    let d = check(Some(&r), "sk-test", Limits::default(), now);
    assert!(!d.refuse && !d.alerting);
    assert_eq!(r.calls(), 0, "an unarmed key must cost no read");
    // empty key costs no read
    let r = Stub::new(Spend::default());
    assert!(!check(Some(&r), "", lim(1, 0, "", 0, false), now).refuse);
    assert_eq!(r.calls(), 0);
    // read failure fails open
    let r = Stub::failing("db down");
    assert!(!check(Some(&r), "sk-test", lim(1, 0, "", 0, true), now).refuse);
    assert_eq!(r.calls(), 1);
    // nil reader fails open
    assert!(!check::<Stub, _>(None, "sk-test", lim(1, 0, "", 0, true), now).refuse);
    // exhausted key refuses
    let r = Stub::new(Spend {
        micros: 2_000_000,
        tokens: 10,
    });
    let d = check(
        Some(&r),
        "sk-test",
        lim(1_000_000, 0, PERIOD_MONTHLY, 0, true),
        now,
    );
    assert!(d.refuse && d.axis == "cost", "{d:?}");
    assert_eq!(d.spend.micros, 2_000_000);
}

// go: internal/budget/budget_test.go::TestFormatMicros
#[test]
fn format_micros_cases() {
    for (micros, want) in [
        (0, "0.00"),
        (1_000_000, "1.00"),
        (1_500_000, "1.50"),
        (123_456, "0.12"),
        (2_500_000, "2.50"),
    ] {
        assert_eq!(format_micros(micros), want);
    }
}

// go: internal/budget/budget_test.go::TestAssess
#[test]
fn assess_cases() {
    let now = t(2026, 11, 4, 14, 30, 0);
    let reset = "2026-12-01T00:00:00Z";
    let asm =
        |l: &Limits, spend: Spend, rm: i64, rt: i64, status: Status, reset: &str| Assessment {
            limits: l.clone(),
            spend,
            remaining_micros: rm,
            remaining_tokens: rt,
            status,
            reset_at: reset.into(),
        };
    let sp = |micros, tokens| Spend { micros, tokens };
    let l1 = lim(1_000_000, 1000, PERIOD_MONTHLY, 80, false);
    let l2 = lim(1_000_000, 0, PERIOD_MONTHLY, 80, false);
    let l3 = lim(1_000_000, 0, PERIOD_MONTHLY, 80, true);
    let l4 = lim(1_000_000, 0, PERIOD_TOTAL, 0, true);
    let unarmed = lim(0, 0, "", 80, false);
    let cases = [
        (
            "unarmed limits measure nothing",
            unarmed.clone(),
            Spend::default(),
            asm(&unarmed, Spend::default(), 0, 0, Status::Ok, ""),
        ),
        (
            "under the alert threshold is ok",
            l1.clone(),
            sp(400_000, 500),
            asm(&l1, sp(400_000, 500), 600_000, 500, Status::Ok, reset),
        ),
        (
            "past the alert threshold approaches",
            l2.clone(),
            sp(900_000, 0),
            asm(&l2, sp(900_000, 0), 100_000, 0, Status::Approaching, reset),
        ),
        (
            "at the ceiling with a hard cutoff is exhausted",
            l3.clone(),
            sp(2_000_000, 0),
            asm(&l3, sp(2_000_000, 0), 0, 0, Status::Exhausted, reset),
        ),
        (
            "at the ceiling without a hard cutoff approaches",
            l2.clone(),
            sp(1_000_000, 0),
            asm(&l2, sp(1_000_000, 0), 0, 0, Status::Approaching, reset),
        ),
        (
            "total period never resets",
            l4.clone(),
            sp(500_000, 0),
            asm(&l4, sp(500_000, 0), 500_000, 0, Status::Ok, ""),
        ),
    ];
    for (name, limits, spend, want) in cases {
        let r = Stub::new(spend);
        let got = assess(Some(&r), "sk-test", limits.clone(), now)
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(r.calls(), usize::from(limits.armed()), "{name}: reads");
        assert_eq!(got, want, "{name}");
    }
    let r = Stub::failing("db down");
    let err = assess(
        Some(&r),
        "sk-test",
        lim(1_000_000, 0, PERIOD_MONTHLY, 0, true),
        now,
    )
    .unwrap_err();
    assert!(err.contains("db down"), "{err}");
}

// ---------- budget_tag_test.go ----------

#[derive(Default)]
struct TagMap(HashMap<String, Spend>);

impl TagReader for TagMap {
    fn spend_for_key_tag_since(&self, key: &str, tag: &str, _: &str) -> Result<Spend, String> {
        Ok(self
            .0
            .get(&format!("{key}|{tag}"))
            .copied()
            .unwrap_or_default())
    }
}

struct TagSince(Mutex<String>);

impl TagReader for TagSince {
    fn spend_for_key_tag_since(&self, _: &str, _: &str, since: &str) -> Result<Spend, String> {
        *self.0.lock() = since.to_owned();
        Ok(Spend {
            micros: 100,
            tokens: 0,
        })
    }
}

struct TagErr;

impl TagReader for TagErr {
    fn spend_for_key_tag_since(&self, _: &str, _: &str, _: &str) -> Result<Spend, String> {
        Err("ledger down".into())
    }
}

// go: internal/budget/budget_tag_test.go::TestCheckTagRefusesAtCeiling
#[test]
fn check_tag_refuses_at_ceiling() {
    let now = t(2026, 12, 18, 10, 0, 0);
    let limits = lim(1_000_000, 0, PERIOD_MONTHLY, 0, true);
    for (name, micros, refuse) in [
        ("at_ceiling", 1_000_000, true),
        ("over_ceiling", 2_500_000, true),
        ("under_ceiling", 999_999, false),
        ("no_spend", 0, false),
    ] {
        let reader = TagMap(HashMap::from([(
            "sk-k|team-a".to_owned(),
            Spend { micros, tokens: 0 },
        )]));
        let d = check_tag(Some(&reader), "sk-k", "team-a", limits.clone(), now);
        assert_eq!(d.refuse, refuse, "{name}");
        if refuse {
            assert_eq!(d.axis, "cost", "{name}");
        }
        assert_eq!(d.spend.micros, micros, "{name}");
    }
}

// go: internal/budget/budget_tag_test.go::TestCheckTagReadsTheTagWindow
#[test]
fn check_tag_reads_the_tag_window() {
    let now = t(2026, 12, 18, 10, 0, 0);
    let cap = TagSince(Mutex::default());
    check_tag(
        Some(&cap),
        "sk-k",
        "team-a",
        lim(1_000_000, 0, PERIOD_DAILY, 0, true),
        now,
    );
    assert_eq!(*cap.0.lock(), resolve_window(PERIOD_DAILY, now).since);
}

// go: internal/budget/budget_tag_test.go::TestCheckTagInertWithoutTagOrLimits
#[test]
fn check_tag_inert_without_tag_or_limits() {
    let now = Utc::now();
    let armed = lim(1_000_000, 0, PERIOD_TOTAL, 0, true);
    let empty = TagMap::default();
    let inert = |d: busbar_policy::budget::Decision| !d.refuse && !d.alerting;
    assert!(
        inert(check_tag(Some(&empty), "", "team-a", armed.clone(), now)),
        "untagged request refused"
    );
    assert!(
        inert(check_tag(
            Some(&empty),
            "sk-k",
            "team-a",
            Limits::default(),
            now
        )),
        "unarmed limits refused"
    );
    assert!(
        inert(check_tag(Some(&empty), "sk-k", "", armed.clone(), now)),
        "missing tag refused"
    );
    assert!(
        inert(check_tag::<TagMap, _>(None, "sk-k", "team-a", armed, now)),
        "nil reader refused"
    );
}

// go: internal/budget/budget_tag_test.go::TestCheckTagFailsOpenOnReadError
#[test]
fn check_tag_fails_open_on_read_error() {
    let d = check_tag(
        Some(&TagErr),
        "sk-k",
        "team-a",
        lim(1, 0, PERIOD_TOTAL, 0, true),
        Utc::now(),
    );
    assert!(
        !d.refuse,
        "a failed ledger read must not refuse the request"
    );
}

// go: internal/budget/budget_tag_test.go::TestSpendForTagZeroWithoutInputs
#[test]
fn spend_for_tag_zero_without_inputs() {
    let reader = TagMap(HashMap::from([(
        "sk-k|team-a".to_owned(),
        Spend {
            micros: 5_000_000,
            tokens: 0,
        },
    )]));
    assert_eq!(
        spend_for_tag(Some(&reader), "sk-k", "", &Window::default())
            .unwrap()
            .micros,
        0
    );
    assert_eq!(
        spend_for_tag(Some(&reader), "", "team-a", &Window::default())
            .unwrap()
            .micros,
        0
    );
}

// ---------- budget_provider_test.go ----------

struct Prov {
    spend: Mutex<Spend>,
    err: Option<String>,
    since: Mutex<String>,
}

impl Prov {
    fn new(spend: Spend) -> Self {
        Self {
            spend: Mutex::new(spend),
            err: None,
            since: Mutex::default(),
        }
    }
}

impl ProviderReader for Prov {
    fn spend_for_provider_since(&self, _: &str, since: &str) -> Result<Spend, String> {
        *self.since.lock() = since.to_owned();
        self.err.clone().map_or(Ok(*self.spend.lock()), Err)
    }
}

// go: internal/budget/budget_provider_test.go::TestCheckProviderRefusesOnlyOnHardCutoff
#[test]
fn check_provider_refuses_only_on_hard_cutoff() {
    let now = t(2026, 12, 18, 10, 0, 0);
    let r = Prov::new(Spend {
        micros: 1000,
        tokens: 0,
    });
    let mut limits = lim(1000, 0, PERIOD_DAILY, 0, true);
    let d = check_provider(Some(&r), "node-nara", limits.clone(), now);
    assert!(d.refuse && d.axis == "cost", "{d:?}");
    assert_eq!(d.spend.micros, 1000);
    limits.hard_cutoff = false;
    let d = check_provider(Some(&r), "node-nara", limits, now);
    assert!(!d.refuse && d.alerting, "{d:?}");
}

// go: internal/budget/budget_provider_test.go::TestCheckProviderAlertThresholdIsAPercentage
#[test]
fn check_provider_alert_threshold_is_a_percentage() {
    let r = Prov::new(Spend {
        micros: 500,
        tokens: 0,
    });
    let limits = lim(1000, 0, PERIOD_MONTHLY, 50, false);
    let d = check_provider(Some(&r), "node-nara", limits.clone(), Utc::now());
    assert!(!d.refuse && d.alerting, "{d:?}");
    *r.spend.lock() = Spend {
        micros: 499,
        tokens: 0,
    };
    let d = check_provider(Some(&r), "node-nara", limits, Utc::now());
    assert!(!d.alerting && !d.refuse, "{d:?}");
}

// go: internal/budget/budget_provider_test.go::TestCheckProviderResolvesTheWindowForTheRead
#[test]
fn check_provider_resolves_the_window_for_the_read() {
    let now = t(2026, 12, 18, 10, 0, 0);
    let r = Prov::new(Spend {
        micros: 1,
        tokens: 0,
    });
    let mut limits = lim(1000, 0, PERIOD_DAILY, 0, false);
    check_provider(Some(&r), "node-nara", limits.clone(), now);
    assert_eq!(*r.since.lock(), resolve_window(PERIOD_DAILY, now).since);
    limits.period = String::new();
    check_provider(Some(&r), "node-nara", limits, now);
    assert_eq!(
        *r.since.lock(),
        resolve_window(PERIOD_MONTHLY, now).since,
        "empty period is the monthly default"
    );
}

// go: internal/budget/budget_provider_test.go::TestCheckProviderFailsOpenOnAReadError
#[test]
fn check_provider_fails_open_on_a_read_error() {
    let mut r = Prov::new(Spend::default());
    r.err = Some("db gone".into());
    let d = check_provider(
        Some(&r),
        "node-nara",
        lim(1, 0, PERIOD_DAILY, 0, true),
        Utc::now(),
    );
    assert!(!d.refuse && !d.alerting, "{d:?}");
}

// go: internal/budget/budget_provider_test.go::TestCheckProviderUnarmedCostsNoRead
#[test]
fn check_provider_unarmed_costs_no_read() {
    let r = Prov::new(Spend::default());
    let d = check_provider(
        Some(&r),
        "node-nara",
        lim(0, 0, PERIOD_MONTHLY, 80, false),
        Utc::now(),
    );
    assert!(!d.refuse && !d.alerting);
    assert_eq!(
        *r.since.lock(),
        "",
        "an unarmed budget must not read the ledger"
    );
}

// go: internal/budget/budget_provider_test.go::TestAssessProviderMirrorsTheEnforcedDecision
#[test]
fn assess_provider_mirrors_the_enforced_decision() {
    let now = t(2026, 12, 18, 10, 0, 0);
    let r = Prov::new(Spend {
        micros: 600,
        tokens: 400,
    });
    let mut limits = lim(1000, 500, PERIOD_WEEKLY, 50, false);
    let a = assess_provider(Some(&r), "node-nara", limits.clone(), now).unwrap();
    assert_eq!(a.status, Status::Approaching);
    assert_eq!(
        a.spend,
        Spend {
            micros: 600,
            tokens: 400
        }
    );
    assert_eq!((a.remaining_micros, a.remaining_tokens), (400, 100));
    assert_eq!(
        a.reset_at,
        resolve_window(PERIOD_WEEKLY, now)
            .reset_at
            .unwrap()
            .to_rfc3339_opts(SecondsFormat::Secs, true)
    );
    *r.spend.lock() = Spend {
        micros: 1000,
        tokens: 0,
    };
    limits.hard_cutoff = true;
    let a = assess_provider(Some(&r), "node-nara", limits, now).unwrap();
    assert_eq!((a.status, a.remaining_micros), (Status::Exhausted, 0));
}

// go: internal/budget/budget_provider_test.go::TestAssessProviderReportsAReadFailure
#[test]
fn assess_provider_reports_a_read_failure() {
    let mut r = Prov::new(Spend::default());
    r.err = Some("db gone".into());
    assert!(
        assess_provider(
            Some(&r),
            "node-nara",
            lim(1000, 0, PERIOD_DAILY, 0, false),
            Utc::now()
        )
        .is_err(),
        "a failed spend read was swallowed"
    );
}

// ---------- budget_model_test.go ----------

#[derive(Default)]
struct ModelMap(HashMap<String, Spend>);

impl ModelReader for ModelMap {
    fn spend_for_model_since(
        &self,
        key: &str,
        models: &[String],
        _: &str,
    ) -> Result<Spend, String> {
        Ok(self
            .0
            .get(&format!("{key}|{}", models.join(",")))
            .copied()
            .unwrap_or_default())
    }
}

struct ModelSince(Mutex<String>);

impl ModelReader for ModelSince {
    fn spend_for_model_since(&self, _: &str, _: &[String], since: &str) -> Result<Spend, String> {
        *self.0.lock() = since.to_owned();
        Ok(Spend::default())
    }
}

struct ModelErr;

impl ModelReader for ModelErr {
    fn spend_for_model_since(&self, _: &str, _: &[String], _: &str) -> Result<Spend, String> {
        Err("ledger down".into())
    }
}

fn strs(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| (*s).to_owned()).collect()
}

// go: internal/budget/budget_model_test.go::TestCheckModelRefusesAtCeiling
#[test]
fn check_model_refuses_at_ceiling() {
    let now = t(2026, 12, 18, 10, 0, 0);
    let limits = lim(1_000_000, 0, PERIOD_MONTHLY, 0, true);
    for (name, micros, refuse) in [
        ("at_ceiling", 1_000_000, true),
        ("over_ceiling", 2_500_000, true),
        ("under_ceiling", 999_999, false),
        ("no_spend", 0, false),
    ] {
        let reader = ModelMap(HashMap::from([(
            "sk-k|claude-opus-5,anthropic/claude-opus-5".to_owned(),
            Spend { micros, tokens: 0 },
        )]));
        let d = check_model(
            Some(&reader),
            "sk-k",
            &strs(&["claude-opus-5", "anthropic/claude-opus-5"]),
            limits.clone(),
            now,
        );
        assert_eq!(d.refuse, refuse, "{name}");
        if refuse {
            assert_eq!(d.axis, "cost", "{name}");
        }
    }
}

// go: internal/budget/budget_model_test.go::TestCheckModelResolvesTheSameWindow
#[test]
fn check_model_resolves_the_same_window() {
    let now = t(2026, 12, 18, 10, 0, 0);
    let cap = ModelSince(Mutex::default());
    check_model(
        Some(&cap),
        "sk-k",
        &strs(&["m"]),
        lim(1, 0, PERIOD_MONTHLY, 0, false),
        now,
    );
    assert_eq!(*cap.0.lock(), resolve_window(PERIOD_MONTHLY, now).since);
}

// go: internal/budget/budget_model_test.go::TestCheckModelFailsOpenOnReadError
#[test]
fn check_model_fails_open_on_read_error() {
    let d = check_model(
        Some(&ModelErr),
        "sk-k",
        &strs(&["m"]),
        lim(1, 0, PERIOD_TOTAL, 0, true),
        Utc::now(),
    );
    assert!(!d.refuse, "a failed ledger read must fail open");
}

// go: internal/budget/budget_model_test.go::TestCheckModelInertWithoutAScope
#[test]
fn check_model_inert_without_a_scope() {
    let now = Utc::now();
    let limits = lim(1_000_000, 0, PERIOD_MONTHLY, 0, true);
    let empty = ModelMap::default();
    assert!(!check_model::<ModelMap, _>(None, "sk-k", &strs(&["m"]), limits.clone(), now).refuse);
    assert!(!check_model(Some(&empty), "sk-k", &[], limits.clone(), now).refuse);
    assert!(!check_model(Some(&empty), "", &strs(&["m"]), limits, now).refuse);
    assert!(!check_model(Some(&empty), "sk-k", &strs(&["m"]), Limits::default(), now).refuse);
}

// ---------- reservation_test.go ----------

// go: internal/budget/reservation_test.go::TestReservationHoldLifecycle
#[test]
fn reservation_hold_lifecycle() {
    let dim = key_dim("sk-rlc...0001");
    assert_eq!(held_micros(&dim), 0, "fresh registry");
    let id = reserve(std::slice::from_ref(&dim), 250_000);
    assert_ne!(id, 0);
    assert_eq!(held_micros(&dim), 250_000);
    assert_eq!(settle(id), 250_000);
    assert_eq!(held_micros(&dim), 0);
    assert_eq!(settle(id), 0, "double settle");
    assert_eq!(reserve(&[dim], 0), 0);
    assert_eq!(reserve(&[], 250_000), 0);
}

// go: internal/budget/reservation_test.go::TestReservationHoldsAreIsolatedPerDimension
#[test]
fn reservation_holds_are_isolated_per_dimension() {
    let key = key_dim("sk-rid...0001");
    let tag = tag_dim("sk-rid...0001", "team-a");
    let id = reserve(&[key, tag.clone()], 100_000);
    assert_eq!(held_micros(&key_dim("sk-rid...0002")), 0);
    assert_eq!(held_micros(&tag), 100_000);
    settle(id);
}

// go: internal/budget/reservation_test.go::TestCheckCountsInFlightHolds
#[test]
fn check_counts_in_flight_holds() {
    let now = t(2026, 12, 18, 10, 0, 0);
    let raw = "sk-rch...0001";
    let dim = key_dim(raw);
    let limits = lim(1_000_000, 0, PERIOD_MONTHLY, 0, true);
    let r = Stub::new(Spend {
        micros: 400_000,
        tokens: 0,
    });

    let id = reserve(std::slice::from_ref(&dim), 700_000);
    assert!(
        check(Some(&r), raw, limits.clone(), now).refuse,
        "spend+hold over a hard ceiling must refuse"
    );
    assert_eq!(r.calls(), 1);
    settle(id);
    assert!(
        !check(Some(&r), raw, limits.clone(), now).refuse,
        "after the hold settles the request is admitted"
    );

    let soft = lim(1_000_000, 0, PERIOD_MONTHLY, 0, false);
    let id = reserve(&[dim], 900_000);
    let d = check(Some(&r), raw, soft, now);
    assert!(!d.refuse, "soft budget must never refuse");
    assert!(d.alerting, "spend+hold past the ceiling must alert");
    settle(id);

    let other = reserve(&[key_dim("sk-rch...0002")], 900_000);
    assert!(
        !check(Some(&r), raw, limits, now).refuse,
        "another key's hold must not refuse this key"
    );
    settle(other);
}

// go: internal/budget/reservation_test.go::TestCheckTagAndCheckModelCountTheirHolds
#[test]
fn check_tag_and_check_model_count_their_holds() {
    let now = t(2026, 12, 18, 10, 0, 0);
    let raw = "sk-rtm...0001";
    let limits = lim(1_000_000, 0, PERIOD_MONTHLY, 0, true);

    let tag_reader = TagMap(HashMap::from([(
        format!("{raw}|team-a"),
        Spend {
            micros: 500_000,
            tokens: 0,
        },
    )]));
    let hold = reserve(&[tag_dim(raw, "team-a")], 600_000);
    assert!(
        check_tag(Some(&tag_reader), raw, "team-a", limits.clone(), now).refuse,
        "tag spend+hold"
    );
    settle(hold);

    let model_reader = ModelMap(HashMap::from([(
        format!("{raw}|deepseek-chat,deepseek/deepseek-chat"),
        Spend {
            micros: 500_000,
            tokens: 0,
        },
    )]));
    let spellings = strs(&["deepseek-chat", "deepseek/deepseek-chat"]);
    let hold = reserve(&[model_dim(raw, &spellings)], 600_000);
    assert!(
        check_model(Some(&model_reader), raw, &spellings, limits, now).refuse,
        "model spend+hold"
    );
    assert_eq!(
        held_micros(&model_dim(
            raw,
            &strs(&["deepseek/deepseek-chat", "deepseek-chat"])
        )),
        600_000,
        "reordered spelling is the same dimension"
    );
    settle(hold);
}

// ---------- session_test.go ----------

/// Session counters are process-global and the eviction test shrinks the TTL for
/// the whole map, so the session tests run one at a time.
static SESSION_SERIAL: Mutex<()> = Mutex::new(());

// go: internal/budget/session_test.go::TestSessionCountersChargeAndRead
#[test]
fn session_counters_charge_and_read() {
    let _g = SESSION_SERIAL.lock();
    charge_session("sk-a", "sess-1", 250_000);
    charge_session("sk-a", "sess-1", 250_000);
    charge_session("sk-b", "sess-1", 999_000); // same session, other key
    charge_session("sk-a", "sess-1", 0); // free turn: no charge
    charge_session("sk-a", "sess-1", -5); // nonsense: ignored
    assert_eq!(session_usage_for("sk-a", "sess-1").micros, 500_000);
    assert_eq!(session_usage_for("sk-b", "sess-1").micros, 999_000);
    assert_eq!(
        session_usage_for("sk-a", "sess-unknown"),
        SessionUsage::default()
    );
    assert_eq!(session_usage_for("", "sess-1"), SessionUsage::default());
}

// go: internal/budget/session_test.go::TestAdmitSessionIterationCapsAtomically
#[test]
fn admit_session_iteration_caps_atomically() {
    let _g = SESSION_SERIAL.lock();
    const MAX: i64 = 3;
    for i in 0..MAX {
        assert!(
            admit_session_iteration("sk-iter", "sess-cap", MAX),
            "admission {} refused",
            i + 1
        );
    }
    assert_eq!(
        session_usage_for("sk-iter", "sess-cap").iterations as i64,
        MAX
    );
    for i in 0..2 {
        assert!(
            !admit_session_iteration("sk-iter", "sess-cap", MAX),
            "refused admission {} admitted",
            i + 1
        );
    }
    assert_eq!(
        session_usage_for("sk-iter", "sess-cap").iterations as i64,
        MAX,
        "refusals charged"
    );
    assert!(
        admit_session_iteration("sk-iter", "sess-cap", 0),
        "unarmed cap refused"
    );
    assert!(
        admit_session_iteration("sk-iter", "sess-other", -1),
        "negative cap refused"
    );
}

// go: internal/budget/session_test.go::TestAdmitSessionIterationConcurrent
#[test]
fn admit_session_iteration_concurrent() {
    let _g = SESSION_SERIAL.lock();
    const MAX: i64 = 5;
    const WORKERS: usize = 32;
    let admitted = Arc::new(AtomicUsize::new(0));
    let barrier = Arc::new(Barrier::new(WORKERS));
    let handles: Vec<_> = (0..WORKERS)
        .map(|_| {
            let (admitted, barrier) = (admitted.clone(), barrier.clone());
            std::thread::spawn(move || {
                barrier.wait();
                if admit_session_iteration("sk-race", "sess-race", MAX) {
                    admitted.fetch_add(1, Ordering::SeqCst);
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(admitted.load(Ordering::SeqCst) as i64, MAX);
}

// go: internal/budget/session_test.go::TestSessionIdleEviction
#[test]
fn session_idle_eviction() {
    let _g = SESSION_SERIAL.lock();
    let ttl = Duration::from_nanos(1);
    charge_session_ttl("sk-evict", "sess-old", 100, ttl);
    std::thread::sleep(Duration::from_millis(2));
    assert_eq!(
        session_usage_for_ttl("sk-evict", "sess-old", ttl).micros,
        0,
        "idle session must read as a fresh window"
    );
    assert!(
        admit_session_iteration_ttl("sk-evict", "sess-old", 1, ttl),
        "fresh window refused the first iteration"
    );
}

// go: internal/budget/session_test.go::TestSessionDimShape
#[test]
fn session_dim_shape() {
    let dim = session_dim("sk-dim", "sess-dim");
    assert_eq!(dim, "session\x1fsk-dim\x1fsess-dim");
    assert_ne!(session_dim("sk-dim", "other"), dim);
}

// ---------- teams_test.go ----------

fn ms(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn trunc_ms(t: DateTime<Utc>) -> DateTime<Utc> {
    Utc.timestamp_millis_opt(t.timestamp_millis()).unwrap()
}

// go: internal/budget/teams_test.go::TestResolveTeamWindowInsideAnchoredWindow
#[test]
fn resolve_team_window_inside_anchored_window() {
    let now = Utc::now();
    let reset = now + Cd::hours(12);
    let w = resolve_team_window("1d", &ms(reset), now).expect("known duration and valid reset");
    assert_eq!(
        w.reset_at,
        Some(trunc_ms(reset)),
        "reset must stay anchored"
    );
    let start = DateTime::parse_from_rfc3339(&w.since)
        .unwrap()
        .with_timezone(&Utc);
    assert_eq!(
        w.reset_at.unwrap() - start,
        Cd::hours(24),
        "window must be exactly the duration"
    );
}

// go: internal/budget/teams_test.go::TestResolveTeamWindowRollsWholeWindows
#[test]
fn resolve_team_window_rolls_whole_windows() {
    let now = Utc::now();
    let reset = now - Cd::hours(30);
    let w = resolve_team_window("1d", &ms(reset), now).unwrap();
    let want = trunc_ms(reset + Cd::hours(48));
    assert_eq!(
        w.reset_at,
        Some(want),
        "reset must advance by whole windows"
    );
    let start = DateTime::parse_from_rfc3339(&w.since)
        .unwrap()
        .with_timezone(&Utc);
    assert_eq!(start, want - Cd::hours(24));
}

// go: internal/budget/teams_test.go::TestResolveTeamWindowFutureResetDoesNotRoll
#[test]
fn resolve_team_window_future_reset_does_not_roll() {
    let now = Utc::now();
    let future = now + Cd::hours(72);
    let w = resolve_team_window("7d", &ms(future), now).unwrap();
    assert_eq!(
        w.reset_at,
        Some(trunc_ms(future)),
        "future reset must not move"
    );
}

// go: internal/budget/teams_test.go::TestResolveTeamWindowRejectsUnknownInputs
#[test]
fn resolve_team_window_rejects_unknown_inputs() {
    assert!(resolve_team_window("2d", "2026-01-01T00:00:00.000Z", Utc::now()).is_none());
    assert!(resolve_team_window("1d", "not-a-time", Utc::now()).is_none());
}

// go: internal/budget/teams_test.go::TestUSDToMicros
#[test]
fn usd_to_micros_cases() {
    for (usd, want) in [
        (0.0, 0),
        (-5.0, 0),
        (1.0, 1_000_000),
        (0.0000004, 0),
        (0.0000005, 1),
        (25.999999, 25_999_999),
    ] {
        assert_eq!(usd_to_micros(usd), want, "{usd}");
    }
    assert_eq!(usd_to_micros(1e19), i64::MAX, "absurd cap must saturate");
    assert_eq!(usd_to_micros(f64::NAN), 0);
}

struct TeamStub {
    spend: Spend,
    err: Option<String>,
    got: Mutex<(String, String)>,
}

impl TeamReader for TeamStub {
    fn spend_for_team_since(&self, _: &str, since: &str, until: &str) -> Result<Spend, String> {
        *self.got.lock() = (since.to_owned(), until.to_owned());
        self.err.clone().map_or(Ok(self.spend), Err)
    }
}

// go: internal/budget/teams_test.go::TestAssessTeam
#[test]
fn assess_team_cases() {
    let limits = TeamLimits {
        limit_micros: 10_000_000,
    };
    let w = Window {
        since: "2026-06-15T00:00:00.000Z".into(),
        until: "2026-06-16T00:00:00.000Z".into(),
        reset_at: Some(t(2026, 6, 16, 0, 0, 0)),
    };
    let stub = |micros, err: Option<&str>| TeamStub {
        spend: Spend { micros, tokens: 0 },
        err: err.map(str::to_owned),
        got: Mutex::default(),
    };

    let r = stub(3_000_000, None);
    let a = assess_team(&r, "t1", limits, &w).unwrap();
    assert!(
        a.status == Status::Ok && !a.exceeded && a.remaining_micros == 7_000_000,
        "{a:?}"
    );
    assert_eq!(
        *r.got.lock(),
        (w.since.clone(), w.until.clone()),
        "reader must see the window bounds"
    );

    let r = stub(12_000_000, None);
    let a = assess_team(&r, "t1", limits, &w).unwrap();
    assert!(
        a.status == Status::Exhausted && a.exceeded && a.remaining_micros == 0,
        "{a:?}"
    );

    let r = stub(0, Some("ledger read failed"));
    assert!(
        assess_team(&r, "t1", limits, &w).is_err(),
        "read failure must be reported"
    );

    let r = stub(0, None);
    let a = assess_team(&r, "t1", TeamLimits::default(), &w).unwrap();
    assert_eq!(a.status, Status::Ok);
    assert_eq!(
        *r.got.lock(),
        (String::new(), String::new()),
        "unarmed must skip the read"
    );
}
