use std::fmt::{self, Display, Formatter};

pub const ANTIGRAVITY_CLI_VERSION: &str = "1.5.9";
pub const ANTIGRAVITY_IDE_VERSION: &str = "2.33.0";
pub const ANTIGRAVITY_CLI_USER_AGENT: &str = "antigravity/cli/1.5.9 (aidev_client; os_type=windows; arch=amd64; cl=1021519450; auth_method=consumer)";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AntigravityClientProfile {
    Ide,
    Cli,
}

impl AntigravityClientProfile {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ide => "ide",
            Self::Cli => "cli",
        }
    }
}

impl Display for AntigravityClientProfile {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

pub fn normalize_antigravity_client_profile(value: &serde_json::Value) -> AntigravityClientProfile {
    match value
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "cli" | "harness" | "sdk" => AntigravityClientProfile::Cli,
        _ => AntigravityClientProfile::Ide,
    }
}

pub fn is_antigravity_client_profile(value: &serde_json::Value) -> bool {
    matches!(
        value
            .as_str()
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("ide" | "cli" | "harness" | "sdk")
    )
}

pub fn antigravity_user_agent_for(profile: AntigravityClientProfile) -> &'static str {
    match profile {
        AntigravityClientProfile::Ide => "antigravity/2.33.0",
        AntigravityClientProfile::Cli => ANTIGRAVITY_CLI_USER_AGENT,
    }
}

