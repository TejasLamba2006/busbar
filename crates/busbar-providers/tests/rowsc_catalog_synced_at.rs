use busbar_providers::catalog::SyncedCatalog;

// go: internal/providers/catalog_sync.go::SyncedCatalog.UnmarshalJSON
#[test]
fn synced_at_accepts_null_text_and_epoch_millis() {
    let parse = |json: &str| serde_json::from_str::<SyncedCatalog>(json).expect(json).synced_at;
    assert_eq!(parse(r#"{"syncedAt":null}"#), "");
    assert_eq!(parse(r#"{}"#), "");
    assert_eq!(parse(r#"{"syncedAt":"2026-01-02T03:04:05Z"}"#), "2026-01-02T03:04:05Z");
    assert_eq!(parse(r#"{"syncedAt":1767323045000}"#), "2026-01-02T03:04:05Z");
}
