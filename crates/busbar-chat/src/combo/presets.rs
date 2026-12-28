//! Cursor / Claude default combo presets (Go `internal/combopresets`).
//!
//! Every list is derived from the provider registry, so adding a model there
//! adds a preset here with no second edit.

use std::collections::HashSet;

use busbar_providers::models::provider_models_for;

pub const CURSOR_ALIAS: &str = "cu";
pub const CLAUDE_ALIAS: &str = "cc";

/// `(alias, model)` pairs from CLI_TOOLS.claude.defaultModels.
pub const CLAUDE_DEFAULT_MODELS: [(&str, &str); 4] = [
    ("fable", "cc/claude-fable-5"),
    ("opus", "cc/claude-opus-5"),
    ("sonnet", "cc/claude-sonnet-5"),
    ("haiku", "cc/claude-haiku-4-5-20251001"),
];
const CLAUDE_MODEL_ALIASES: [&str; 6] = ["default", "sonnet", "opus", "fable", "haiku", "opusplan"];
/// Claude Code aliases that `CLAUDE_DEFAULT_MODELS` does not list.
pub const CLAUDE_EXTRA_ALIAS_TARGETS: [(&str, &str); 2] = [
    ("default", "cc/claude-sonnet-5"),
    ("opusplan", "cc/claude-opus-5"),
];

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Item {
    pub name: String,
    pub models: Vec<String>,
    pub exists: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct UnknownSource;

impl std::fmt::Display for UnknownSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("source must be 'cursor' or 'claude'")
    }
}

impl std::error::Error for UnknownSource {}

pub fn is_valid_source(source: &str) -> bool {
    matches!(source, "cursor" | "claude")
}

/// A combo is addressed bare, so `/` or a space would make it unreachable.
pub fn is_valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

fn push_item(out: &mut Vec<Item>, name: &str, models: Vec<String>, taken: &mut HashSet<String>) {
    if !is_valid_name(name) || taken.contains(name) || models.is_empty() {
        return;
    }
    taken.insert(name.to_owned());
    out.push(Item {
        name: name.to_owned(),
        models,
        exists: false,
    });
}

fn items_from_models<S: AsRef<str>>(
    out: &mut Vec<Item>,
    ids: &[S],
    alias: &str,
    taken: &mut HashSet<String>,
) {
    for id in ids.iter().map(AsRef::as_ref).filter(|id| !id.is_empty()) {
        push_item(out, id, vec![format!("{alias}/{id}")], taken);
    }
}

fn claude_items() -> Vec<Item> {
    let mut taken = HashSet::new();
    let mut out = Vec::new();
    items_from_models(
        &mut out,
        provider_models_for(CLAUDE_ALIAS).unwrap_or_default(),
        CLAUDE_ALIAS,
        &mut taken,
    );
    for (alias, model) in CLAUDE_DEFAULT_MODELS {
        push_item(&mut out, alias, vec![model.to_owned()], &mut taken);
    }
    for alias in CLAUDE_MODEL_ALIASES {
        if taken.contains(alias) {
            continue;
        }
        if let Some((_, target)) = CLAUDE_EXTRA_ALIAS_TARGETS.iter().find(|(a, _)| *a == alias) {
            push_item(&mut out, alias, vec![(*target).to_owned()], &mut taken);
        }
    }
    out
}

fn cursor_items(live_models: &[String]) -> Vec<Item> {
    let mut out = Vec::new();
    let mut taken = HashSet::new();
    if live_models.is_empty() {
        items_from_models(
            &mut out,
            provider_models_for(CURSOR_ALIAS).unwrap_or_default(),
            CURSOR_ALIAS,
            &mut taken,
        );
    } else {
        items_from_models(&mut out, live_models, CURSOR_ALIAS, &mut taken);
    }
    out
}

/// Presets for one source flagged with whether a combo of that name exists.
/// `live_models` is the resolved Cursor catalog (empty when none); it is
/// ignored for the Claude source.
pub fn build(
    source: &str,
    live_models: &[String],
    existing_names: &[String],
) -> Result<Vec<Item>, UnknownSource> {
    if !is_valid_source(source) {
        return Err(UnknownSource);
    }
    let mut items = if source == "cursor" {
        cursor_items(live_models)
    } else {
        claude_items()
    };
    let existing: HashSet<&str> = existing_names.iter().map(|n| n.trim()).collect();
    for item in &mut items {
        item.exists = existing.contains(item.name.as_str());
    }
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(items: &[Item]) -> Vec<&str> {
        items.iter().map(|i| i.name.as_str()).collect()
    }
    fn find<'a>(items: &'a [Item], name: &str) -> Option<&'a Item> {
        items.iter().find(|i| i.name == name)
    }
    fn registry(alias: &str) -> &'static [String] {
        provider_models_for(alias).unwrap_or_default()
    }

    // go: internal/combopresets/presets_test.go::TestBuildClaudeDerivesEveryPreset
    #[test]
    fn build_claude_derives_every_preset() {
        let items = build("claude", &[], &[]).unwrap();
        let want = registry(CLAUDE_ALIAS).len()
            + CLAUDE_DEFAULT_MODELS.len()
            + CLAUDE_EXTRA_ALIAS_TARGETS.len();
        assert_eq!(items.len(), want, "names = {:?}", names(&items));
        for id in registry(CLAUDE_ALIAS) {
            let item = find(&items, id).unwrap_or_else(|| panic!("registry model {id} missing"));
            assert_eq!(item.models, vec![format!("{CLAUDE_ALIAS}/{id}")]);
        }
        for (name, model) in [
            ("fable", "cc/claude-fable-5"),
            ("opus", "cc/claude-opus-5"),
            ("sonnet", "cc/claude-sonnet-5"),
            ("haiku", "cc/claude-haiku-4-5-20251001"),
            ("default", "cc/claude-sonnet-5"),
            ("opusplan", "cc/claude-opus-5"),
        ] {
            let item = find(&items, name).unwrap_or_else(|| panic!("alias {name} missing"));
            assert_eq!(item.models, vec![model.to_owned()]);
        }
        assert!(items.iter().all(|i| is_valid_name(&i.name)));
    }

    // go: internal/combopresets/presets_test.go::TestBuildClaudeFlagsExistingNames
    #[test]
    fn build_claude_flags_existing_names() {
        let existing = [" sonnet ".to_owned(), "not-a-preset".to_owned()];
        let items = build("claude", &[], &existing).unwrap();
        let flagged: Vec<_> = items.iter().filter(|i| i.exists).map(|i| &i.name).collect();
        assert_eq!(flagged, ["sonnet"]);
    }

    // go: internal/combopresets/presets_test.go::TestBuildCursorUsesLiveCatalogWhenGiven
    #[test]
    fn build_cursor_uses_live_catalog_when_given() {
        let live = ["default".to_owned(), "gpt-5.3-codex".to_owned()];
        let items = build("cursor", &live, &[]).unwrap();
        assert_eq!(items.len(), live.len());
        for (item, id) in items.iter().zip(&live) {
            assert_eq!(&item.name, id);
            assert_eq!(item.models[0], format!("cu/{id}"));
        }
    }

    // go: internal/combopresets/presets_test.go::TestBuildCursorFallsBackToRegistry
    #[test]
    fn build_cursor_falls_back_to_registry() {
        let static_models = registry(CURSOR_ALIAS);
        assert!(!static_models.is_empty(), "cu registry row is empty");
        let items = build("cursor", &[], &[]).unwrap();
        assert_eq!(items.len(), static_models.len());
        assert!(
            find(&items, "default").is_some(),
            "names = {:?}",
            names(&items)
        );
        assert!(items.iter().all(|i| is_valid_name(&i.name)));
    }

    // go: internal/combopresets/presets_test.go::TestBuildRejectsUnknownSource
    #[test]
    fn build_rejects_unknown_source() {
        for source in ["", "unknown", "Claude", "cursor "] {
            assert_eq!(build(source, &[], &[]), Err(UnknownSource), "{source:?}");
        }
    }
}
