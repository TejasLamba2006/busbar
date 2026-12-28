use chrono::{SecondsFormat, Utc};

/// RFC 3339 UTC with millisecond precision and `Z` suffix — the format the
/// upstream Node app and 9router-go both store in `createdAt`/`updatedAt`.
pub fn now_rfc3339() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub fn now_unix() -> i64 {
    Utc::now().timestamp()
}
