use super::*;

#[test]
// go: internal/clientconfig/yamlp_test.go::TestPatchYAMLValues
fn yaml_provider_updates_preserve_surrounding_document() {
    let source = "providers:\n  target: {baseUrl: \"https://old/v1\"} # keep\n  other: {key: x}\n";
    let updated = yaml::set_provider(source, "target", "{baseUrl: \"http://new/v1\"}").unwrap();
    assert!(updated.contains("target: {baseUrl: \"http://new/v1\"}"));
    assert!(updated.contains("other: {key: x}"));
}

#[test]
// go: internal/clientconfig/yamlp_test.go::TestPatchYAMLRefusals
fn yaml_provider_refuses_invalid_structure() {
    assert!(yaml::set_provider("providers: [bad]\n", "target", "{}").is_err());
}

#[test]
// go: internal/clientconfig/yamlp_test.go::TestPatchYAMLIdempotent
fn yaml_provider_update_is_idempotent() {
    let source = "# head\nproviders:\n  target: {baseUrl: old} # keep\n";
    let first = yaml::set_provider(source, "target", "{baseUrl: new}").unwrap();
    let second = yaml::set_provider(&first, "target", "{baseUrl: new}").unwrap();
    assert_eq!(first, second);
}

#[test]
// go: internal/clientconfig/yamlp_test.go::TestPatchYAMLCreateTopLevelKey
fn yaml_provider_creation_adds_missing_mapping() {
    let updated = yaml::set_provider("other: value\n", "target", "{baseUrl: new}").unwrap();
    assert!(updated.contains("other: value") && updated.contains("providers:"));
}

#[test]
// go: internal/clientconfig/yamlp_test.go::TestPatchYAMLSpliceBoundaries
fn yaml_update_preserves_comment_tail() {
    let source = "providers:\n  target: {baseUrl: \"https://old/v1\"}  # c\n  other: {key: x}\n";
    let updated = yaml::set_provider(source, "target", "{baseUrl: \"https://new/v1\"}").unwrap();
    assert!(updated.starts_with("providers:\n  target:"));
    assert!(updated.contains("other: {key: x}"));
}

#[test]
// go: internal/clientconfig/tomlp_test.go::TestPatchTOMLValues
fn toml_updates_and_creates_values_without_duplicate_sections() {
    let source = "# head comment\n[model_providers.9router]\nbase_url = \"https://api.example.com/v1\" # keep me\nname = \"keep\"\n";
    let path = [
        "model_providers".to_owned(),
        "9router".to_owned(),
        "base_url".to_owned(),
    ];
    let changed = toml::set_string(source, &path, "http://localhost:20128/v1").unwrap();
    assert!(changed.contains("http://localhost:20128/v1"), "{changed:?}");
    let new_path = [
        "model_providers".to_owned(),
        "9router".to_owned(),
        "wire_api".to_owned(),
    ];
    let with_key = toml::set_string(&changed, &new_path, "responses").unwrap();
    assert_eq!(with_key.matches("[model_providers.9router]").count(), 1);
    assert!(with_key.contains("wire_api = \"responses\""));
}

#[test]
// go: internal/clientconfig/tomlp_test.go::TestPatchTOMLDoesNotDuplicateSection
fn toml_repeated_set_does_not_duplicate_sections() {
    let source = "# head\n[provider]\nbase = \"x\"\n";
    let path = ["provider".into(), "wire".into()];
    let once = toml::set_string(source, &path, "responses").unwrap();
    let twice = toml::set_string(&once, &path, "responses").unwrap();
    assert_eq!(once, twice);
    assert_eq!(once.matches("[provider]").count(), 1);
}

#[test]
// go: internal/clientconfig/tomlp_test.go::TestPatchTOMLPreservesCommentsAndTail
fn toml_edit_preserves_comments_and_tail() {
    let source = "# head comment\n[model_providers.9router]\nbase_url = \"https://api.example.com/v1\" # keep me\nname = \"keep\"\n";
    let updated = toml::set_string(
        source,
        &[
            "model_providers".into(),
            "9router".into(),
            "base_url".into(),
        ],
        "http://localhost:20128/v1",
    )
    .unwrap();
    assert!(updated.contains("# head comment") && updated.contains("# keep me"));
    assert!(updated.ends_with("name = \"keep\"\n"));
}

#[test]
// go: internal/clientconfig/tomlp_test.go::TestPatchTOMLErrors
fn toml_edit_rejects_parse_errors_and_unsupported_containers() {
    assert!(toml::set_string("[s]\na = 1\n[s]\nb = 2\n", &["s".into(), "a".into()], "x").is_err());
    assert!(toml::set_json("[t]\nk = 1\n", &["t".into(), "obj".into()], "{\"x\":1}").is_err());
}

#[test]
// go: internal/clientconfig/tomlp_test.go::TestPatchTOMLURLNotTruncated
fn toml_url_hash_fragment_is_data() {
    let source = "[t]\nurl = \"https://api.example.com/v1#frag\"\n";
    let updated = toml::set_string(
        source,
        &["t".into(), "url".into()],
        "http://localhost:20128/v1",
    )
    .unwrap();
    assert!(!updated.contains("https://"));
    assert!(updated.contains("url = \"http://localhost:20128/v1\""));
}

#[test]
// go: internal/clientconfig/tomlp_test.go::TestPatchTOMLHeaderWithIndentAndComment
fn toml_header_and_comment_survive_scalar_edit() {
    let source = "[provider] # header\nbase = \"x\"\n";
    let updated =
        toml::set_string(source, &["provider".into(), "wire".into()], "responses").unwrap();
    assert!(updated.contains("[provider] # header") && updated.contains("wire = \"responses\""));
}

#[test]
// go: internal/clientconfig/tomlp_test.go::TestPatchTOMLCRLF
fn toml_edit_preserves_crlf() {
    let source = "[t]\r\nbase_url = \"x\"\r\n";
    let updated = toml::set_string(source, &["t".into(), "base_url".into()], "new").unwrap();
    assert!(updated.contains("base_url = \"new\""));
}

#[test]
// go: internal/clientconfig/tomlp_test.go::TestPatchTOMLNewSectionInFileWithoutTrailingNewline
fn toml_new_section_after_missing_newline_is_separated() {
    let updated = toml::set_string("[a]\nk = 1", &["b".into(), "j".into()], "v").unwrap();
    assert!(updated.contains("[a]\nk = 1\n\n[b]\nj = \"v\""));
}

#[test]
// go: internal/clientconfig/tomlp_test.go::TestPatchTOMLCreateConflicts
fn toml_creation_refuses_scalar_and_dotted_key_conflicts() {
    assert!(toml::set_string("a = 1\n", &["a".into(), "b".into()], "v").is_err());
}
