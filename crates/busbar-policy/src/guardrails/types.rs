use serde::{Deserialize, Serialize};

/// What a detector decided to do with the content it matched.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    #[default]
    Allow,
    LogOnly,
    Warn,
    Mask,
    Block,
}

impl Action {
    fn rank(self) -> u8 {
        match self {
            Self::Allow => 0,
            Self::LogOnly => 1,
            Self::Warn => 2,
            Self::Mask => 3,
            Self::Block => 4,
        }
    }

    /// Wire spelling (`log_only`, `block`, ...).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::LogOnly => "log_only",
            Self::Warn => "warn",
            Self::Mask => "mask",
            Self::Block => "block",
        }
    }

    /// Parse a stored policy action. Go's `NewEngine` turns an empty action into
    /// `log_only`; a spelling it does not know ranks as allow there and never
    /// blocks, so it parses to [`Action::Allow`] here.
    pub fn from_policy(raw: &str) -> Self {
        match raw {
            "" | "log_only" => Self::LogOnly,
            "warn" => Self::Warn,
            "mask" => Self::Mask,
            "block" => Self::Block,
            _ => Self::Allow,
        }
    }
}

/// Pick the stricter action; ties keep `a`.
pub fn strictest_action(a: Action, b: Action) -> Action {
    if a.rank() >= b.rank() { a } else { b }
}

/// Content entering the gateway versus content leaving toward the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Inbound,
    Outbound,
}

/// Finding severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Low,
    Medium,
    High,
}

/// How widely a policy applies; the resolver lets the most specific win.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    Global,
    Provider,
    Model,
    Chain,
    Apikey,
}

/// One detector match; offsets are UTF-8 byte offsets into the scanned text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub detector: String,
    pub entity: String,
    pub start: usize,
    pub end: usize,
    pub severity: Severity,
    /// Replacement used when the winning action is mask; never the matched value.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub redacted: String,
}

/// Outcome of scanning one piece of content.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    #[serde(default)]
    pub detector: String,
    pub action: Action,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<Finding>,
    /// Rewritten content, set only when the winning action is mask and
    /// something was redacted.
    #[serde(skip)]
    pub mutated: Option<String>,
    /// Original values replaced, in order: the restore set for the response tap.
    #[serde(skip)]
    pub masked: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
}

impl Decision {
    pub fn allow() -> Self {
        Self::default()
    }

    pub fn blocked(&self) -> bool {
        self.action == Action::Block
    }

    pub fn was_mutated(&self) -> bool {
        self.mutated.is_some()
    }
}

/// User-supplied additional detector regex.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CustomPattern {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub regex: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub replacement: String,
}

/// What a request is headed for, used to pick the most specific policy.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct Target {
    pub provider: String,
    pub model: String,
    pub api_key_id: String,
}

/// Audit sink: must be non-blocking.
pub type Audit = std::sync::Arc<dyn Fn(&Decision, &Target) + Send + Sync>;

/// Global kill-switch both taps consult. `None` means on: a configured policy
/// must not be ignored because a setting was never written.
pub type Switch = std::sync::Arc<dyn Fn() -> bool + Send + Sync>;

/// Whether the taps should act; a missing switch is on.
pub fn switch_enabled(sw: Option<&Switch>) -> bool {
    sw.is_none_or(|f| f())
}

/// Values the inbound tap masked for this request; the response tap leaves them
/// unmasked because a reply echoing one back is a restoration, not a leak.
pub type MaskAllow = std::collections::HashSet<String>;
