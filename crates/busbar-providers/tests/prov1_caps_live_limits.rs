use busbar_providers::{caps, live_limits};
use std::collections::BTreeMap;
use std::sync::Mutex;

static LIVE_LIMITS_LOCK: Mutex<()> = Mutex::new(());

struct ResetLiveLimits;

impl Drop for ResetLiveLimits {
    fn drop(&mut self) {
        live_limits::clear_live_provider_token_limits();
        caps::set_model_caps_overrides(BTreeMap::new());
    }
}

// go: internal/providers/caps_live_limits_test.go::TestRegisterLiveProviderTokenLimits
#[test]
fn register_live_provider_token_limits() {
    let _guard = LIVE_LIMITS_LOCK.lock().unwrap();
    let _reset = ResetLiveLimits;
    live_limits::clear_live_provider_token_limits();
    live_limits::register_live_provider_token_limits(
        "nous",
        BTreeMap::from([
            ("qwen/qwen9-future".into(), (1_000_000, 32_768)),
            ("vendor/camel".into(), (262_144, 32_000)),
        ]),
    );
    assert_eq!(
        live_limits::lookup_live_provider_token_limits("nous", "qwen/qwen9-future", "qwen9-future"),
        Some((1_000_000, 32_768))
    );
    live_limits::register_live_provider_token_limits(
        "nous",
        BTreeMap::from([("vendor/camel".into(), (512_000, 64_000))]),
    );
    assert_eq!(
        live_limits::lookup_live_provider_token_limits("nous", "qwen/qwen9-future", "qwen9-future"),
        None
    );
    assert_eq!(
        live_limits::lookup_live_provider_token_limits("nous", "vendor/camel", "camel"),
        Some((512_000, 64_000))
    );
    live_limits::register_live_provider_token_limits("nous", BTreeMap::new());
    assert_eq!(
        live_limits::lookup_live_provider_token_limits("nous", "vendor/camel", "camel"),
        None
    );
    assert_eq!(
        live_limits::lookup_live_provider_token_limits(
            "deepseek",
            "deepseek-chat",
            "deepseek-chat"
        ),
        None
    );
}

// go: internal/providers/caps_live_limits_test.go::TestLiveProviderLimitsDoNotDestroyStaticDeclarations
#[test]
fn live_provider_limits_do_not_destroy_static_declarations() {
    let _guard = LIVE_LIMITS_LOCK.lock().unwrap();
    let _reset = ResetLiveLimits;
    live_limits::clear_live_provider_token_limits();
    let before = caps::get_capabilities_detail_for_model("codebuddy-intl", "deepseek-v4-pro");
    live_limits::register_live_provider_token_limits(
        "codebuddy-intl",
        BTreeMap::from([("some-new-model".into(), (700_000, 32_768))]),
    );
    let after = caps::get_capabilities_detail_for_model("codebuddy-intl", "deepseek-v4-pro");
    assert_eq!(
        (after.context_window, after.max_output),
        (before.context_window, before.max_output)
    );
}

// go: internal/providers/caps_live_limits_test.go::TestLiveProviderLimitsLoseToTheOperatorsPin
#[test]
fn live_provider_limits_lose_to_operators_pin() {
    let _guard = LIVE_LIMITS_LOCK.lock().unwrap();
    let _reset = ResetLiveLimits;
    live_limits::clear_live_provider_token_limits();
    live_limits::register_live_provider_token_limits(
        "nous",
        BTreeMap::from([("qwen/qwen9-future".into(), (1_000_000, 32_768))]),
    );
    let limits =
        live_limits::lookup_live_provider_token_limits("nous", "qwen/qwen9-future", "qwen9-future")
            .unwrap();
    assert_eq!(limits.0, 1_000_000);
    let mut overrides = BTreeMap::new();
    overrides.insert(
        ("nous".into(), "qwen/qwen9-future".into()),
        busbar_providers::r#override::ModelCapsOverride {
            context_window: Some(200_000),
            ..Default::default()
        },
    );
    caps::set_model_caps_overrides(overrides);
    let detail = caps::get_capabilities_detail_for_model("nous", "qwen/qwen9-future");
    assert_eq!(detail.context_window, 200_000);
    caps::set_model_caps_overrides(BTreeMap::new());
    live_limits::clear_live_provider_token_limits();
}
