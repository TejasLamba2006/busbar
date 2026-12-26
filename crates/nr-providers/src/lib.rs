//! Provider catalog: provider configs, known-provider metadata, model
//! registry and capability tables. Port of `internal/providers` (9router-go).

pub mod agentastic;
pub mod aliases;
pub mod antigravity_ban;
pub mod antigravity_profile;
pub mod azure_deployment;
pub mod beta_headers;
pub mod caps; // caps_tables, capabilities, capsoverride, thinking_levels, category
pub mod catalog;
pub mod category;
pub mod codex_plan;
pub mod connection_status;
pub mod custom_caps;
pub mod errors; // errorclassify*, eventstream
pub mod free_pi;
pub mod models; // registry_models.go, model_formats, aliases, freemodels, deprecation
pub mod live_limits;
pub mod models_list;
pub mod nous;
pub mod oauth;
pub mod r#override;
pub mod registry; // catalog_sync, nous, zed, commandcode_goat_catalog and remaining files

#[cfg(test)]
mod go_tests_prov;
