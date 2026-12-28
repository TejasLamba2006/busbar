use busbar_providers::{category, registry};
use std::collections::BTreeSet;

// go: internal/providers/category_cache_test.go::TestGetCatalogByCategory_ReturnsEveryRegisteredProvider
#[test]
fn get_catalog_by_category_returns_every_registered_provider() {
    let catalog = category::get_catalog_by_category();
    let seen: usize = registry::CATEGORY_ORDER
        .iter()
        .map(|key| catalog.get(key).map_or(0, Vec::len))
        .sum();
    assert_eq!(seen, registry::metadata().len() + 2);
    assert!(
        catalog
            .get(&registry::Category::Custom)
            .is_some_and(|rows| rows.len() >= 2)
    );
}

// go: internal/providers/category_cache_test.go::TestGetCatalogByCategory_AppendDoesNotEscape
#[test]
fn get_catalog_by_category_append_does_not_escape() {
    let shared = category::get_catalog_by_category()[&registry::Category::OAuth].clone();
    let mut local = shared.clone();
    local.push(category::ResolvedProviderMeta {
        id: "injected-by-caller".into(),
        name: String::new(),
        alias: String::new(),
        category: registry::Category::OAuth,
        auth_type: None,
        color: None,
        icon: None,
        priority: 0,
        description: None,
        no_auth: false,
        hidden: false,
        service_kinds: Vec::new(),
    });
    assert!(
        !category::get_catalog_by_category()[&registry::Category::OAuth]
            .iter()
            .any(|meta| meta.id == "injected-by-caller")
    );
}

// go: internal/providers/category_cache_test.go::TestGetCatalogByCategory_IsStableAcrossCalls
#[test]
fn get_catalog_by_category_is_stable_across_calls() {
    let first = category::get_catalog_by_category();
    let second = category::get_catalog_by_category();
    for category in registry::CATEGORY_ORDER {
        let left = &first[category];
        let right = &second[category];
        assert_eq!(left.len(), right.len(), "{category:?}");
        assert!(
            left.iter().zip(right).all(|(a, b)| a.id == b.id),
            "{category:?}"
        );
    }
}

// go: internal/providers/category_cache_test.go::TestNoAuthProviders_OnlyOffersChatCapableEntries
#[test]
fn no_auth_providers_only_offers_chat_capable_entries() {
    let providers = category::no_auth_providers();
    assert!(providers.iter().all(|meta| meta.no_auth
        && (meta.service_kinds.is_empty()
            || meta.service_kinds.contains(&registry::ServiceKind::Llm))));
    assert!(!providers.is_empty());
}

// go: internal/providers/category_cache_test.go::TestNoAuthProviders_CoversEveryEligibleEntry
#[test]
fn no_auth_providers_covers_every_eligible_entry() {
    let expected: BTreeSet<_> = registry::metadata()
        .filter(|meta| meta.no_auth && meta.service_kinds.contains(&registry::ServiceKind::Llm))
        .map(|meta| meta.id.to_owned())
        .collect();
    let actual: BTreeSet<_> = category::no_auth_providers()
        .into_iter()
        .map(|meta| meta.id.clone())
        .collect();
    assert!(
        expected.is_subset(&actual),
        "missing: {:?}",
        expected.difference(&actual).collect::<Vec<_>>()
    );
}

// go: internal/providers/category_cache_test.go::TestServiceKindLabels_ReturnsACopy
#[test]
fn service_kind_labels_returns_copy() {
    let mut labels = category::service_kind_labels();
    labels.insert("llm", "MUTATED");
    assert_eq!(category::service_kind_labels()["llm"], "LLM");
}
