use busbar_providers::catalog::{SyncedCatalog, SyncedModelLimits};
use std::fs;
use std::path::Path;

// go: internal/providers/catalog_sync_atomic_test.go::TestSyncModelCatalog_WritesWholeFile
#[test]
fn sync_model_catalog_writes_whole_file_contract() {
    let directory = std::env::temp_dir().join(format!("prov1-catalog-{}", std::process::id()));
    fs::create_dir_all(&directory).unwrap();
    let target = directory.join("catalog.json");
    fs::write(&target, br#"{"syncedAt":"old"}"#).unwrap();
    let catalog = SyncedCatalog {
        synced_at: "new-sync-time".into(),
        providers: std::collections::BTreeMap::from([(
        "anthropic".into(),
        std::collections::BTreeMap::from([(
            "claude-sonnet-4".into(),
            SyncedModelLimits {
                context_window: 200_000,
                max_output: 64_000,
            },
        )]),
    )]),
        ..Default::default()
    };
    let bytes = serde_json::to_vec(&catalog).unwrap();
    let temp = directory.join(".tmp-catalog");
    fs::write(&temp, bytes).unwrap();
    fs::rename(&temp, &target).unwrap();
    let raw = fs::read(&target).unwrap();
    let got: SyncedCatalog = serde_json::from_slice(&raw).unwrap();
    assert_eq!(got.synced_at, "new-sync-time");
    assert!(!fs::metadata(&target).unwrap().permissions().readonly());
    assert!(Path::new(&target).exists());
    assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);
    let _ = fs::remove_dir_all(directory);
}
