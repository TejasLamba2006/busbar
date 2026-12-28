use busbar_core::{Error, Result};
use serde_json::{Value, json};

/// X-Goog-Api-Client header value sent by Gemini CLI.
pub const GEMINI_CLI_API_CLIENT: &str = "google-genai-sdk/1.41.0 gl-node/v22.19.0";

/// Exact Gemini CLI user agent.
pub fn gemini_cli_user_agent(model: &str) -> String {
    format!(
        "GeminiCLI/0.34.0/{} (win32; x64; terminal)",
        gemini_cli_model(model)
    )
}

/// Strips provider prefix and gateway effort suffix from CLI model name.
pub fn gemini_cli_model(model: &str) -> String {
    let mut model = model.split_once('/').map_or(model, |(_, bare)| bare);
    for suffix in ["-thinking", "-agentic"] {
        model = model.strip_suffix(suffix).unwrap_or(model);
    }
    if let Some(i) = model.find('(').filter(|i| *i > 0) {
        model = &model[..i];
    }
    model.to_owned()
}

/// Wraps generateContent JSON in Cloud Code Assist CLI envelope; existing envelopes pass through.
pub fn wrap_for_gemini_cli(body: &[u8], project_id: &str, model: &str) -> Result<Vec<u8>> {
    if body.is_empty() {
        return Err(Error::bad_request("wrap for gemini-cli: empty body"));
    }
    let value: Value = serde_json::from_slice(body)
        .map_err(|e| Error::bad_request(format!("wrap for gemini-cli: parse body: {e}")))?;
    if value.get("request").is_some_and(|r| !r.is_null())
        && value
            .get("model")
            .and_then(Value::as_str)
            .is_some_and(|m| !m.is_empty())
    {
        return Ok(body.to_vec());
    }
    serde_json::to_vec(
        &json!({"project":project_id,"model":gemini_cli_model(model),"request":value}),
    )
    .map_err(Error::from)
}
