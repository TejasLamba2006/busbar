use serde::{Deserialize, Serialize};

/// Normalised token accounting for one request, independent of wire format.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub prompt_tokens: u64,
    /// Includes `reasoning_tokens`: every reader of a provider's counts keeps it so.
    pub completion_tokens: u64,
    pub cached_tokens: u64,
    pub cache_creation_tokens: u64,
    pub reasoning_tokens: u64,
}

impl Usage {
    pub fn total(&self) -> u64 {
        self.prompt_tokens + self.completion_tokens
    }
    pub fn is_empty(&self) -> bool {
        *self == Usage::default()
    }

    /// For OpenAI-shaped counts, where completion normally includes reasoning. Some providers
    /// (xAI) count it beside completion; only their own numbers can show that.
    pub fn include_reasoning(&mut self, provider_total: Option<u64>) {
        let reasoning = self.reasoning_tokens;
        // A total that is exactly prompt + completion says reasoning is already inside.
        if reasoning > 0
            && provider_total != Some(self.total())
            && (reasoning > self.completion_tokens
                || provider_total == Some(self.total().saturating_add(reasoning)))
        {
            self.completion_tokens = self.completion_tokens.saturating_add(reasoning);
        }
    }

    /// For Gemini counts, where thoughts sit beside the candidates unless the total says otherwise.
    pub fn add_thoughts(&mut self, thoughts: u64, provider_total: Option<u64>) {
        self.reasoning_tokens = thoughts;
        if provider_total != Some(self.total()) {
            self.completion_tokens = self.completion_tokens.saturating_add(thoughts);
        }
    }
}
