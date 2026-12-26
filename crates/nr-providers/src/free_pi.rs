//! free-pi protocol constants (Go `internal/providers/freepi.go`). One definition, read by the
//! executor, the OAuth flow, the ads fetcher and the error classifier.

/// The API root: `/auth/*`, `/ads/*`, `/session/reset`, `/client-version`, `/me`.
pub const ORIGIN: &str = "https://api.freepi.ai";

/// The consent revision the server expects at `POST /auth/consent`.
pub const CONSENT_VERSION: &str = "4";

/// Fallback `x-client-version`; must name a version npm actually published.
pub const CLIENT_VERSION: &str = "0.6.28";

/// Concurrent sessions one account tolerates.
pub const SESSION_CAP: u32 = 4;

/// The account already holds [`SESSION_CAP`] live sessions.
pub const CODE_CONCURRENT_SESSION: &str = "concurrent_session";
/// The hourly request cap of the account.
pub const CODE_RATE_LIMIT_EXCEEDED: &str = "rate_limit_exceeded";
/// 403 from `POST /auth/token` when no consent is recorded for the login session.
pub const CODE_CONSENT_REQUIRED: &str = "consent_required";
/// 426: the version sent is not a published release.
pub const CODE_UPGRADE_REQUIRED: &str = "upgrade_required";

/// 429 codes meaning the day's free allowance is spent; never retried on the same account.
pub const DAILY_QUOTA_CODES: [&str; 5] = [
    "creditlimitexceeded",
    "insufficient_quota",
    "billing_error",
    "budgetlimiterror",
    "gousagelimiterror",
];

/// Hosts an ad impression pixel may be fetched from.
pub const IMPRESSION_HOSTS: [&str; 2] = ["trygravity.ai", "trygravity.com"];
