use serde::{Deserialize, Serialize};

/// Provider connection stored fields.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderConnection {
    pub id: String,
    pub provider: String,
    pub auth_type: String,
    pub name: Option<String>,
    pub email: Option<String>,
    pub priority: Option<i32>,
    pub is_active: i32,
    pub data: String,
    pub last_used_at: Option<String>,
    pub consecutive_use_count: Option<i32>,
    pub created_at: String,
    pub updated_at: String,
}
/// Provider node stored fields.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderNode {
    pub id: String,
    pub kind: Option<String>,
    pub name: Option<String>,
    pub data: String,
    pub created_at: String,
    pub updated_at: String,
}
/// Proxy pool stored fields.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyPool {
    pub id: String,
    pub is_active: i32,
    pub test_status: Option<String>,
    pub data: String,
    pub created_at: String,
    pub updated_at: String,
}
/// API key stored policy subset.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiKey {
    pub id: String,
    pub key: String,
    pub name: Option<String>,
    pub machine_id: Option<String>,
    pub is_active: i32,
    pub created_at: String,
    #[serde(flatten)]
    pub policy: ApiKeyPolicy,
}
/// One ledger usage event.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageHistory {
    pub id: i64,
    pub timestamp: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub connection_id: Option<String>,
    pub api_key: Option<String>,
    pub endpoint: Option<String>,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub cost: f64,
    pub status: Option<String>,
    pub tokens: Option<String>,
    pub meta: Option<String>,
}
/// Per-day aggregated usage JSON blob.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageDaily {
    pub date_key: String,
    pub data: String,
}
/// Cached request/response log payload.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestDetail {
    pub id: String,
    pub timestamp: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub connection_id: Option<String>,
    pub status: Option<String>,
    pub data: String,
}
/// API key policy columns used by policy resolution.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiKeyPolicy {
    pub plan_id: Option<String>,
    pub rate_limit_rpm: Option<i32>,
    pub rate_limit_tpm: Option<i32>,
    pub rate_limit_rph: Option<i32>,
    pub rate_limit_rpd: Option<i32>,
    pub rate_limit_concurrency: Option<i32>,
    pub queue_timeout_ms: Option<i32>,
    pub token_quota: Option<i32>,
    pub limit_micros: i64,
    pub limit_tokens: i64,
    pub budget_period: String,
    pub alert_pct: i32,
    pub hard_cutoff: bool,
}
/// Combination of model aliases and optional routing weight.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComboModel {
    pub model: String,
    #[serde(default = "default_weight")]
    pub weight: i32,
}

impl<'de> Deserialize<'de> for ComboModel {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum RawComboModel {
            String(String),
            Object {
                #[serde(default)]
                model: String,
                #[serde(default, rename = "fullModel")]
                full_model: String,
                #[serde(default)]
                name: String,
                #[serde(default)]
                id: String,
                weight: Option<i32>,
            },
        }

        let raw = RawComboModel::deserialize(deserializer)?;
        Ok(match raw {
            RawComboModel::String(model) => Self { model, weight: 1 },
            RawComboModel::Object {
                model,
                full_model,
                name,
                id,
                weight,
            } => Self {
                model: [model, full_model, name, id]
                    .into_iter()
                    .find(|candidate| !candidate.is_empty())
                    .unwrap_or_default(),
                weight: weight.map_or(1, |value| value.clamp(0, 1000)),
            },
        })
    }
}
/// Stored combo descriptor with upstream camelCase wire fields.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Combo {
    pub id: String,
    pub name: String,
    pub kind: Option<String>,
    pub models: String,
    pub strategy: String,
    pub created_at: String,
    pub updated_at: String,
    pub match_rules: Option<String>,
    pub custom_prompt: Option<String>,
}
impl Combo {
    /// Parse `models` JSON string as string or object array.
    pub fn parsed_models(&self) -> Vec<ComboModel> {
        serde_json::from_str::<Vec<ComboModel>>(&self.models)
            .or_else(|_| {
                serde_json::from_str::<Vec<String>>(&self.models).map(|v| {
                    v.into_iter()
                        .map(|model| ComboModel { model, weight: 1 })
                        .collect()
                })
            })
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_combo_string_and_object_forms() {
        let c = Combo {
            models: r#"["openai/gpt","anthropic/claude"]"#.into(),
            ..Combo::default()
        };
        let names: Vec<_> = c.parsed_models().into_iter().map(|m| m.model).collect();
        assert_eq!(names, ["openai/gpt", "anthropic/claude"]);
        let c = Combo {
            models: r#"[{"model":"a","weight":3}]"#.into(),
            ..Combo::default()
        };
        assert_eq!(c.parsed_models()[0].weight, 3);
    }
}
