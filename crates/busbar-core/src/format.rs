use serde::{Deserialize, Serialize};

/// Wire format the calling client speaks. Wire strings match 9router-go
/// (`translator.ClientFormat`) because they surface in logs and settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ClientFormat {
    /// OpenAI Chat Completions (`/v1/chat/completions`), the default.
    #[default]
    #[serde(rename = "openai")]
    Chat,
    /// OpenAI Responses API (`/v1/responses`).
    #[serde(rename = "openai-responses")]
    Responses,
    /// Anthropic Messages (`/v1/messages`).
    #[serde(rename = "claude")]
    Claude,
}

impl ClientFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            ClientFormat::Chat => "openai",
            ClientFormat::Responses => "openai-responses",
            ClientFormat::Claude => "claude",
        }
    }
}
