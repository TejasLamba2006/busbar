use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const PROTOCOL_VERSION: &str = "2024-11-05";
pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const INTERNAL_ERROR: i64 = -32603;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub jsonrpc: String,
    #[serde(default)]
    pub id: Option<Value>,
    pub method: String,
    #[serde(default)]
    pub params: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    pub jsonrpc: String,
    pub id: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextContent {
    #[serde(rename = "type")]
    pub kind: String,
    pub text: String,
}

pub fn success(id: Option<Value>, result: Value) -> Response {
    Response {
        jsonrpc: "2.0".into(),
        id,
        result: Some(result),
        error: None,
    }
}

pub fn error(id: Option<Value>, code: i64, message: impl Into<String>) -> Response {
    Response {
        jsonrpc: "2.0".into(),
        id,
        result: None,
        error: Some(RpcError {
            code,
            message: message.into(),
        }),
    }
}

pub fn parse_error() -> Response {
    error(None, PARSE_ERROR, "Parse error")
}

pub fn validate_request(request: &Request) -> Result<(), Response> {
    if request.jsonrpc != "2.0" {
        return Err(error(
            request.id.clone(),
            INVALID_REQUEST,
            "Invalid Request",
        ));
    }
    Ok(())
}

pub fn notification(request: &Request) -> bool {
    request.id.is_none()
}

pub fn text_result(value: &Value) -> Value {
    json!({"content":[{"type":"text","text":value.to_string()}]})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shapes_success_error_parse_and_notification_envelopes() {
        assert_eq!(
            success(Some(json!(7)), json!({"ok":true})).result,
            Some(json!({"ok":true}))
        );
        assert_eq!(
            error(None, INVALID_PARAMS, "bad args").error.unwrap().code,
            INVALID_PARAMS
        );
        assert_eq!(parse_error().error.unwrap().message, "Parse error");
        let request = Request {
            jsonrpc: "2.0".into(),
            id: None,
            method: "notifications/initialized".into(),
            params: None,
        };
        assert!(notification(&request));
        assert!(validate_request(&request).is_ok());
        let invalid = Request {
            jsonrpc: "1.0".into(),
            ..request
        };
        assert_eq!(
            validate_request(&invalid).unwrap_err().error.unwrap().code,
            INVALID_REQUEST
        );
    }

    #[test]
    fn shapes_tools_text_content_and_rejects_invalid_json() {
        let payload = json!({"compressed":true,"tokens_saved":5});
        let result = text_result(&payload);
        assert_eq!(result["content"][0]["type"], "text");
        assert_eq!(
            serde_json::from_str::<Value>(result["content"][0]["text"].as_str().unwrap()).unwrap(),
            payload
        );
        assert!(serde_json::from_str::<Request>("{").is_err());
    }
}
