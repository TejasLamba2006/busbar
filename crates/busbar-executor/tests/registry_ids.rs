use busbar_providers::registry;

#[test]
fn every_go_init_executor_id_exists_in_provider_registry() {
    for provider in include_str!("go_executor_ids.txt").lines() {
        assert!(
            registry::get(provider).is_some(),
            "Go executor id missing from Rust provider registry: {provider}"
        );
    }
}
