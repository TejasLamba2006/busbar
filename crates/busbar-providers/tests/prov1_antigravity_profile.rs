use busbar_providers::antigravity_profile::{
    self, ANTIGRAVITY_CLI_USER_AGENT,
    AntigravityClientProfile::{self, Cli, Ide},
};
use serde_json::json;

// go: internal/providers/antigravity_profile_test.go::TestNormalizeAntigravityClientProfile
#[test]
fn normalize_antigravity_client_profile() {
    for (name, input, want) in [
        ("ide", json!("ide"), Ide),
        ("cli", json!("cli"), Cli),
        ("uppercase cli", json!("CLI"), Cli),
        ("whitespace", json!("  cli  "), Cli),
        ("legacy harness", json!("harness"), Cli),
        ("legacy sdk", json!("sdk"), Cli),
        ("empty", json!(""), Ide),
        ("unknown", json!("something-else"), Ide),
        ("nil", serde_json::Value::Null, Ide),
        ("non-string", json!(42), Ide),
    ] {
        assert_eq!(
            antigravity_profile::normalize_antigravity_client_profile(&input),
            want,
            "{name}"
        );
    }
}

// go: internal/providers/antigravity_profile_test.go::TestIsAntigravityClientProfile
#[test]
fn is_antigravity_client_profile() {
    for value in ["ide", "cli", "harness", "sdk", "IDE", "CLI"] {
        assert!(
            antigravity_profile::is_antigravity_client_profile(&json!(value)),
            "{value}"
        );
    }
    for value in [
        json!(""),
        json!("unknown"),
        serde_json::Value::Null,
        json!(42),
        json!(" id "),
    ] {
        assert!(
            !antigravity_profile::is_antigravity_client_profile(&value),
            "{value}"
        );
    }
}

// go: internal/providers/antigravity_profile_test.go::TestAntigravityUserAgentFor
#[test]
fn antigravity_user_agent_for() {
    let ide = antigravity_profile::antigravity_user_agent_for(Ide);
    let cli = antigravity_profile::antigravity_user_agent_for(Cli);
    assert_eq!(ide, "antigravity/2.33.0");
    assert_eq!(cli, ANTIGRAVITY_CLI_USER_AGENT);
    assert_ne!(ide, cli);
    let bogus = antigravity_profile::normalize_antigravity_client_profile(&serde_json::json!("bogus"));
    assert_eq!(antigravity_profile::antigravity_user_agent_for(bogus), ide);
}

// go: internal/providers/antigravity_profile_test.go::TestAntigravityClientProfileString
#[test]
fn antigravity_client_profile_string() {
    assert_eq!(AntigravityClientProfile::Cli.to_string(), "cli");
    assert_eq!(AntigravityClientProfile::Ide.to_string(), "ide");
}
