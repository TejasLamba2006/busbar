use crate::executors::stream_recovery_enabled;

// go: internal/resilience/stream_recovery_test.go::TestUpdateStreamRecoverySettingsEnvWins
#[test]
fn update_stream_recovery_settings_env_wins() {
    for (database, env, expected) in [
        (true, Some("0"), false),
        (true, Some("off"), false),
        (false, Some("1"), true),
        (false, None, false),
        (true, None, true),
    ] {
        assert_eq!(stream_recovery_enabled(database, env), expected);
    }
}
