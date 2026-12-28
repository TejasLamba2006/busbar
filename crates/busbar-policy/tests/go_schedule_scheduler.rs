use chrono::{DateTime, TimeZone, Utc};
use busbar_policy::schedule::scheduler::{BoxFuture, FIRED_TTL, failure_stamp};
use busbar_policy::schedule::timezone::{
    iana_zone_for_windows_zone, load_location, timezone_from_env, timezone_from_localtime_path,
    timezone_from_registry, timezone_from_value,
};
use busbar_policy::schedule::{
    CLAUDE_PING_MODEL, CODEX_INSTRUCTIONS, CODEX_PING_MODEL, COMMANDCODE_GOAT_PING_MODEL, Config,
    PING_TEXT, PROVIDERS, PingSchedule, PingScheduleInput, Pinger, ReactiveDeps, ReactiveState,
    Scheduler, build_ping_body, codex_ping_body, local_timezone, max_slots_per_day, merge_config,
    normalize_ping_schedule, parse_config, ping_model, reactive_cooldown_end, reactive_exhausted,
    should_reactive_ping, timezone_or,
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, mo, d, h, mi, s).unwrap()
}

fn sched(anchor: &str, slots: usize) -> PingSchedule {
    PingSchedule {
        enabled: true,
        anchor: anchor.into(),
        timezone: "UTC".into(),
        window_hours: 5.0,
        slots_per_day: slots,
    }
}

/// Shared manual clock.
#[derive(Clone)]
struct Clock(Arc<Mutex<DateTime<Utc>>>);

impl Clock {
    fn new(t: DateTime<Utc>) -> Self {
        Self(Arc::new(Mutex::new(t)))
    }
    fn now(&self) -> DateTime<Utc> {
        *self.0.lock()
    }
    fn advance(&self, d: chrono::Duration) {
        let mut g = self.0.lock();
        *g += d;
    }
}

/// Pinger that records `provider:conn` and fails per `errs`.
#[derive(Default)]
struct FakePinger {
    calls: Mutex<Vec<String>>,
    errs: Mutex<HashMap<String, String>>,
}

impl Pinger for FakePinger {
    fn ping<'a>(&'a self, provider: &'a str, conn: &'a str) -> BoxFuture<'a, Result<(), String>> {
        let key = format!("{provider}:{conn}");
        self.calls.lock().push(key.clone());
        let res = self.errs.lock().get(&key).cloned().map_or(Ok(()), Err);
        Box::pin(async move { res })
    }
}

fn fixed_config(
    provider: &'static str,
    schedules: Vec<(&str, PingSchedule)>,
) -> busbar_policy::schedule::ConfigSource {
    let schedules: Vec<(String, PingSchedule)> = schedules
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
    Arc::new(move |p| {
        let mut cfg = Config::default();
        if p == provider {
            cfg.schedules = schedules.iter().cloned().collect();
        }
        cfg
    })
}

fn scheduler(
    source: busbar_policy::schedule::ConfigSource,
    pinger: &Arc<FakePinger>,
    now: DateTime<Utc>,
) -> Scheduler {
    let mut s = Scheduler::new(Some(source), Some(pinger.clone()));
    let clock = Clock::new(now);
    s.now = Arc::new(move || clock.now());
    s
}

// go: internal/schedule/scheduler_test.go::TestSchedulerFiresOncePerSlot
#[tokio::test]
async fn scheduler_fires_once_per_slot() {
    let p = Arc::new(FakePinger::default());
    let s = scheduler(
        fixed_config("claude", vec![("conn-1", sched("09:30", 3))]),
        &p,
        at(2026, 10, 21, 9, 31, 0),
    );
    s.tick().await;
    s.tick().await;
    assert_eq!(*p.calls.lock(), ["claude:conn-1"]);
}

// go: internal/schedule/scheduler_test.go::TestSchedulerSkipsOutsideGrace
#[tokio::test]
async fn scheduler_skips_outside_grace() {
    let p = Arc::new(FakePinger::default());
    let s = scheduler(
        fixed_config("claude", vec![("conn-1", sched("09:30", 3))]),
        &p,
        at(2026, 10, 21, 12, 0, 0),
    );
    s.tick().await;
    assert!(p.calls.lock().is_empty(), "09:30 is past the grace window");
}

// go: internal/schedule/scheduler_test.go::TestSchedulerReportsPingErrors
#[tokio::test]
async fn scheduler_reports_ping_errors() {
    let p = Arc::new(FakePinger::default());
    p.errs
        .lock()
        .insert("claude:conn-1".into(), "upstream refused".into());
    let s = scheduler(
        fixed_config("claude", vec![("conn-1", sched("09:30", 3))]),
        &p,
        at(2026, 10, 21, 9, 31, 0),
    );
    assert_eq!(s.tick().await.len(), 1);
    assert!(s.tick().await.is_empty(), "the slot already fired");
    assert_eq!(p.calls.lock().len(), 1);
}

// go: internal/schedule/scheduler_test.go::TestSchedulerReadsSchedulePerTick
#[tokio::test]
async fn scheduler_reads_schedule_per_tick() {
    let current: Arc<Mutex<HashMap<String, PingSchedule>>> = Arc::default();
    let c = current.clone();
    let source: busbar_policy::schedule::ConfigSource = Arc::new(move |provider| {
        let mut cfg = Config::default();
        if provider == "claude" {
            cfg.schedules = c.lock().clone().into_iter().collect();
        }
        cfg
    });
    let p = Arc::new(FakePinger::default());
    let s = scheduler(source, &p, at(2026, 10, 21, 9, 31, 0));
    s.tick().await;
    assert!(p.calls.lock().is_empty(), "no schedule configured");
    current.lock().insert("conn-1".into(), sched("09:30", 3));
    s.tick().await;
    assert_eq!(
        p.calls.lock().len(),
        1,
        "a schedule added between ticks fires without a restart"
    );
}

// go: internal/schedule/scheduler_test.go::TestSchedulerNilSafety
#[tokio::test]
async fn scheduler_without_source_or_ping_does_nothing() {
    // The Go nil receiver has no Rust analogue; the unused-feature scheduler is
    // one with neither a source nor a ping.
    assert!(Scheduler::new(None, None).tick().await.is_empty());
    let p = Arc::new(FakePinger::default());
    assert!(
        Scheduler::new(None, Some(p.clone()))
            .tick()
            .await
            .is_empty()
    );
    assert!(p.calls.lock().is_empty());
}

// go: internal/schedule/scheduler_purge_test.go::TestSchedulerPurgesExpiredSlotsOnEveryTick
#[tokio::test]
async fn scheduler_purges_expired_slots_on_every_tick() {
    let p = Arc::new(FakePinger::default());
    let now = at(2026, 10, 21, 9, 31, 0);
    let s = scheduler(
        fixed_config("claude", vec![("conn-1", sched("09:30", 3))]),
        &p,
        now,
    );
    // A long-running gateway holds keys well past the TTL.
    for i in 0..50 {
        s.mark_fired(
            &format!("old-{i}"),
            now - chrono::Duration::from_std(FIRED_TTL * 3).unwrap(),
        );
    }
    assert_eq!(s.fired_len(), 50);
    s.tick().await;
    assert_eq!(s.fired_len(), 1, "only the slot claimed this tick survives");
}

// ---------- nonfinite_test.go ----------

fn normalized(window: Value, slots: Value) -> PingSchedule {
    normalize_ping_schedule(
        Some(&PingScheduleInput {
            enabled: Some(true),
            anchor: Some("09:30".into()),
            timezone: Some("UTC".into()),
            window_hours: Some(window),
            slots_per_day: Some(slots),
        }),
        "UTC",
    )
    .expect("normalize returned none")
}

// go: internal/schedule/nonfinite_test.go::TestNormalizeRejectsNonFiniteNumbers
#[test]
fn normalize_rejects_non_finite_numbers() {
    // A numeric NaN cannot exist in JSON; it reaches the schedule as null.
    for (name, window, slots, want_window, want_slots) in [
        ("NaN window", json!("NaN"), json!(3), 5.0, 3),
        ("NaN slots", json!(5.0), json!("NaN"), 5.0, 3),
        ("Inf window", json!("Inf"), json!(3), 5.0, 3),
        ("Inf slots", json!(5.0), json!("Inf"), 5.0, 3),
        ("-Inf slots", json!(5.0), json!("-Inf"), 5.0, 3),
        ("numeric NaN window", json!(f64::NAN), json!(3), 5.0, 3),
    ] {
        let s = normalized(window, slots);
        assert_eq!(s.window_hours, want_window, "{name}");
        assert_eq!(s.slots_per_day, want_slots, "{name}");
        assert_eq!(s.slot_labels().len(), want_slots, "{name}");
        assert_eq!(s.slots(Utc::now()).len(), 3 * want_slots, "{name}");
    }
}

// go: internal/schedule/nonfinite_test.go::TestSlotBuildersSurviveNegativeCount
#[test]
fn slot_builders_survive_a_zero_count() {
    // Go's int can be negative; a usize slot count bottoms out at zero, which
    // takes the same clamp to the minimum of one slot.
    let s = sched("09:30", 0);
    let now = at(2026, 10, 21, 9, 31, 0);
    assert_eq!(s.slot_labels().len(), 1);
    assert_eq!(s.slots(now).len(), 3, "one slot per day over three days");
}

// go: internal/schedule/nonfinite_test.go::TestSchedulerTickSurvivesUnusableSchedule
#[tokio::test]
async fn scheduler_tick_survives_unusable_schedule() {
    let p = Arc::new(FakePinger::default());
    let s = scheduler(
        fixed_config("claude", vec![("conn-1", sched("09:30", 0))]),
        &p,
        at(2026, 10, 21, 9, 31, 0),
    );
    s.tick().await; // must not panic
}

// ---------- autoping_body_test.go ----------

// go: internal/schedule/autoping_body_test.go::TestCodexPingBodyCarriesTheCheapReasoningFields
#[test]
fn codex_ping_body_carries_the_cheap_reasoning_fields() {
    let req: Value = serde_json::from_slice(&codex_ping_body(CODEX_PING_MODEL)).unwrap();
    assert_eq!(req["instructions"], CODEX_INSTRUCTIONS);
    assert_eq!(
        req["reasoning"]["effort"], "none",
        "the ping would run at default effort"
    );
    assert_eq!(req["stream"], true);
    assert_eq!(req["model"], CODEX_PING_MODEL);
    assert_eq!(req["messages"].as_array().unwrap().len(), 1);
    assert_eq!(req["messages"][0]["content"], PING_TEXT);
}

// go: internal/schedule/autoping_body_test.go::TestClaudePingBodyStaysPlain
#[test]
fn claude_ping_body_stays_plain() {
    let raw: Value = serde_json::from_slice(&build_ping_body("claude", CLAUDE_PING_MODEL)).unwrap();
    for field in ["instructions", "reasoning"] {
        assert!(raw.get(field).is_none(), "Claude ping carries {field}");
    }
}

// go: internal/schedule/autoping_body_test.go::TestCommandCodeGoatIsPingable
#[test]
fn command_code_goat_is_pingable() {
    assert!(PROVIDERS.contains(&"commandcode-goat"), "{PROVIDERS:?}");
    assert_eq!(ping_model("commandcode-goat"), COMMANDCODE_GOAT_PING_MODEL);
    let raw: Value = serde_json::from_slice(&build_ping_body(
        "commandcode-goat",
        COMMANDCODE_GOAT_PING_MODEL,
    ))
    .unwrap();
    assert_eq!(raw["model"], COMMANDCODE_GOAT_PING_MODEL);
    for field in ["instructions", "reasoning"] {
        assert!(raw.get(field).is_none(), "{field} is Codex-only");
    }
}

// ---------- autopingconfig_test.go / roundtrip ----------

fn seed() -> Value {
    json!({"enabled": true, "anchor": "09:30", "timezone": "UTC", "windowHours": 5.0, "slotsPerDay": 3.0})
}

// go: internal/schedule/autopingconfig_test.go::TestMergeConfigKeepsHalvesIndependent
#[test]
fn merge_config_keeps_halves_independent() {
    let stored = json!({"connections": {"conn-a": true}, "schedules": {"conn-a": seed()}});
    let merged = merge_config(&stored, &json!({"connections": {"conn-a": false}})).unwrap();
    let cfg = parse_config(&merged);
    assert!(!cfg.connections["conn-a"]);
    let s = cfg
        .schedules
        .get("conn-a")
        .expect("schedule deleted by a connections-only write");
    assert_eq!((s.anchor.as_str(), s.slots_per_day), ("09:30", 3));

    let merged = merge_config(
        &merged,
        &json!({"schedules": {"conn-b": {"enabled": true, "anchor": "10:00", "timezone": "UTC", "windowHours": 6.0, "slotsPerDay": 2.0}}}),
    )
    .unwrap();
    let cfg = parse_config(&merged);
    assert!(
        !cfg.connections.get("conn-b").copied().unwrap_or(false),
        "saving a schedule switched the connection on"
    );
    assert!(
        !cfg.connections["conn-a"],
        "flipped back on by a schedules-only write"
    );
    assert!(cfg.schedules.contains_key("conn-b"));
}

// go: internal/schedule/autopingconfig_test.go::TestMergeConfigNormalizesAndReplaces
#[test]
fn merge_config_normalizes_and_replaces() {
    let merged = merge_config(
        &Value::Null,
        &json!({"schedules": {"c1": {"enabled": true, "anchor": "9:05", "timezone": "Not/AZone", "windowHours": 0.1, "slotsPerDay": 99.0}}}),
    )
    .unwrap();
    let cfg = parse_config(&merged);
    let s = cfg.schedules.get("c1").expect("schedule c1 was not stored");
    assert_eq!(s.anchor, "09:05");
    assert_eq!(s.window_hours, 0.5, "the clamped minimum");
    assert_eq!(s.slots_per_day, max_slots_per_day(0.5));
    assert_ne!(s.timezone, "Not/AZone");
    merge_config(&merged, &json!({"schedules": {"c1": {"enabled": false}}})).unwrap();
}

// go: internal/schedule/autopingconfig_test.go::TestMergeConfigRejectsBadShapes
#[test]
fn merge_config_rejects_bad_shapes() {
    for (name, payload) in [
        ("payload is not an object", json!([1, 2])),
        (
            "connections is not an object",
            json!({"connections": "yes"}),
        ),
        (
            "connection value is not a bool",
            json!({"connections": {"c1": "true"}}),
        ),
        ("schedules is not an object", json!({"schedules": []})),
        (
            "schedule is not an object",
            json!({"schedules": {"c1": "09:30"}}),
        ),
    ] {
        assert!(merge_config(&Value::Null, &payload).is_err(), "{name}");
    }
}

// go: internal/schedule/autopingconfig_roundtrip_test.go::TestMergeConfigRoundTrip
#[test]
fn merge_config_round_trip() {
    let stored = || json!({"connections": {"conn-1": true}, "schedules": {"conn-1": seed()}});

    // nested payload keeps the stored schedules
    let m = merge_config(&stored(), &json!({"connections": {"conn-2": true}})).unwrap();
    assert_eq!(m["connections"]["conn-2"], true);
    assert!(
        m["schedules"].get("conn-1").is_some(),
        "stored schedule lost"
    );

    // flat payload is read as the connections half
    let m = merge_config(&stored(), &json!({"conn-2": true})).unwrap();
    assert_eq!(m["connections"]["conn-2"], true);
    assert!(m["schedules"].get("conn-1").is_some());

    // output is always the nested shape
    for payload in [
        json!({"conn-1": true}),
        json!({"connections": {"conn-1": true}}),
    ] {
        let m = merge_config(&Value::Null, &payload).unwrap();
        assert!(
            m.get("connections").is_some() && m.get("schedules").is_some(),
            "{m}"
        );
    }

    // a mixed payload reads both halves
    let m = merge_config(
        &Value::Null,
        &json!({"conn-1": true, "schedules": {"conn-2": {"enabled": true, "anchor": "10:00", "timezone": "UTC", "windowHours": 5.0, "slotsPerDay": 3.0}}}),
    )
    .unwrap();
    assert_eq!(m["connections"]["conn-1"], true);
    assert!(m["schedules"].get("conn-2").is_some());

    // a disabled schedule is removed
    let m = merge_config(
        &json!({"connections": {}, "schedules": {"conn-1": seed()}}),
        &json!({"schedules": {"conn-1": {"enabled": false}}}),
    )
    .unwrap();
    assert!(
        m["schedules"].get("conn-1").is_none(),
        "a disabled schedule was kept"
    );

    // a bad connection value is refused
    assert!(merge_config(&Value::Null, &json!({"connections": {"conn-1": "yes"}})).is_err());
}

// go: internal/schedule/autopingconfig_roundtrip_test.go::TestParseConfigAcceptsBothShapes
#[test]
fn parse_config_accepts_both_shapes() {
    let nested =
        parse_config(&json!({"connections": {"conn-1": true}, "schedules": {"conn-1": seed()}}));
    assert!(nested.connections["conn-1"]);
    assert!(nested.schedules.contains_key("conn-1"));
    assert!(
        parse_config(&json!({"conn-1": true})).connections["conn-1"],
        "flat"
    );
    assert!(
        parse_config(&json!({"connections": null}))
            .connections
            .is_empty(),
        "an explicit null connections half is not the flat form"
    );
}

// ---------- timezone tests ----------

// go: internal/schedule/timezone_test.go::TestLocalTimezoneIsAResolvableZoneName
#[test]
fn local_timezone_is_a_resolvable_zone_name() {
    let name = local_timezone();
    assert!(!name.is_empty());
    assert_ne!(name, "Local");
    assert!(load_location(&name).is_some(), "{name}");
}

// The TZ variable is process-global; the cases that need it run in one test so
// they never race each other.
// go: internal/schedule/timezone_test.go::TestTimezoneFromEnvReadsTZ
// go: internal/schedule/timezone_test.go::TestTimezoneFromEnvRejectsUnusableZone
// go: internal/schedule/timezone_test.go::TestTimezoneFromEnvAcceptsUTC
// go: internal/schedule/timezone_test.go::TestTimezoneFromEnvHonoursUnset
// go: internal/schedule/timezone_test.go::TestLocalTimezoneNeverAnswersAnUnusableName
#[test]
fn timezone_from_env_cases() {
    let original = std::env::var("TZ").ok();
    // SAFETY: this is the only test in the binary touching TZ, and it runs the
    // cases sequentially.
    let set = |v: Option<&str>| unsafe {
        match v {
            Some(v) => std::env::set_var("TZ", v),
            None => std::env::remove_var("TZ"),
        }
    };
    set(Some("Asia/Ho_Chi_Minh"));
    assert_eq!(timezone_from_env().as_deref(), Some("Asia/Ho_Chi_Minh"));
    for tz in ["", "  ", "Not/AZone", "Local"] {
        set(Some(tz));
        assert_eq!(timezone_from_env(), None, "TZ={tz:?} must be refused");
    }
    set(Some("UTC"));
    assert_eq!(timezone_from_env().as_deref(), Some("UTC"));
    set(None);
    assert_eq!(timezone_from_env(), None);
    // An unusable TZ must not leak into the answer.
    set(Some("Not/AZone"));
    assert!(load_location(&local_timezone()).is_some());
    set(original.as_deref());
}

// go: internal/schedule/timezone_test.go::TestTimezoneFromLocaltimePath
#[test]
fn timezone_from_localtime_path_cases() {
    for (target, want) in [
        (
            "/usr/share/zoneinfo/Asia/Ho_Chi_Minh",
            Some("Asia/Ho_Chi_Minh"),
        ),
        ("/usr/share/zoneinfo/Europe/Berlin", Some("Europe/Berlin")),
        ("/usr/share/zoneinfo/UTC", Some("UTC")),
        ("/etc/localtime", None),
        ("/usr/share/zoneinfo/", None),
        ("", None),
    ] {
        assert_eq!(
            timezone_from_localtime_path(target).as_deref(),
            want,
            "{target:?}"
        );
    }
    // The value parser shares the "refuse Local" rule with the TZ variable.
    assert_eq!(timezone_from_value("local"), None);
}

// go: internal/schedule/timezone_test.go::TestTimezoneFromRegistryIsWindowsOnly
#[test]
fn timezone_from_registry_is_windows_only() {
    match timezone_from_registry() {
        None => {}
        Some(z) => assert!(load_location(&z).is_some(), "{z}"),
    }
    if !cfg!(windows) {
        assert_eq!(timezone_from_registry(), None);
    }
}

// go: internal/schedule/timezone_test.go::TestTimezoneFromLocaltimeSymlinkIsSafe
#[test]
fn local_timezone_from_symlink_is_resolvable() {
    // The symlink read is private; its outward contract is that the process zone
    // always resolves.
    assert!(load_location(&local_timezone()).is_some());
}

// go: internal/schedule/timezone_local_payload_test.go::TestSchedulePayloadCannotStoreLocalAsATimezone
#[test]
fn schedule_payload_cannot_store_local_as_a_timezone() {
    for spelling in ["Local", "local", "LOCAL"] {
        let s = normalize_ping_schedule(
            Some(&PingScheduleInput {
                enabled: Some(true),
                anchor: Some("09:30".into()),
                timezone: Some(spelling.into()),
                ..PingScheduleInput::default()
            }),
            "UTC",
        );
        let Some(s) = s else { continue };
        assert_ne!(s.timezone, spelling, "stored verbatim");
        assert!(load_location(&s.timezone).is_some(), "{}", s.timezone);
    }
}

// go: internal/schedule/timezone_local_payload_test.go::TestDefaultTimezoneOrRefusesLocal
#[test]
fn default_timezone_or_refuses_local() {
    for spelling in ["Local", "local", "LOCAL"] {
        assert_ne!(
            timezone_or(spelling),
            spelling,
            "Local must fall back to the process zone"
        );
    }
    assert_eq!(timezone_or("UTC"), "UTC");
}

// go: internal/schedule/timezone_test.go::TestTimezoneFromLocaltimePath
// ---------- windowszones_test.go ----------

const WINDOWS_NAMES: &[&str] = &[
    "SE Asia Standard Time",
    "Tokyo Standard Time",
    "Romance Standard Time",
    "W. Europe Standard Time",
    "China Standard Time",
    "Singapore Standard Time",
    "India Standard Time",
    "Korea Standard Time",
    "AUS Eastern Standard Time",
];

// go: internal/schedule/windowszones_test.go::TestIanaZoneForWindowsZoneTranslatesKnownWindowsNames
#[test]
fn iana_zone_for_windows_zone_translates_known_windows_names() {
    let want = [
        "Asia/Bangkok",
        "Asia/Tokyo",
        "Europe/Paris",
        "Europe/Berlin",
        "Asia/Shanghai",
        "Asia/Singapore",
        "Asia/Calcutta",
        "Asia/Seoul",
        "Australia/Sydney",
    ];
    for (name, want) in WINDOWS_NAMES.iter().zip(want) {
        assert_eq!(
            iana_zone_for_windows_zone(name).as_deref(),
            Some(want),
            "{name}"
        );
    }
}

// go: internal/schedule/windowszones_test.go::TestIanaZoneForWindowsZoneRefusesUnknownNames
#[test]
fn iana_zone_for_windows_zone_refuses_unknown_names() {
    for name in ["", "  ", "Not A Windows Zone", "SE Asia Standard Time "] {
        assert_eq!(iana_zone_for_windows_zone(name), None, "{name:?}");
    }
}

// The table is a private const; the contract of every entry is observable
// through the translation, for every Windows zone name CLDR lists.
const ALL_WINDOWS_NAMES: &str = include_str!("../src/schedule/windowszones.rs");

fn table() -> Vec<(String, String)> {
    ALL_WINDOWS_NAMES
        .lines()
        .filter_map(|l| {
            let l = l.trim().strip_prefix("(\"")?;
            let (k, rest) = l.split_once("\", \"")?;
            let (v, _) = rest.split_once("\")")?;
            Some((k.to_owned(), v.to_owned()))
        })
        .collect()
}

// go: internal/schedule/windowszones_test.go::TestWindowsZoneTableEntriesAllResolve
#[test]
fn windows_zone_table_entries_all_resolve() {
    let t = table();
    assert!(t.len() > 100, "table parsed as {} rows", t.len());
    for (win, iana) in t {
        assert!(
            load_location(&iana).is_some(),
            "{win:?} -> {iana:?} cannot be loaded"
        );
    }
}

// go: internal/schedule/windowszones_test.go::TestWindowsZoneTableMapsWindowsNamesToIANANames
#[test]
fn windows_zone_table_maps_windows_names_to_iana_names() {
    for (win, iana) in table() {
        assert!(!win.is_empty());
        assert!(
            !iana.contains(' '),
            "{win:?} -> {iana:?} is not a single zone name"
        );
        assert!(
            !iana.contains("Standard Time"),
            "{win:?} -> {iana:?} is a Windows name"
        );
        // The key side must be a Windows name: one the tz database cannot load.
        // "UTC" is the one name that is both.
        if win != "UTC" {
            assert!(load_location(&win).is_none(), "key {win:?} is an IANA name");
        }
    }
}

// go: internal/schedule/windowszones_test.go::TestIanaZoneForWindowsZoneAnswersResolvableNames
#[test]
fn iana_zone_for_windows_zone_answers_resolvable_names() {
    for (win, _) in table() {
        let got = iana_zone_for_windows_zone(&win)
            .unwrap_or_else(|| panic!("{win:?} has no usable zone"));
        assert!(load_location(&got).is_some(), "{win:?} -> {got:?}");
    }
}

// ---------- autoping_reactive_test.go ----------

#[derive(Clone, Default)]
struct Observation {
    remaining: f64,
    reset_at: &'static str,
    cached_reset: &'static str,
    blocking_dead: bool,
}

fn obs(remaining: f64, reset_at: &'static str, cached: &'static str) -> Observation {
    Observation {
        remaining,
        reset_at,
        cached_reset: cached,
        blocking_dead: false,
    }
}

struct FakeReactive {
    clock: Clock,
    observations: Arc<Mutex<HashMap<String, Observation>>>,
    probes: Arc<Mutex<Vec<(String, String)>>>,
}

impl ReactiveDeps for FakeReactive {
    fn reactive_tick<'a>(
        &'a self,
        provider: &'a str,
        conn_id: &'a str,
        cfg: &'a Config,
        mut last: ReactiveState,
        ping: &'a dyn Pinger,
    ) -> busbar_policy::schedule::scheduler::BoxFuture<'a, (ReactiveState, bool, Option<String>)> {
        Box::pin(async move {
            let now = self.clock.now();
            if !cfg.connections.get(conn_id).copied().unwrap_or(false) {
                return (last, false, None);
            }
            if DateTime::parse_from_rfc3339(&last.failed_at).is_ok_and(|f| now < f) {
                return (last, false, None);
            }
            let key = format!("{provider}:{conn_id}");
            let mut o = self
                .observations
                .lock()
                .get(&key)
                .cloned()
                .unwrap_or_default();
            if reactive_exhausted(o.remaining) || o.blocking_dead {
                return (last, false, None);
            }
            let cached = o.cached_reset;
            o.cached_reset = o.reset_at;
            self.observations.lock().insert(key, o.clone());
            let (should, reset_at) = should_reactive_ping(provider, &last, cached, o.reset_at, now);
            if !should {
                return (last, false, None);
            }
            self.probes
                .lock()
                .push((provider.to_owned(), conn_id.to_owned()));
            if let Err(e) = ping.ping(provider, conn_id).await {
                last.failed_at = reactive_cooldown_end(now, Duration::ZERO)
                    .to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
                return (last, false, Some(e));
            }
            last.last_ping_at = now.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
            last.last_reset_at = reset_at;
            last.failed_at.clear();
            (last, true, None)
        })
    }

    fn prune_reactive_observations(&self, _keep: &HashSet<String>) {}
}

struct Fixture {
    clock: Clock,
    sched: Scheduler,
    pinger: Arc<FakePinger>,
    observations: Arc<Mutex<HashMap<String, Observation>>>,
    probes: Arc<Mutex<Vec<(String, String)>>>,
}

fn fixture(
    initial: Vec<(&str, Observation)>,
    source: busbar_policy::schedule::ConfigSource,
) -> Fixture {
    let clock = Clock::new(at(2026, 1, 1, 12, 0, 0));
    let observations: Arc<Mutex<HashMap<String, Observation>>> = Arc::new(Mutex::new(
        initial
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect(),
    ));
    let probes: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let pinger = Arc::new(FakePinger::default());
    let mut sched = Scheduler::new(Some(source), Some(pinger.clone()));
    let c = clock.clone();
    sched.now = Arc::new(move || c.now());
    sched.reactive = Some(Arc::new(FakeReactive {
        clock: clock.clone(),
        observations: observations.clone(),
        probes: probes.clone(),
    }));
    Fixture {
        clock,
        sched,
        pinger,
        observations,
        probes,
    }
}

impl Fixture {
    fn probes(&self) -> Vec<String> {
        self.probes
            .lock()
            .iter()
            .map(|(p, c)| format!("{p}:{c}"))
            .collect()
    }
    fn set(&self, key: &str, o: Observation) {
        self.observations.lock().insert(key.to_owned(), o);
    }
}

fn only(provider: &'static str, conn: &'static str) -> busbar_policy::schedule::ConfigSource {
    Arc::new(move |p| {
        let mut cfg = Config::default();
        if p == provider {
            cfg.connections.insert(conn.to_owned(), true);
        }
        cfg
    })
}

// go: internal/schedule/autoping_reactive_test.go::TestReactiveNoOpWhenOff
#[tokio::test]
async fn reactive_noop_when_off() {
    let f = fixture(
        vec![("codex:codex-1", obs(100.0, "2026-01-01T17:00:00Z", ""))],
        Arc::new(|_| Config::default()),
    );
    assert!(f.sched.tick().await.is_empty());
    assert!(f.probes().is_empty());
}

// go: internal/schedule/autoping_reactive_test.go::TestReactiveCodexDriftThresholdAndMinInterval
#[tokio::test]
async fn reactive_codex_drift_threshold_and_min_interval() {
    let f = fixture(
        vec![("codex:codex-1", obs(100.0, "2026-01-01T12:00:00Z", ""))],
        only("codex", "codex-1"),
    );
    // First observation: cache only, no ping.
    assert!(f.sched.tick().await.is_empty());
    assert!(f.probes().is_empty());
    // Same deadline one minute later: dedupe.
    f.clock.advance(chrono::Duration::minutes(1));
    f.sched.tick().await;
    assert!(f.probes().is_empty());
    // Deadline slides 5h: a new window opened, ping.
    f.set(
        "codex:codex-1",
        obs(100.0, "2026-01-01T17:00:00Z", "2026-01-01T12:00:00Z"),
    );
    f.sched.tick().await;
    assert_eq!(f.probes(), ["codex:codex-1"]);
    // Same new window one minute later: the 10m minimum interval blocks.
    f.clock.advance(chrono::Duration::minutes(1));
    f.sched.tick().await;
    assert_eq!(f.probes().len(), 1);
    // 10m after, deadline slides again: ping.
    f.clock.advance(chrono::Duration::minutes(10));
    f.set(
        "codex:codex-1",
        obs(100.0, "2026-01-01T22:00:00Z", "2026-01-01T17:00:00Z"),
    );
    f.sched.tick().await;
    assert_eq!(f.probes().len(), 2);
}

// go: internal/schedule/autoping_reactive_test.go::TestReactiveCodexDriftBoundary
#[tokio::test]
async fn reactive_codex_drift_boundary() {
    let f = fixture(
        vec![("codex:codex-1", obs(100.0, "2026-01-01T17:00:00Z", ""))],
        only("codex", "codex-1"),
    );
    f.sched.tick().await;
    assert!(f.probes().is_empty());
    // 11m later, slide by 29s: below the threshold.
    f.clock.advance(chrono::Duration::minutes(11));
    f.set(
        "codex:codex-1",
        obs(100.0, "2026-01-01T17:00:29Z", "2026-01-01T17:00:00Z"),
    );
    f.sched.tick().await;
    assert!(f.probes().is_empty());
    // 17:00:29 -> 17:01:00 is a 31s slide: over the threshold.
    f.set(
        "codex:codex-1",
        obs(100.0, "2026-01-01T17:01:00Z", "2026-01-01T17:00:29Z"),
    );
    f.sched.tick().await;
    assert_eq!(f.probes(), ["codex:codex-1"]);
}

// go: internal/schedule/autoping_reactive_test.go::TestReactiveCodexExhaustionBlocks
#[tokio::test]
async fn reactive_codex_exhaustion_blocks() {
    let f = fixture(
        vec![("codex:codex-1", obs(100.0, "2026-01-01T12:00:00Z", ""))],
        only("codex", "codex-1"),
    );
    f.sched.tick().await;
    assert!(f.probes().is_empty());
    f.clock.advance(chrono::Duration::minutes(11));
    f.set(
        "codex:codex-1",
        obs(0.0, "2026-01-01T17:00:00Z", "2026-01-01T12:00:00Z"),
    );
    f.sched.tick().await;
    assert!(f.probes().is_empty(), "session exhausted");
    f.set(
        "codex:codex-1",
        Observation {
            blocking_dead: true,
            ..obs(100.0, "2026-01-01T22:00:00Z", "2026-01-01T17:00:00Z")
        },
    );
    f.sched.tick().await;
    assert!(f.probes().is_empty(), "weekly window spent");
}

// go: internal/schedule/autoping_reactive_test.go::TestReactiveClaudeLeadCatchupDedupe
#[tokio::test]
async fn reactive_claude_lead_catchup_dedupe() {
    let f = fixture(vec![], only("claude", "claude-1"));
    // First observation 3s before reset: inside the lead, ping once.
    f.clock.advance(chrono::Duration::seconds(-3));
    f.set("claude:claude-1", obs(100.0, "2026-01-01T12:00:00Z", ""));
    f.sched.tick().await;
    assert_eq!(f.probes(), ["claude:claude-1"]);
    for _ in 0..2 {
        f.clock.advance(chrono::Duration::minutes(1));
        f.sched.tick().await;
        assert_eq!(f.probes().len(), 1, "same window must dedupe");
    }
    // Next window: ping again.
    f.clock.advance(chrono::Duration::hours(5));
    f.set(
        "claude:claude-1",
        obs(100.0, "2026-01-01T17:00:00Z", "2026-01-01T12:00:00Z"),
    );
    f.sched.tick().await;
    assert_eq!(f.probes().len(), 2);
}

// go: internal/schedule/autoping_reactive_test.go::TestReactiveClaudeLateTickCatchesUpCachedDeadline
#[tokio::test]
async fn reactive_claude_late_tick_catches_up_cached_deadline() {
    let f = fixture(
        vec![("claude:claude-1", obs(100.0, "2026-01-01T13:00:00Z", ""))],
        only("claude", "claude-1"),
    );
    f.sched.tick().await;
    assert!(f.probes().is_empty(), "window A is an hour out");
    // Tick lands 1h late: the provider already reports window B. A came due
    // unpinged, so it is caught up.
    f.clock.advance(chrono::Duration::hours(1));
    f.set(
        "claude:claude-1",
        obs(100.0, "2026-01-01T17:00:00Z", "2026-01-01T13:00:00Z"),
    );
    f.sched.tick().await;
    assert_eq!(f.probes().len(), 1);
    // Window B is hours away and was not marked pinged: no second ping.
    f.clock.advance(chrono::Duration::minutes(1));
    f.sched.tick().await;
    assert_eq!(f.probes().len(), 1);
}

// go: internal/schedule/autoping_reactive_test.go::TestReactiveFailureCooldownApplies
#[tokio::test]
async fn reactive_failure_cooldown_applies() {
    let f = fixture(
        vec![("claude:claude-1", obs(100.0, "2026-01-01T12:00:00Z", ""))],
        only("claude", "claude-1"),
    );
    f.pinger
        .errs
        .lock()
        .insert("claude:claude-1".into(), "deadline exceeded".into());
    // First observation, inside the lead: pings and fails, starting the cooldown.
    f.clock.advance(chrono::Duration::seconds(-3));
    f.sched.tick().await;
    assert_eq!(f.probes().len(), 1);
    f.set(
        "claude:claude-1",
        obs(100.0, "2026-01-01T12:00:00Z", "2026-01-01T12:00:00Z"),
    );
    f.sched.tick().await;
    // 14m after the failure: still cooling down.
    f.clock.advance(chrono::Duration::minutes(14));
    f.set(
        "claude:claude-1",
        obs(100.0, "2026-01-01T17:00:00Z", "2026-01-01T12:00:00Z"),
    );
    f.sched.tick().await;
    let during = f.probes().len();
    // 16m after the failure: cooldown over, ping fires.
    f.clock.advance(chrono::Duration::minutes(2));
    f.pinger.errs.lock().clear();
    assert!(f.sched.tick().await.is_empty());
    assert_eq!(
        f.probes().len(),
        during + 1,
        "the ping fires once the cooldown ends"
    );
    // And the stamp helper the fake relies on is the house 15m cooldown.
    let now = at(2026, 1, 1, 12, 0, 0);
    assert_eq!(
        DateTime::parse_from_rfc3339(&failure_stamp(now)).unwrap(),
        now + chrono::Duration::minutes(15)
    );
}

// go: internal/schedule/autoping_reactive_test.go::TestReactiveScheduledModeStillFires
#[tokio::test]
async fn reactive_scheduled_mode_still_fires() {
    let p = Arc::new(FakePinger::default());
    let source: busbar_policy::schedule::ConfigSource = Arc::new(|provider| {
        let mut cfg = Config::default();
        if provider == "claude" {
            let mut schedule = sched("11:30", 3);
            schedule.timezone = "UTC".into();
            cfg.schedules.insert("claude-1".into(), schedule);
        }
        cfg
    });
    let s = scheduler(source, &p, at(2026, 1, 1, 12, 0, 0));
    s.tick().await;
    assert_eq!(*p.calls.lock(), ["claude:claude-1"]);
    s.tick().await;
    assert_eq!(p.calls.lock().len(), 1, "the slot already fired");
}

// go: internal/schedule/autoping_reactive_test.go::TestReactiveProviderIsolationAndOAuthOnly
#[tokio::test]
async fn reactive_provider_isolation_and_oauth_only() {
    let source: busbar_policy::schedule::ConfigSource = Arc::new(|provider| {
        let mut cfg = Config::default();
        if provider == "codex" {
            cfg.connections.insert("codex-1".into(), true);
        } else {
            cfg.connections.insert("claude-key".into(), true);
            cfg.connections.insert("claude-oauth".into(), true);
        }
        cfg
    });
    let f = fixture(
        vec![
            ("codex:codex-1", obs(100.0, "2026-01-01T12:00:00Z", "")),
            (
                "claude:claude-oauth",
                obs(100.0, "2026-01-01T12:00:00Z", ""),
            ),
        ],
        source,
    );
    // First tick: Claude is inside the lead and pings; Codex only seeds its
    // cache. The key-based Claude connection is filtered by the production
    // adapter, simulated here by the fake not observing it.
    f.sched.tick().await;
    assert_eq!(f.probes(), ["claude:claude-oauth"]);
    f.set(
        "codex:codex-1",
        obs(100.0, "2026-01-01T17:00:00Z", "2026-01-01T12:00:00Z"),
    );
    f.sched.tick().await;
    assert_eq!(f.probes(), ["claude:claude-oauth", "codex:codex-1"]);
}

// go: internal/schedule/autoping_reactive_test.go::TestReactivePrunesDisabledConnections
#[tokio::test]
async fn reactive_prunes_disabled_connections() {
    let enabled = Arc::new(Mutex::new(true));
    let e = enabled.clone();
    let source: busbar_policy::schedule::ConfigSource = Arc::new(move |p| {
        let mut cfg = Config::default();
        if p == "codex" && *e.lock() {
            cfg.connections.insert("codex-1".into(), true);
        }
        cfg
    });
    let f = fixture(
        vec![("codex:codex-1", obs(100.0, "2026-01-01T12:00:00Z", ""))],
        source,
    );
    f.sched.tick().await;
    f.set(
        "codex:codex-1",
        obs(100.0, "2026-01-01T17:00:00Z", "2026-01-01T12:00:00Z"),
    );
    f.sched.tick().await;
    assert_eq!(f.probes(), ["codex:codex-1"]);
    assert!(
        f.sched.has_reactive_state("codex:codex-1"),
        "the ping writes the marker"
    );
    *enabled.lock() = false;
    f.sched.tick().await;
    assert!(
        !f.sched.has_reactive_state("codex:codex-1"),
        "marker for a disabled connection survived prune"
    );
}
