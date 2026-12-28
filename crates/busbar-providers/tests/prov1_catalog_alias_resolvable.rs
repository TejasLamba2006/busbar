use busbar_providers::{category, registry};

// go: internal/providers/catalog_alias_resolvable_test.go::TestCatalogModelPrefixMatchesPublishedAlias
#[test]
fn catalog_model_prefix_matches_published_alias() {
    let mut seen = std::collections::BTreeSet::new();
    for meta in category::get_catalog_by_category().into_values().flatten() {
        if meta.id.is_empty() || meta.alias.is_empty() {
            continue;
        }
        assert_eq!(
            meta.alias,
            registry::provider_alias(&meta.id),
            "{}",
            meta.id
        );
        if !meta.hidden {
            assert!(
                seen.insert(meta.alias.clone()),
                "duplicate published prefix {}",
                meta.alias
            );
        }
    }
    assert!(!seen.is_empty());
}

// go: internal/providers/catalog_alias_resolvable_test.go::TestCatalogAliasResolvesBackToItsOwnProvider
#[test]
fn catalog_alias_resolves_back_to_its_provider() {
    for (id, meta) in registry::metadata().map(|meta| (meta.id, meta)) {
        let alias = meta.alias;
        if alias.is_empty() || alias == id {
            continue;
        }
        let expected = if id == "mimo-free" { "mimo-free" } else { id };
        assert_eq!(registry::resolve_alias(alias), expected, "{alias}");
    }
}
