use async_trait::async_trait;
use bytes::Bytes;
use busbar_core::Result;
use serde_json::{Value, json};

use crate::{ExecRequest, ExecResponse, Executor, OpenAiExecutor};

pub struct DeepseekExecutor;

#[async_trait]
impl Executor for DeepseekExecutor {
    async fn execute(&self, mut req: ExecRequest) -> Result<ExecResponse> {
        downgrade_json_schema(&mut req.body);
        normalize_thinking_tool_choice(&mut req.body);
        let mut response = OpenAiExecutor.execute(req.clone()).await?;
        if matches!(response.status, 400 | 422)
            && let crate::ExecBody::Buffered(detail) = &response.body
        {
            let mut retry_body = Bytes::from(serde_json::to_vec(&req.body)?);
            if downgrade_rejected_tool_choice(&mut retry_body, response.status, detail) {
                req.body = serde_json::from_slice(&retry_body)?;
                response = OpenAiExecutor.execute(req).await?;
            }
        }
        Ok(response)
    }
}

pub(crate) fn downgrade_json_schema(body: &mut Value) {
    let Some(format) = body.pointer_mut("/response_format") else {
        return;
    };
    if format.get("type").and_then(Value::as_str) == Some("json_schema") {
        *format = json!({"type":"json_object"});
    }
}


pub(crate) fn normalize_thinking_tool_choice(body: &mut Value) {
    let Some(object) = body.as_object_mut() else {
        return;
    };
    let Some(choice) = object.get("tool_choice") else {
        return;
    };
    if choice.is_null()
        || matches!(choice.as_str(), Some("auto" | "none"))
        || !object.contains_key("tools")
    {
        return;
    }
    let disabled = object
        .get("thinking")
        .and_then(|value| value.get("type"))
        .and_then(Value::as_str)
        == Some("disabled")
        || object.get("reasoning_effort").and_then(Value::as_str) == Some("none");
    if !disabled {
        object.insert("tool_choice".into(), json!("auto"));
    }
}

pub(crate) fn downgrade_rejected_tool_choice(body: &mut Bytes, status: u16, detail: &[u8]) -> bool {
    let markers: &[&[u8]] = &[
        b"unsupported_tool_choice",
        b"Supports only tool_choice",
        b"supports only tool_choice",
        b"This model supports only tool_choice",
    ];
    if !matches!(status, 400 | 422)
        || !markers
            .iter()
            .any(|marker| detail.windows(marker.len()).any(|window| window == *marker))
    {
        return false;
    }
    let Ok(mut value) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    if !downgrade_forced_tool_choice(&mut value) {
        return false;
    }
    let Ok(updated) = serde_json::to_vec(&value) else {
        return false;
    };
    *body = Bytes::from(updated);
    true
}

/// Go `DowngradeForcedToolChoice`: any `tool_choice` other than `auto`/`required`/`none` (a named
/// tool, a hosted `{"type":"web_search"}` pin) becomes `auto`; the tool declarations stay.
/// Returns whether the body changed.
pub fn downgrade_forced_tool_choice(body: &mut Value) -> bool {
    let Some(object) = body.as_object_mut() else {
        return false;
    };
    let Some(choice) = object.get("tool_choice") else {
        return false;
    };
    if choice.is_null() || matches!(choice.as_str(), Some("auto" | "required" | "none")) {
        return false;
    }
    object.insert("tool_choice".into(), json!("auto"));
    true
}

#[cfg(test)]
#[path = "deepseek_go_test.rs"]
mod go_test;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn downgrades_thinking_tools_and_retries_only_identified_rejection() {
        let mut schema = json!({"response_format":{"type":"json_schema","json_schema":{"schema":{"type":"object"}}}});
        downgrade_json_schema(&mut schema);
        assert_eq!(schema["response_format"], json!({"type":"json_object"}));
        let mut body = json!({"tools":[{}],"tool_choice":"required"});
        normalize_thinking_tool_choice(&mut body);
        assert_eq!(body["tool_choice"], "auto");
        let mut body = Bytes::from_static(br#"{"tool_choice":{"type":"function"}}"#);
        assert!(downgrade_rejected_tool_choice(
            &mut body,
            400,
            b"unsupported_tool_choice"
        ));
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap()["tool_choice"],
            "auto"
        );
    }
}
