//! Resolving the process's own IANA zone name. The name ends up in the settings
//! blob that other runtimes read, so it must be a name they can resolve:
//! `Local` is never acceptable.

use chrono_tz::Tz;

/// Resolve a zone name, reporting whether it is usable. Blank names are not.
pub fn load_location(name: &str) -> Option<Tz> {
    if name.trim().is_empty() {
        return None;
    }
    name.parse::<Tz>().ok()
}

/// The process's own zone name, used as the default so the dashboard shows the
/// zone the operator is actually in.
///
/// Order: the `TZ` environment variable (a container image sets it deliberately),
/// then `/etc/localtime`'s symlink on Unix, then the Windows registry. A zone
/// that cannot be read is reported as `UTC` rather than as a name only this
/// process understands.
pub fn local_timezone() -> String {
    timezone_from_env()
        .or_else(timezone_from_localtime_symlink)
        .or_else(timezone_from_registry)
        .unwrap_or_else(|| "UTC".to_owned())
}

/// The `TZ` variable, refused when it names no zone: `Local` and an
/// unresolvable name would fail every later lookup.
pub fn timezone_from_env() -> Option<String> {
    timezone_from_value(&std::env::var("TZ").unwrap_or_default())
}

pub fn timezone_from_value(raw: &str) -> Option<String> {
    let tz = raw.trim();
    if tz.is_empty() {
        return None;
    }
    // "UTC" is the one name every zone database agrees on.
    if tz == "UTC" {
        return Some("UTC".to_owned());
    }
    if tz.eq_ignore_ascii_case("local") {
        return None;
    }
    load_location(tz).map(|_| tz.to_owned())
}

fn timezone_from_localtime_symlink() -> Option<String> {
    let target = std::fs::read_link("/etc/localtime").ok()?;
    timezone_from_localtime_path(&target.to_string_lossy())
}

/// The zone name in a `/etc/localtime` symlink target such as
/// `/usr/share/zoneinfo/Asia/Ho_Chi_Minh`. A target that names no zone is refused.
pub fn timezone_from_localtime_path(target: &str) -> Option<String> {
    const MARKER: &str = "zoneinfo/";
    let idx = target.rfind(MARKER)?;
    let name = target[idx + MARKER.len()..].replace('\\', "/");
    if name.is_empty() {
        return None;
    }
    load_location(&name).map(|_| name)
}

/// The Windows registry's zone, translated from a Windows name to an IANA one.
/// Always `None` off Windows.
pub fn timezone_from_registry() -> Option<String> {
    if !cfg!(windows) {
        return None;
    }
    let name = windows_time_zone_key_name()?;
    if load_location(&name).is_some() {
        return Some(name);
    }
    iana_zone_for_windows_zone(&name)
}

#[cfg(windows)]
fn windows_time_zone_key_name() -> Option<String> {
    let out = std::process::Command::new("reg")
        .args([
            "query",
            r"HKLM\SYSTEM\CurrentControlSet\Control\TimeZoneInformation",
            "/v",
            "TimeZoneKeyName",
        ])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().find(|l| l.contains("TimeZoneKeyName"))?;
    let (_, value) = line.split_once("REG_SZ")?;
    let name = value.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

#[cfg(not(windows))]
fn windows_time_zone_key_name() -> Option<String> {
    None
}

/// A Windows zone name's IANA equivalent via CLDR's world-default entries, or
/// `None` when CLDR does not know the name or the zone cannot be loaded (the
/// caller then falls back to `UTC`: a wrong zone would silently shift every slot).
pub fn iana_zone_for_windows_zone(name: &str) -> Option<String> {
    let (_, zone) = super::windowszones::WINDOWS_ZONE_IANA
        .iter()
        .find(|(k, _)| *k == name)?;
    load_location(zone).map(|_| (*zone).to_owned())
}
