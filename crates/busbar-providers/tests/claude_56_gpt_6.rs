use busbar_providers::caps::get_capabilities_for_model;
use busbar_providers::errors::classify_error_for_provider;
use busbar_providers::models::provider_models_for;

#[test]
fn claude_5_5_refuses_a_forced_tool_choice() {
    for model in ["claude-opus-5-5", "claude-sonnet-5-5", "claude-sonnet-5-5-high"] {
        assert!(!get_capabilities_for_model("claude", model).can_force_tool_choice(), "{model}");
    }
    assert_eq!(get_capabilities_for_model("claude", "claude-sonnet-5-5").thinking_off_type, "between_tools");
}

#[test]
fn a_spent_extra_usage_balance_rotates_claude_accounts_only() {
    let verdict = |provider| {
        classify_error_for_provider(400, "You're out of extra usage. Add more to continue.", 0, provider, None)
    };
    assert!(verdict("claude").should_fallback);
    assert!(!verdict("openai").should_fallback);
}

#[test]
fn claude_5_6_and_gpt_6_are_listed_with_their_limits() {
    for model in ["claude-opus-5-6", "claude-sonnet-5-6"] {
        assert!(provider_models_for("claude").unwrap().iter().any(|id| id == model));
        let caps = get_capabilities_for_model("claude", model);
        assert!(!caps.can_force_tool_choice() && !caps.can_disable_thinking());
        assert_eq!((caps.context_window, caps.max_output), (1_000_000, 128_000));
    }
    for model in ["gpt-6.3-astra", "gpt-6.2-sol", "gpt-6.1-terra", "gpt-6-luna"] {
        assert!(provider_models_for("openai").unwrap().iter().any(|id| id == model));
        assert_eq!(get_capabilities_for_model("openai", model).context_window, 1_050_000, "{model}");
    }
    assert!(provider_models_for("codex").unwrap().iter().any(|id| id == "gpt-6.1-terra"));
}
