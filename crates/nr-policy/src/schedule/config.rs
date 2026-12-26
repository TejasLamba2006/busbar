//! Auto-ping settings persistence: the shape upstream reads and writes from its
//! settings route.
//!
//! One provider's settings key holds two independent maps:
//! `{"connections": {"<conn>": true}, "schedules": {"<conn>": {...}}}`.
//! They are independent on purpose: switching a connection off must not delete
//! its schedule, and saving a schedule must not switch the connection back on. A
//! write therefore merges into the stored value, so a client that only knows one
//! half cannot wipe the other.

use super::timezone::local_timezone;
use super::{PingSchedule, PingScheduleInput, normalize_ping_schedule};
use serde_json::{Map, Number, Value, json};
use std::collections::BTreeMap;

/// Providers carrying an auto-ping configuration. `commandcode-goat` publishes a
/// rolling 5h window in the same shape claude and codex do.
pub const PROVIDERS: &[&str] = &["claude", "codex", "commandcode-goat"];

/// The settings row key one provider's configuration lives under
/// (`claudeAutoPing`, `codexAutoPing`: the existing dashboard contract).
pub fn settings_key(provider: &str) -> String {
    format!("{provider}AutoPing")
}

/// Parsed form of one provider's auto-ping settings.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Config {
    pub connections: BTreeMap<String, bool>,
    pub schedules: BTreeMap<String, PingSchedule>,
}

fn schedule_input(entry: &Map<String, Value>) -> PingScheduleInput {
    PingScheduleInput {
        enabled: entry.get("enabled").and_then(Value::as_bool),
        anchor: entry
            .get("anchor")
            .and_then(Value::as_str)
            .map(str::to_owned),
        timezone: entry
            .get("timezone")
            .and_then(Value::as_str)
            .map(str::to_owned),
        window_hours: entry.get("windowHours").cloned(),
        slots_per_day: entry.get("slotsPerDay").cloned(),
    }
}

fn normalize(entry: &Map<String, Value>) -> Option<PingSchedule> {
    normalize_ping_schedule(Some(&schedule_input(entry)), &local_timezone())
}

/// Read a stored value, tolerating any shape: the blob is hand-editable through
/// the backup import, so a wrong type drops the entry rather than failing the read.
///
/// Both the canonical nested shape and the older flat one (a bare
/// `{connectionId: boolean}` map) are accepted; the flat form is only ever the
/// connections half.
pub fn parse_config(value: &Value) -> Config {
    let mut out = Config::default();
    let Some(obj) = value.as_object() else {
        return out;
    };
    let conns = match obj.get("connections") {
        Some(Value::Object(c)) => Some(c),
        // Flat form: every entry is a connection switch. An explicit
        // `connections: null` is told apart from an absent key.
        None if !obj.contains_key("schedules") => Some(obj),
        _ => None,
    };
    for (id, raw) in conns.into_iter().flatten() {
        if let Some(on) = raw.as_bool().filter(|_| !id.is_empty()) {
            out.connections.insert(id.clone(), on);
        }
    }
    if let Some(Value::Object(schedules)) = obj.get("schedules") {
        for (id, raw) in schedules {
            let Some(entry) = raw.as_object().filter(|_| !id.is_empty()) else {
                continue;
            };
            if let Some(parsed) = normalize(entry) {
                out.schedules.insert(id.clone(), parsed);
            }
        }
    }
    out
}

/// Apply a write payload on top of the stored value and return the canonical
/// value to persist. Only the halves present in the payload change; the other is
/// carried over untouched, and every schedule passes through normalization so an
/// out-of-range window or an unknown timezone is repaired here rather than
/// reaching the tick loop.
pub fn merge_config(stored: &Value, payload: &Value) -> Result<Value, String> {
    let obj = payload
        .as_object()
        .ok_or_else(|| "connections and schedules must be objects".to_owned())?;
    let mut merged = parse_config(stored);
    let flat = !obj.contains_key("connections") && !obj.contains_key("schedules");
    if flat {
        apply_connections(&mut merged, obj)?;
        return Ok(to_value(&merged));
    }
    if let Some(raw) = obj.get("connections") {
        let conns = raw
            .as_object()
            .ok_or_else(|| "connections must be an object of {connectionId: boolean}".to_owned())?;
        apply_connections(&mut merged, conns)?;
    }
    // A client that spreads the flat map over the nested one leaves its switches
    // beside the two named halves; reading them keeps the write from silently
    // dropping the toggle the operator made.
    let stray: Map<String, Value> = obj
        .iter()
        .filter(|(k, v)| *k != "connections" && *k != "schedules" && v.is_boolean())
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if !stray.is_empty() {
        apply_connections(&mut merged, &stray)?;
    }
    if let Some(raw) = obj.get("schedules") {
        let schedules = raw
            .as_object()
            .ok_or_else(|| "schedules must be an object of {connectionId: schedule}".to_owned())?;
        for (id, value) in schedules {
            let entry = value
                .as_object()
                .ok_or_else(|| format!("schedules[{id:?}] must be an object"))?;
            if id.is_empty() {
                continue;
            }
            if !entry
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                // A disabled entry removes the schedule: keeping the old numbers
                // would resurrect one the operator stopped.
                merged.schedules.remove(id);
                continue;
            }
            let parsed = normalize(entry)
                .ok_or_else(|| format!("schedules[{id:?}] is not a usable schedule"))?;
            merged.schedules.insert(id.clone(), parsed);
        }
    }
    Ok(to_value(&merged))
}

/// A wrong value type is refused rather than dropped: a client that sent `"true"`
/// as a string meant to switch an account on, and reading it as off would
/// silently undo the operator's action.
fn apply_connections(merged: &mut Config, conns: &Map<String, Value>) -> Result<(), String> {
    for (id, value) in conns {
        let on = value
            .as_bool()
            .ok_or_else(|| format!("connections[{id:?}] must be a boolean"))?;
        if !id.is_empty() {
            merged.connections.insert(id.clone(), on);
        }
    }
    Ok(())
}

/// A whole number renders without a fraction, the way Go's encoder writes a float.
fn number(f: f64) -> Value {
    if f.is_finite() && f.fract() == 0.0 && f.abs() < 1e15 {
        Value::Number(Number::from(f as i64))
    } else {
        Number::from_f64(f).map_or(Value::Null, Value::Number)
    }
}

fn to_value(c: &Config) -> Value {
    let connections: Map<String, Value> = c
        .connections
        .iter()
        .map(|(k, v)| (k.clone(), Value::Bool(*v)))
        .collect();
    let schedules: Map<String, Value> = c
        .schedules
        .iter()
        .map(|(k, s)| {
            (
                k.clone(),
                json!({
                    "enabled": true,
                    "anchor": s.anchor,
                    "timezone": s.timezone,
                    "windowHours": number(s.window_hours),
                    "slotsPerDay": s.slots_per_day,
                }),
            )
        })
        .collect();
    json!({"connections": connections, "schedules": schedules})
}
