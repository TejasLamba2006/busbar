use busbar_db::settings::parse_settings;

#[test]
fn test_parse_settings_per_model_rate_limit() {
    let settings = parse_settings(r#"{"perModelRateLimit":{"enabled":true,"limit":30,"windowMs":60000,"overrides":{"openai-compatible-a":{"limit":10},"openai-compatible-a/gpt-4o-mini":{"limit":2,"windowMs":5000}}}}"#).expect("settings parse");
    let config = settings
        .per_model_rate_limit
        .expect("per-model rate limit block");
    assert_eq!(config.enabled, Some(true));
    assert_eq!((config.limit, config.window_ms), (30, 60000));
    let provider = config
        .overrides
        .get("openai-compatible-a")
        .expect("provider override");
    assert_eq!(provider.limit, 10);
    let model = config
        .overrides
        .get("openai-compatible-a/gpt-4o-mini")
        .expect("model override");
    assert_eq!((model.limit, model.window_ms), (2, 5000));
}

#[test]
fn test_parse_settings_without_per_model_rate_limit() {
    let settings = parse_settings("{}").expect("settings parse");
    assert!(settings.per_model_rate_limit.is_none());
}
