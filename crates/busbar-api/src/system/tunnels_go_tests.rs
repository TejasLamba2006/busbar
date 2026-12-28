use super::extract_login_url;

// go: internal/tunnel/tunnel_test.go::TestTailscaleAuthKeyShape
#[test]
fn go_tailscale_auth_key_shape() {
    assert_eq!(
        extract_login_url("Log in at https://login.tailscale.com/a/123."),
        Some("https://login.tailscale.com/a/123".into())
    );
    assert_eq!(extract_login_url("no login required"), None);
}
