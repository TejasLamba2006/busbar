//! Codex-specific request shaping and account order.

use busbar_db::{repo::ProviderConnection, settings::SettingsData};
use serde_json::{Map, Value};

/// Service tier of one attempt (Go `ApplyCodexFastMode`): a `(fast)`/`(standard)` model suffix wins,
/// then the body's own `service_tier` or `speed`, then the account's `codexFastMode` switch.
pub fn apply_fast_mode(
    body: &mut Map<String, Value>,
    provider: &str,
    suffix_tier: Option<&str>,
    account_fast: bool,
) {
    if !matches!(provider, "codex" | "openai") {
        return;
    }
    if let Some(tier) = suffix_tier {
        body.insert("service_tier".into(), tier.into());
    } else if provider == "codex" {
        let promote = match body.get("service_tier") {
            Some(tier) => tier == "fast",
            None => account_fast && !body.contains_key("speed"),
        };
        if promote {
            body.insert("service_tier".into(), "priority".into());
        }
    }
}

/// Orders Codex accounts by the operator's plan list, then by manual priority, and reports whether
/// it did (Go `rankCodexCandidatesByPlan`). It replaces the rotation strategy, which would mix the
/// plans again.
pub fn rank_by_plan(
    provider: &str,
    connections: &mut [ProviderConnection],
    settings: Option<&SettingsData>,
) -> bool {
    let Some(settings) = settings.filter(|settings| settings.codex_plan_order_enabled) else {
        return false;
    };
    let tiers = &settings.codex_plan_order_tiers;
    if provider != "codex" || connections.len() < 2 || tiers.is_empty() {
        return false;
    }
    connections.sort_by_cached_key(|conn| {
        let plan = ranked_plan(&conn.data);
        let rank = tiers.iter().position(|tier| *tier == plan).unwrap_or(tiers.len());
        (rank, conn.priority.unwrap_or(999_999))
    });
    true
}

/// The plan an account ranks on; empty when unknown, or when the token belongs to another workspace
/// than the one the account was added for.
fn ranked_plan(data: &str) -> String {
    let data: Value = serde_json::from_str(data).unwrap_or(Value::Null);
    let field = |key: &str| data.get(key).and_then(Value::as_str).filter(|value| !value.is_empty());
    let psd = data.get("providerSpecificData");
    let credential = field("apiKey").or_else(|| field("accessToken")).unwrap_or_default();
    let seat = busbar_providers::codex_plan::seat(credential, psd);
    let workspace = psd
        .and_then(|psd| psd.get("chatgptAccountId"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if !workspace.is_empty() && !seat.account_id.is_empty() && seat.account_id != workspace {
        return String::new();
    }
    seat.plan.to_lowercase()
}

