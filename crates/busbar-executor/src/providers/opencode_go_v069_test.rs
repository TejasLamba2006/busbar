use super::opencode_session;

// go: internal/proxy/executor/opencode_go_v069_test.go::TestDeriveOpencodeSession
#[test]
fn go_derive_opencode_session_preserves_and_falls_back() {
    assert_eq!(
        opencode_session("ses_f52b0d414ffeObbCKcHUQYZR2I", "conn1"),
        "ses_f52b0d414ffeObbCKcHUQYZR2I"
    );
    assert_eq!(
        opencode_session("my-conversation-id", "conn1"),
        "my-conversation-id"
    );
    assert_eq!(opencode_session("", "my-conn-id"), "my-conn-id");
}
