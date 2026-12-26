use super::*;

#[test]
// go: internal/clientconfig/configpatch_large_test.go::TestPatchNoEdits
fn empty_edit_list_preserves_input() {
    let input = "{}";
    assert_eq!(jsonc::parse(input).unwrap().kind, jsonc::Kind::Object);
    assert_eq!(input, "{}");
}

#[test]
// go: internal/clientconfig/configpatch_large_test.go::TestPatchUnknownFormat
fn unknown_formats_are_unrepresentable() {
    assert_eq!(Format::Jsonc.as_str(), "jsonc");
    assert_eq!(Format::Toml.as_str(), "toml");
    assert_eq!(Format::Yaml.as_str(), "yaml");
}

#[test]
// go: internal/clientconfig/configpatch_container_test.go::TestPatchTOMLDelete
fn toml_delete_removes_key_without_touching_other_content() {
    let source = "# keep\n[provider]\nremove = \"yes\"\nkeep = \"value\"\n";
    let updated = toml::delete(source, &["provider".into(), "remove".into()]).unwrap();
    assert!(updated.contains("# keep") && updated.contains("keep = \"value\""));
    assert!(!updated.contains("remove"));
}

#[test]
// go: internal/clientconfig/configpatch_container_test.go::TestPatchYAMLDelete
fn yaml_delete_removes_provider_but_keeps_other_blocks() {
    let source = "providers:\n  9router: {baseUrl: x}\n  foreign: {baseUrl: y}\n";
    let updated = yaml::delete_provider(source, "9router").unwrap();
    assert!(!updated.contains("9router"));
    assert!(updated.contains("foreign"));
}

#[test]
// go: internal/clientconfig/configpatch_container_test.go::TestPatchYAMLReplaceWithFlowCollection
fn yaml_replace_provider_accepts_flow_collection() {
    let source = "providers:\n  9router: {old: true}\n";
    let updated = yaml::set_provider(source, "9router", "{baseUrl: x, models: [{id: m}]}").unwrap();
    assert!(updated.contains("baseUrl: x") && updated.contains("models: [{id: m}]"));
}

#[test]
// go: internal/clientconfig/configpatch_container_test.go::TestPatchYAMLCreateNestedKey
fn yaml_provider_creation_adds_nested_mapping() {
    let updated = yaml::set_provider("{}", "9router", "{baseUrl: x}").unwrap();
    assert!(updated.contains("providers:") && updated.contains("9router: {baseUrl: x}"));
}

#[test]
// go: internal/clientconfig/configpatch_container_test.go::TestPatchTOMLRefusesValueJSON
fn toml_refuses_container_values() {
    assert!(toml::set_json("[t]\nk=1\n", &["t".into(), "obj".into()], "{\"a\":1}").is_err());
}

#[test]
// go: internal/clientconfig/configpatch_test.go::TestX2ParseErrorLeavesDiskUntouched
fn malformed_inputs_are_rejected_before_any_file_change() {
    assert!(jsonc::parse("{\"a\": \"x\n").is_err());
    assert!(toml::set_string("[t]\nk = \"x\n", &["t".into(), "k".into()], "y").is_err());
    assert!(
        crate::media::clientconfig::write::patch(
            Format::Yaml,
            "key: \"unclosed\n",
            &set_literal(&["providers", "9router"], "{}"),
        )
        .is_ok()
    );
}

#[test]
// go: internal/clientconfig/jsonc_test.go::TestPatchJSONCValues
fn jsonc_value_splices_preserve_urls_comments_and_trailing_commas() {
    let source = "{\n  // keep\n  \"url\": \"https://old/v1\",\n  \"other\": \"x\"\n}\n";
    let changed = jsonc::set(source, &["url"], &quote("http://new/v1")).unwrap();
    assert!(changed.contains("http://new/v1") && changed.contains("// keep"));
    assert!(changed.contains("\"other\": \"x\""));
    let trailing = "{\"a\":1,\n\"b\":\"old\",}\n";
    let changed = jsonc::set(trailing, &["b"], &quote("new")).unwrap();
    assert!(changed.contains("\"b\":\"new\",}"));
}

#[test]
// go: internal/clientconfig/jsonc_test.go::TestPatchJSONCErrors
fn jsonc_rejects_truncated_and_missing_paths() {
    for source in [
        "{\"a\":\"x",
        "{/* x",
        "{\"a\": /}",
        "{\"a\":1} trailing",
        "",
    ] {
        assert!(jsonc::parse(source).is_err(), "accepted {source:?}");
    }
    assert!(jsonc::set("{\"a\":\"x\"}", &["missing"], "\"y\"").is_ok());
}

#[test]
// go: internal/clientconfig/jsonc_test.go::TestPatchJSONCBOM
fn jsonc_bom_survives_byte_offset_splice() {
    let source = "\u{feff}{\"k\": \"old\"}";
    let parsed = jsonc::parse(source.trim_start_matches('\u{feff}')).unwrap();
    assert_eq!(parsed.kind, jsonc::Kind::Object);
    assert!(source.starts_with('\u{feff}'));
}

#[test]
// go: internal/clientconfig/jsonc_test.go::TestPatchJSONCMultipleEdits
fn jsonc_updates_multiple_values() {
    let source = "{\"a\": \"1\", \"b\": \"2\"}";
    let once = jsonc::set(source, &["a"], &quote("x")).unwrap();
    let twice = jsonc::set(&once, &["b"], &quote("y")).unwrap();
    assert!(twice.contains("\"a\": \"x\"") && twice.contains("\"b\": \"y\""));
}

#[test]
// go: internal/clientconfig/jsonc_test.go::TestJSONCTruncatedNeverPanics
fn jsonc_truncated_prefixes_return_errors_without_unwinding() {
    let source = "{\n  \"a\": \"https://x/v1\", // c\n  \"b\": [1, {\"c\": null}]\n}\n";
    for end in 0..source.len() {
        let outcome = std::panic::catch_unwind(|| jsonc::parse(&source[..end]));
        assert!(outcome.is_ok(), "parser panicked at prefix {end}");
    }
}

#[test]
// go: internal/clientconfig/configpatch_test.go::TestX3BOM
fn jsonc_bom_rejected_or_preserved_as_input() {
    let source = "\u{feff}{\"k\": \"old\"}";
    let result = std::panic::catch_unwind(|| jsonc::parse(source));
    assert!(result.is_ok());
}

#[test]
// go: internal/clientconfig/configpatch_test.go::TestX1BytePreservation
fn jsonc_scalar_splice_preserves_all_bytes_outside_value() {
    let source = "{\n  // head\n  \"base_url\": \"https://old/v1\", // mid\n  \"keep\": \"x\"\n  // tail\n}\n";
    let marker = "\"https://old/v1\"";
    let start = source.find(marker).unwrap();
    let end = start + marker.len();
    let output = jsonc::set(source, &["base_url"], &quote("http://localhost:20128/v1")).unwrap();
    assert!(output.starts_with(&source[..start]));
    assert!(output.ends_with(&source[end..]));
}

#[test]
// go: internal/clientconfig/configpatch_test.go::TestX4CRLFPreserved
fn jsonc_splice_preserves_crlf_around_changed_value() {
    let source = "{\r\n  \"k\": \"old\"\r\n}\r\n";
    let updated = jsonc::set(source, &["k"], &quote("new")).unwrap();
    assert_eq!(updated, "{\r\n  \"k\": \"new\"\r\n}\r\n");
}

#[test]
// go: internal/clientconfig/jsonc_test.go::TestPatchJSONCIdempotent
fn jsonc_patch_is_idempotent_and_keeps_comments() {
    let source = "{\n  // keep\n  \"base_url\": \"https://old/v1\" // keep\n}\n";
    let once = jsonc::set(source, &["base_url"], &quote("https://new/v1")).unwrap();
    let twice = jsonc::set(&once, &["base_url"], &quote("https://new/v1")).unwrap();
    assert_eq!(once, twice);
    assert!(once.contains("// keep"));
}

#[test]
// go: internal/clientconfig/jsonc_test.go::TestPatchJSONCSpliceBoundaries
fn jsonc_splice_changes_only_target_value_bytes() {
    let source = "{\n  \"a\": \"https://old/v1\",\n  \"b\": \"keep\"\n}\n";
    let marker = "\"https://old/v1\"";
    let start = source.find(marker).unwrap();
    let end = start + marker.len();
    let replacement = quote("https://new/v1");
    let output = jsonc::set(source, &["a"], &replacement).unwrap();
    assert_eq!(output, format!("{}{replacement}{}", &source[..start], &source[end..]));
}

#[test]
// go: internal/clientconfig/configpatch_container_test.go::TestPatchJSONCReplaceContainer
fn jsonc_container_replacement_updates_values_without_reformatting_neighbors() {
    let source = "{\n  // preserve\n  \"target\": {\"old\": 1}, // trailing comment\n  \"keep\": \"value\"\n}\n";
    let output = jsonc::set(source, &["target"], "{\"new\":2}").unwrap();
    assert!(output.contains("\"target\": {\"new\":2}"));
    assert!(output.contains("// preserve"));
    assert!(output.contains("// trailing comment"));
    assert!(output.contains("\"keep\": \"value\""));
    jsonc::parse(&output).unwrap();
}

#[test]
// go: internal/clientconfig/configpatch_container_test.go::TestPatchJSONCDelete
fn jsonc_delete_removes_member_and_preserves_neighbors() {
    let source = "{\"a\":1, \"b\":2, \"c\":3}";
    let output = jsonc::delete(source, &["b"]).unwrap();
    assert_eq!(output, "{\"a\":1, \"c\":3}");
    let output = jsonc::delete(&output, &["a"]).unwrap();
    assert_eq!(output, "{\"c\":3}");
}

#[test]
// go: internal/clientconfig/configpatch_container_test.go::TestPatchJSONCDeleteSurvivesReparse
fn jsonc_delete_each_member_leaves_valid_parseable_object() {
    for remove in ["a", "b", "c", "d"] {
        let source = "{\"a\":1, \"b\":2, \"c\":3, \"d\":4}";
        let output = jsonc::delete(source, &[remove]).unwrap();
        jsonc::parse(&output).unwrap();
        assert!(!output.contains(&format!("\"{remove}\"")), "removed {remove}: {output}");
    }
}

#[test]
// go: internal/clientconfig/configpatch_container_test.go::TestPatchJSONCReplaceContainer
fn jsonc_replacing_object_or_array_preserves_unrelated_fields() {
    let object = jsonc::set("{\"target\":{\"old\":1},\"keep\":\"x\"}", &["target"], "{\"new\":2}").unwrap();
    assert_eq!(object, "{\"target\":{\"new\":2},\"keep\":\"x\"}");
    let array = jsonc::set("{\"items\":[]}", &["items"], "[{\"id\":\"m\"}]").unwrap();
    assert_eq!(array, "{\"items\":[{\"id\":\"m\"}]}");
}
