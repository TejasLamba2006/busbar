use super::supported;

// go: internal/handlers/oauth/device_opencode_gate_test.go::TestDeviceSupportedOpencodeConsole
#[test]
fn device_supports_opencode_console_providers() {
    assert!(supported("opencode-go"));
    assert!(supported("opencode-zen"));
}
