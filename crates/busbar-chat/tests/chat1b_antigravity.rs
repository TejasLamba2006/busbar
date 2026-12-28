use busbar_chat::lanes::antigravity;

// go: internal/handlers/chat/antigravity_project_test.go::TestAntigravityProject_PlatformEnum
#[test]
fn antigravity_platform_enum_is_exact_for_supported_platforms() {
    for (os, arch, expected) in [
        ("darwin", "arm64", 2),
        ("darwin", "amd64", 1),
        ("linux", "amd64", 3),
        ("linux", "arm64", 4),
        ("windows", "amd64", 5),
        ("windows", "arm64", 0),
        ("freebsd", "amd64", 0),
    ] {
        assert_eq!(
            antigravity::platform_enum(os, arch),
            expected,
            "{os}/{arch}"
        );
    }
}

// go: internal/handlers/chat/antigravity_project_test.go::TestAntigravityProjectUserAgent
#[test]
fn antigravity_project_user_agent_profile_defaults_cli() {
    assert_eq!(
        antigravity::project_user_agent(None),
        "antigravity/cli/1.5.9 (aidev_client; os_type=windows; arch=amd64; cl=1021519450; auth_method=consumer)"
    );
    assert_eq!(
        antigravity::project_user_agent(Some("cli")),
        antigravity::project_user_agent(None)
    );
    assert_eq!(
        antigravity::project_user_agent(Some("ide")),
        "antigravity/2.33.0"
    );
    assert_eq!(
        antigravity::project_user_agent(Some("antigravity")),
        antigravity::project_user_agent(None)
    );
    assert_eq!(
        antigravity::project_user_agent(Some("harness")),
        antigravity::project_user_agent(None)
    );
    assert_eq!(
        antigravity::project_user_agent(Some("unknown")),
        antigravity::project_user_agent(None)
    );
}

