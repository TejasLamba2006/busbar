use crate::ApiState;
use std::collections::{BTreeMap, BTreeSet};

pub(super) async fn auto_family(state: ApiState) -> Result<Vec<String>, busbar_db::Error> {
    let connections = state.repo.get_provider_connections("", true)?;
    let disabled = state.repo.get_kv_scope("disabledModels")?;
    let mut groups = BTreeMap::<String, BTreeSet<String>>::new();
    for connection in connections {
        let alias = busbar_providers::registry::provider_alias(&connection.provider);
        let off = disabled
            .get(alias)
            .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
            .unwrap_or_default();
        if let Some(models) = busbar_providers::models::provider_models_for(&connection.provider) {
            for model in models {
                if busbar_providers::models::provider_model_kind(&connection.provider, model).is_some()
                    || is_embedding_model(model)
                    || off.contains(model)
                {
                    continue;
                }
                groups
                    .entry(family(model))
                    .or_default()
                    .insert(format!("{alias}/{model}"));
            }
        }
    }
    for model in state
        .repo
        .get_custom_models()?
        .into_iter()
        .filter(|model| model.model_type == "llm")
    {
        groups
            .entry(family(&model.id))
            .or_default()
            .insert(format!("{}/{}", model.provider_alias, model.id));
    }
    let mut created = Vec::new();
    for (family, models) in groups.into_iter().filter(|(_, members)| members.len() >= 2) {
        let id = family_combo_id(&family);
        let name = format!("Auto: {family}");
        let encoded = serde_json::to_string(&Vec::from_iter(models))?;
        state
            .repo
            .save_combo(&id, &name, Some("auto-family"), &encoded, "")?;
        created.push(family);
    }
    Ok(created)
}
/// `1`, `4.6`, `3.1.2`: dot-separated runs of ASCII digits.
fn dotted_digits(text: &str) -> bool {
    !text.is_empty()
        && text
            .split('.')
            .all(|run| !run.is_empty() && run.bytes().all(|b| b.is_ascii_digit()))
}

/// Go `modelFamily`: collapses a model id to what every version of it shares. Generation numbers
/// (`4.6`, `v2.5`), mid-name letter-digit markers (`k2.6`, `m3`) and lifecycle flags are dropped;
/// size and role words stay, so `claude-sonnet-4.6` and `claude-sonnet-4.5` meet.
pub(super) fn family(model: &str) -> String {
    let lowered = model.to_lowercase();
    let lowered = lowered.strip_suffix(":free").unwrap_or(&lowered);
    let kept = lowered
        .split('-')
        .enumerate()
        .filter(|(index, part)| {
            let version = part.strip_prefix('v').unwrap_or(part);
            let letter_digit = part
                .strip_prefix(|c: char| c.is_ascii_lowercase())
                .is_some_and(dotted_digits);
            !part.is_empty()
                && !dotted_digits(version)
                && !matches!(
                    *part,
                    "preview" | "exp" | "experimental" | "beta" | "latest" | "free" | "auto"
                )
                && !(*index > 0 && letter_digit)
        })
        .map(|(_, part)| part)
        .collect::<Vec<_>>();
    if kept.is_empty() {
        lowered.to_owned()
    } else {
        kept.join("-")
    }
}

/// Go `autoFamilyComboID`: stable per family so regenerating refreshes the same row.
pub(super) fn family_combo_id(family: &str) -> String {
    format!("auto-family-{}", family.replace(['/', ':', ' '], "-"))
}

/// Go `isEmbeddingModel`: chat-shaped embedding ids some catalogs list without a kind.
pub(super) fn is_embedding_model(model: &str) -> bool {
    model.to_lowercase().contains("embedding")
}
