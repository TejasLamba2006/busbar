//! The 5-hour and weekly windows Claude states in the headers of every answer, kept per connection.
//! The usage API is rate-limited per account; while it refuses, the quota page shows these.

use std::{collections::HashMap, sync::LazyLock};

use http::HeaderMap;
use parking_lot::Mutex;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Window {
    pub used_percent: f64,
    /// Unix seconds.
    pub resets_at: i64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Windows {
    pub five_hour: Option<Window>,
    pub seven_day: Option<Window>,
}

static SEEN: LazyLock<Mutex<HashMap<String, Windows>>> = LazyLock::new(Mutex::default);

pub fn note(connection: &str, headers: &HeaderMap) {
    let number = |name: &str| headers.get(name)?.to_str().ok()?.trim().parse::<f64>().ok().filter(|n| n.is_finite());
    let window = |used, reset| {
        Some(Window { used_percent: number(used)? * 100.0, resets_at: number(reset)? as i64 })
    };
    let five_hour = window("anthropic-ratelimit-unified-5h-utilization", "anthropic-ratelimit-unified-5h-reset");
    let seven_day = window("anthropic-ratelimit-unified-7d-utilization", "anthropic-ratelimit-unified-7d-reset");
    if five_hour.is_none() && seven_day.is_none() {
        return;
    }
    let mut seen = SEEN.lock();
    let known = seen.entry(connection.to_owned()).or_default();
    known.five_hour = five_hour.or(known.five_hour);
    known.seven_day = seven_day.or(known.seven_day);
}

/// What was last stated for `connection`, without a window that has reset since.
pub fn latest(connection: &str, now: i64) -> Windows {
    let seen = SEEN.lock().get(connection).copied().unwrap_or_default();
    let open = |window: Option<Window>| window.filter(|window| window.resets_at > now);
    Windows { five_hour: open(seen.five_hour), seven_day: open(seen.seven_day) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_come_from_the_headers_and_end_at_their_reset() {
        let mut headers = HeaderMap::new();
        for (name, value) in [
            ("anthropic-ratelimit-unified-5h-utilization", "0.39"),
            ("anthropic-ratelimit-unified-5h-reset", "1000"),
            ("anthropic-ratelimit-unified-7d-utilization", "0.91"),
            ("anthropic-ratelimit-unified-7d-reset", "2000"),
        ] {
            headers.insert(name, value.parse().unwrap());
        }
        note("windows-test", &headers);
        // An answer without the headers keeps what is known.
        note("windows-test", &HeaderMap::new());
        let seen = latest("windows-test", 500);
        assert_eq!(seen.five_hour, Some(Window { used_percent: 39.0, resets_at: 1000 }));
        assert_eq!(seen.seven_day, Some(Window { used_percent: 91.0, resets_at: 2000 }));
        assert_eq!(latest("windows-test", 1500).five_hour, None);
        assert_eq!(latest("windows-unknown", 0), Windows::default());
    }
}
