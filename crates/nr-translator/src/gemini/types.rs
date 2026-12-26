//! Typed Gemini wire shapes shared by every Gemini-family lane.
//!
//! Member names are lowerCamelCase, matching the public v1beta API and the
//! Cloud Code/Antigravity envelope. Decoding ignores unknown members, exactly
//! like the Go structs, so re-encoding a request drops fields it does not model.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

fn is_empty_str(s: &str) -> bool {
    s.is_empty()
}

fn is_null(v: &Value) -> bool {
    v.is_null()
}

/// Remote or uploaded file referenced by URI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileData {
    pub file_uri: String,
    pub mime_type: String,
}

/// Inline base64 payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InlineData {
    pub mime_type: String,
    pub data: String,
}

/// A tool invocation emitted by the model (or replayed from history).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FunctionCall {
    pub name: String,
    #[serde(default)]
    pub args: Map<String, Value>,
    /// Correlates a call with its response; Gemini rejects a response whose id matches no open call.
    #[serde(default, skip_serializing_if = "is_empty_str")]
    pub id: String,
}

/// Body of a `functionResponse`: only `result` survives a decode.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct FuncResp {
    #[serde(default, skip_serializing_if = "is_null")]
    pub result: Value,
}

/// The answer to a [`FunctionCall`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FunctionResponse {
    pub name: String,
    #[serde(default, skip_serializing_if = "is_empty_str")]
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response: Option<FuncResp>,
}

/// One part of a content block.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Part {
    #[serde(default, skip_serializing_if = "is_empty_str")]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thought: Option<bool>,
    /// Accepts the snake_case spelling on decode.
    #[serde(
        default,
        alias = "thought_signature",
        skip_serializing_if = "is_empty_str"
    )]
    pub thought_signature: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub function_call: Option<FunctionCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub function_response: Option<FunctionResponse>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_data: Option<InlineData>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_data: Option<FileData>,
}

impl Part {
    /// Plain text part.
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }

    /// True when the part carries no payload at all.
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
            && self.thought.is_none()
            && self.thought_signature.is_empty()
            && self.function_call.is_none()
            && self.function_response.is_none()
            && self.inline_data.is_none()
            && self.file_data.is_none()
    }

    /// True for a thought-flagged part.
    pub fn is_thought(&self) -> bool {
        self.thought == Some(true)
    }
}

/// One message in Gemini's `contents` array.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Content {
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub parts: Vec<Part>,
}

/// A function declaration inside a tool.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FunctionDecl {
    pub name: String,
    #[serde(default, skip_serializing_if = "is_empty_str")]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameters: Option<Value>,
}

/// Gemini tool definition.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tool {
    #[serde(default)]
    pub function_declarations: Vec<FunctionDecl>,
}

/// Full generateContent request body.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeminiRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_instruction: Option<Content>,
    #[serde(default)]
    pub contents: Vec<Content>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<Tool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_config: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation_config: Option<Value>,
    /// Numeric Cloud Code conversation id; only the Antigravity lane sets it.
    #[serde(default, skip_serializing_if = "is_empty_str")]
    pub session_id: String,
    /// Native Antigravity identity labels; only the Antigravity wrapper carries them.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
}

/// Token accounting block of a response or stream chunk.
#[derive(Debug, Clone, Copy, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageMetadata {
    #[serde(default)]
    pub prompt_token_count: u64,
    #[serde(default)]
    pub candidates_token_count: u64,
    #[serde(default)]
    pub cached_content_token_count: u64,
    #[serde(default)]
    pub cached_content_token: u64,
    #[serde(default)]
    pub candidates_token_details: Option<TokenDetails>,
}

/// Per-modality breakdown of candidate tokens.
#[derive(Debug, Clone, Copy, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenDetails {
    #[serde(default)]
    pub reasoning_tokens: u64,
}

impl UsageMetadata {
    /// Cached prompt tokens under either spelling Gemini has used.
    pub fn cached(&self) -> u64 {
        if self.cached_content_token_count != 0 {
            self.cached_content_token_count
        } else {
            self.cached_content_token
        }
    }
}

/// One candidate of a response or stream chunk.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    #[serde(default)]
    pub content: Option<Content>,
    #[serde(default)]
    pub finish_reason: String,
}

/// A generateContent response, or one `streamGenerateContent` chunk.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeminiResponse {
    #[serde(default)]
    pub candidates: Vec<Candidate>,
    #[serde(default)]
    pub usage_metadata: Option<UsageMetadata>,
}
