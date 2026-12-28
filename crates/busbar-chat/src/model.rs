use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelTarget {
    pub provider: String,
    pub model: String,
    pub connection_id: String,
    /// The combo the client named; `provider`/`model` are its first member.
    pub combo_name: String,
    pub combo_models: Vec<String>,
    pub strategy: String,
    pub sticky_limit: usize,
    pub judge_model: String,
}
