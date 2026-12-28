use busbar_translator::gemini::cli::{
    GEMINI_CLI_API_CLIENT, gemini_cli_model, gemini_cli_user_agent, wrap_for_gemini_cli,
};
use serde_json::Value;

#[test]
fn test_wrap_for_gemini_cli_nests_the_payload() {
    let body = br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}],"generationConfig":{"maxOutputTokens":64}}"#;
    let wrapped = wrap_for_gemini_cli(body, "proj-123", "gemini-cli/gemini-4-argon").unwrap();
    let envelope: Value = serde_json::from_slice(&wrapped).unwrap();
    assert_eq!(envelope["project"], "proj-123");
    assert_eq!(envelope["model"], "gemini-4-argon");
    assert_eq!(envelope["request"]["contents"][0]["parts"][0]["text"], "hi");
    assert_eq!(
        envelope["request"]["generationConfig"]["maxOutputTokens"],
        64
    );
    for banned in ["userId", "requestType", "requestId", "userAgent"] {
        assert!(envelope.get(banned).is_none(), "envelope carries {banned}");
    }
}

#[test]
fn test_wrap_for_gemini_cli_is_idempotent() {
    let envelope = br#"{"project":"p","model":"m","request":{"contents":[]}}"#;
    let wrapped = wrap_for_gemini_cli(envelope, "other", "other-model").unwrap();
    assert_eq!(wrapped, envelope);
}

#[test]
fn test_wrap_for_gemini_cli_rejects_an_empty_body() {
    assert!(wrap_for_gemini_cli(b"", "p", "m").is_err());
}

#[test]
fn test_gemini_cli_model_and_user_agent_agree() {
    for (input, expected) in [
        ("gemini-cli/gemini-4-argon", "gemini-4-argon"),
        ("gc/gemini-4-argon", "gemini-4-argon"),
        ("gemini-4-argon-thinking", "gemini-4-argon"),
        (
            "gemini-cli/gemini-3.1-pro-preview",
            "gemini-3.1-pro-preview",
        ),
        ("gemini-cli/gemini-4-argon(high)", "gemini-4-argon"),
    ] {
        assert_eq!(gemini_cli_model(input), expected);
        let user_agent = gemini_cli_user_agent(input);
        assert!(
            user_agent.contains(expected),
            "{user_agent} lacks {expected}"
        );
        assert!(user_agent.starts_with("GeminiCLI/0.34.0/"));
    }
    assert_eq!(
        GEMINI_CLI_API_CLIENT,
        "google-genai-sdk/1.41.0 gl-node/v22.19.0"
    );
}
