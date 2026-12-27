//! free-pi protocol constants (Go `internal/providers/freepi.go`). One definition, read by the
//! executor, the OAuth flow, the ads fetcher and the error classifier.

/// The API root: `/auth/*`, `/ads/*`, `/session/reset`, `/client-version`, `/me`.
pub const ORIGIN: &str = "https://api.freepi.ai";

/// The consent revision the server expects at `POST /auth/consent`.
pub const CONSENT_VERSION: &str = "4";

macro_rules! client_version {
    () => {
        "0.6.46"
    };
}

/// Fallback `x-client-version`; must name a version npm actually published.
pub const CLIENT_VERSION: &str = client_version!();

/// How requests that carry no resolved `x-client-version` identify themselves.
pub const USER_AGENT: &str = concat!("free-pi-cli/", client_version!());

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

/// free-pi's own output ceiling (`MAX_OUTPUT_TOKENS`), for every model.
pub const MAX_OUTPUT_TOKENS: u32 = 32_768;

/// free-pi publishes no context limits, so this is free-pi-cli's `contextWindowFor` table.
pub fn context_window(model: &str) -> u32 {
    let base = model.rsplit('/').next().unwrap_or(model).to_ascii_lowercase();
    match base.as_str() {
        "particle" | "deepseek-v4-pro" | "glm-5.3-flash" | "hy4-flash" | "ling-3.1-flash" | "fusion"
        | "gemini-4-hydrogen" | "gemini-4-argon" | "gemini-4-argon-flex" | "claude-opus-5.6"
        | "claude-sonnet-5.6" => 850_000,
        "solar-mini-4" => 445_000,
        "gpt-oss-20b" => 131_072,
        "qwen3.7-flash" => 185_000,
        "gpt-6.2-astra" | "gpt-6.3-astra" => 195_000,
        "savant-1.4" => 3_400_000,
        "deepseek-v4.1-flash-1017-ultrafast" | "deepseek-v4.1-flash-600tps" | "abliterated-large-v2" => {
            200_000
        }
        "qwen4-35b-a3b-fp8-uncensored" => 131_072,
        _ if base.starts_with("deepseek-v4.1-flash") || base.starts_with("deepseek-v4-flash") => 850_000,
        _ => 262_144,
    }
}

/// Hosts an ad impression pixel may be fetched from.
pub const IMPRESSION_HOSTS: [&str; 2] = ["trygravity.ai", "trygravity.com"];
