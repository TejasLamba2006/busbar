use busbar_translator::thinking::{Intent, gemini_config};
use serde_json::json;

#[test]
fn test_gemini_config() {
    let gemini3 = ["minimal", "low", "medium", "high"].map(str::to_owned);
    let gemini4 = ["low", "medium", "high"].map(str::to_owned);

    let (config, floor) = gemini_config(
        Some(&Intent::Level("high".into())),
        "gemini-level",
        None,
        &gemini3,
    );
    assert_eq!(
        config.unwrap(),
        json!({"thinkingLevel":"high","includeThoughts":true})
    );
    assert_eq!(floor, 65535);

    let (config, _) = gemini_config(Some(&Intent::None), "gemini-level", None, &gemini3);
    assert_eq!(
        config.unwrap(),
        json!({"thinkingLevel":"minimal","includeThoughts":false})
    );
    let (config, _) = gemini_config(Some(&Intent::None), "gemini-level", None, &gemini4);
    assert_eq!(config.unwrap()["thinkingLevel"], "low");
    let (config, _) = gemini_config(
        Some(&Intent::Level("minimal".into())),
        "gemini-level",
        None,
        &gemini4,
    );
    assert_eq!(config.unwrap()["thinkingLevel"], "low");

    let (config, floor) = gemini_config(
        Some(&Intent::Level("high".into())),
        "gemini-budget",
        None,
        &gemini3,
    );
    assert_eq!(
        config.unwrap(),
        json!({"thinkingBudget":24576,"includeThoughts":true})
    );
    assert_eq!(floor, 32768);
    let (config, floor) = gemini_config(Some(&Intent::Auto), "gemini-budget", None, &gemini3);
    assert_eq!(
        config.unwrap(),
        json!({"thinkingBudget":-1,"includeThoughts":true})
    );
    assert_eq!(floor, 32768);
    let (config, floor) = gemini_config(Some(&Intent::None), "gemini-budget", None, &gemini3);
    assert_eq!(
        config.unwrap(),
        json!({"thinkingBudget":0,"includeThoughts":false})
    );
    assert_eq!(floor, 0);
    assert_eq!(
        gemini_config(None, "gemini-level", None, &gemini3),
        (None, 0)
    );
    assert_eq!(
        gemini_config(Some(&Intent::Auto), "openai", None, &gemini3),
        (None, 0)
    );
}
