//! Wire records shared by Claude response and stream translation.

use serde::Deserialize;

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct OpenAiUsageWire {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub prompt_tokens_details: PromptTokenDetails,
    pub completion_tokens_details: CompletionTokenDetails,
    pub cache_creation_input_tokens: u64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct PromptTokenDetails {
    pub cached_tokens: u64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct CompletionTokenDetails {
    pub reasoning_tokens: u64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct ClaudeUsageWire {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_input_tokens: u64,
    pub cache_creation_input_tokens: u64,
    pub cache_creation: Option<ClaudeCacheCreationWire>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct ClaudeCacheCreationWire {
    pub ephemeral_5m_input_tokens: u64,
    pub ephemeral_1h_input_tokens: u64,
}

impl ClaudeUsageWire {
    pub fn cache_creation_tokens(&self) -> u64 {
        self.cache_creation_input_tokens
            .max(self.cache_creation.as_ref().map_or(0, |cache| {
                cache
                    .ephemeral_5m_input_tokens
                    .saturating_add(cache.ephemeral_1h_input_tokens)
            }))
    }
}
