use std::collections::BTreeMap;

use crate::admin::combos_family::{family, family_combo_id, is_embedding_model};

// go: internal/handlers/dashboard/combos_family_test.go::TestModelFamily
#[test]
fn model_family_drops_generations_and_flags_but_keeps_role_words() {
    for (input, want) in [
        ("claude-sonnet-4.6", "claude-sonnet"),
        ("claude-opus-4.7", "claude-opus"),
        ("gpt-5.4-mini", "gpt-mini"),
        ("gpt-5.2-codex", "gpt-codex"),
        ("gemini-3.1-flash-preview", "gemini-flash"),
        ("gemini-3-flash-preview", "gemini-flash"),
        ("deepseek-v4.1-flash", "deepseek-flash"),
        ("kimi-k2.6", "kimi"),
        ("deepseek-v4.1-flash:free", "deepseek-flash"),
        ("grok-4.3", "grok"),
        ("nvidia/nemotron-3-super-120b-a12b:free", "nvidia/nemotron-super-120b-a12b"),
        ("kimi-k2.6", "kimi"),
        ("kimi-k2.7-code", "kimi-code"),
        ("minimax-m3", "minimax"),
        ("o1", "o1"),
        ("o3-mini", "o3-mini"),
        ("4.6", "4.6"),
    ] {
        assert_eq!(family(input), want, "family({input:?})");
    }
}

// go: internal/handlers/dashboard/combos_family_test.go::TestModelFamily_MergesAcrossProvidersAndVersions
#[test]
fn model_family_merges_across_providers_and_versions() {
    let mut families = BTreeMap::<String, Vec<String>>::new();
    for model in ["cc/claude-sonnet-4.6", "claude/claude-sonnet-4.5", "cc/claude-opus-4.7"] {
        let id = model.rsplit_once('/').map_or(model, |(_, id)| id);
        let members = families.entry(family(id)).or_default();
        if !members.iter().any(|member| member == model) {
            members.push(model.to_owned());
        }
    }
    assert_eq!(families.len(), 2, "{families:?}");
    assert_eq!(families["claude-sonnet"].len(), 2, "{families:?}");
}

// go: internal/handlers/dashboard/combos_family_test.go::TestAutoFamilyComboID_StableAndSafe
#[test]
fn auto_family_combo_id_is_stable_and_path_safe() {
    assert_eq!(family_combo_id("claude-sonnet"), "auto-family-claude-sonnet");
    assert_eq!(family_combo_id("gpt-mini"), family_combo_id("gpt-mini"));
    assert_eq!(family_combo_id("nvidia/nemotron a:b"), "auto-family-nvidia-nemotron-a-b");
}

// go: internal/handlers/dashboard/combos_family_test.go::TestIsEmbeddingModel
#[test]
fn embedding_models_are_recognised_by_name() {
    for (model, want) in [
        ("text-embedding-3-small", true),
        ("gemini-embedding-001", true),
        ("claude-sonnet-4.6", false),
    ] {
        assert_eq!(is_embedding_model(model), want, "{model}");
    }
}
