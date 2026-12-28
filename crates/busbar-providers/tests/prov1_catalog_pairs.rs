use busbar_providers::models;
use std::collections::BTreeMap;
use std::io::Write;

// go: internal/providers/catalog_pairs_test.go::TestDumpCatalogPairs
#[test]
fn go_dump_catalog_pairs_when_requested() {
    let Ok(path) = std::env::var("DUMP_CATALOG_PAIRS") else {
        return;
    };
    let catalog: BTreeMap<_, _> = models::provider_model_entries().collect();
    let bytes = serde_json::to_vec(&catalog).expect("serialize catalog");
    if let Some(parent) = std::path::Path::new(&path).parent() {
        std::fs::create_dir_all(parent).expect("create output directory");
    }
    std::fs::File::create(&path)
        .and_then(|mut file| file.write_all(&bytes))
        .expect("write catalog pairs");
}
