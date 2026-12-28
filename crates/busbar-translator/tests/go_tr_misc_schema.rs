use busbar_translator::shared::schema::clean_parameters_schema;
use serde_json::{Value, json};

fn clean(input: &str) -> Value {
    clean_parameters_schema(&serde_json::from_str(input).expect("fixture json"))
}

// go: internal/translator/schema_test.go::TestCleanGeminiSchema_ParsesStringIntConstraints
#[test]
fn clean_schema_parses_string_int_constraints() {
    let cases = [
        (
            r#"{"type":"string","minLength":"1","maxLength":"10"}"#,
            json!({"type":"string","minLength":1,"maxLength":10}),
        ),
        (
            r#"{"type":"array","minItems":"2","maxItems":"5","items":{"type":"string"}}"#,
            json!({"type":"array","minItems":2,"maxItems":5,"items":{"type":"string"}}),
        ),
        (
            r#"{"type":"integer","minimum":"0","maximum":"100"}"#,
            json!({"type":"integer","minimum":0,"maximum":100}),
        ),
        (
            r#"{"type":"string","minLength":3,"maxLength":7}"#,
            json!({"type":"string","minLength":3,"maxLength":7}),
        ),
        (
            r#"{"type":"string","minLength":"foo"}"#,
            json!({"type":"string","minLength":"foo"}),
        ),
        (
            r#"{"type":"object","properties":{"name":{"type":"string","minLength":"1"}}}"#,
            json!({"type":"object","properties":{"name":{"type":"string","minLength":1}}}),
        ),
        (
            r#"{"type":"object","properties":{"n":{"type":"string","minLength":"1"}},"anyOf":[{"type":"object","maxLength":"5"}]}"#,
            json!({"type":"object","properties":{"n":{"type":"string","minLength":1}},"maxLength":5}),
        ),
    ];
    for (input, want) in cases {
        assert_eq!(clean(input), want, "clean_parameters_schema({input})");
    }
}

// go: internal/translator/schema_test.go::TestCleanGeminiSchema_StripsNonIntegerConstraints
#[test]
fn clean_schema_strips_non_integer_constraints_even_as_strings() {
    for keyword in [
        "exclusiveMinimum",
        "exclusiveMaximum",
        "format",
        "multipleOf",
    ] {
        let out = clean(&format!(r#"{{"type":"number","{keyword}":"5"}}"#)).to_string();
        assert!(
            !out.contains(&format!("\"{keyword}\"")),
            "{keyword} must be stripped even as a string: {out}"
        );
    }
}

fn enum_of(input: &str) -> Option<Vec<String>> {
    let out = clean(input);
    out.get("enum").map(|members| {
        members
            .as_array()
            .unwrap_or_else(|| panic!("enum is not an array: {out}"))
            .iter()
            .map(|member| {
                member
                    .as_str()
                    .unwrap_or_else(|| panic!("enum member not a string: {out}"))
                    .to_owned()
            })
            .collect()
    })
}

// go: internal/translator/schema_test.go::TestCleanGeminiSchema_FiltersEmptyStringsFromEnum
#[test]
fn clean_schema_filters_empty_strings_from_enum() {
    let cases: [(&str, Option<&[&str]>); 5] = [
        (
            r#"{"type":"string","enum":["","foo","","bar"]}"#,
            Some(&["foo", "bar"]),
        ),
        (r#"{"type":"string","enum":["","",""]}"#, None),
        (
            r#"{"type":"string","enum":["foo","bar"]}"#,
            Some(&["foo", "bar"]),
        ),
        (
            r#"{"enum":["","foo"],"anyOf":[{"enum":["","baz"]}]}"#,
            Some(&["baz"]),
        ),
        (
            r#"{"type":"string","enum":[1,"","0",""]}"#,
            Some(&["1", "0"]),
        ),
    ];
    for (input, want) in cases {
        let want = want.map(|members| members.iter().map(|m| (*m).to_owned()).collect::<Vec<_>>());
        assert_eq!(enum_of(input), want, "{input}");
    }
}

// go: internal/translator/schema_test.go::TestCleanGeminiSchema_EnumGetsStringTypeWhenMissing
#[test]
fn clean_schema_enum_gets_string_type_when_missing() {
    let out = clean(r#"{"enum":["","foo"]}"#);
    assert_eq!(
        out["type"], "string",
        "type=string must be added with enum: {out}"
    );
    assert!(out.get("enum").is_some(), "enum must be preserved: {out}");
}

// go: internal/translator/schema_test.go::TestCleanGeminiSchema_StripsNullAndBlankEnumMembers
#[test]
fn clean_schema_strips_null_and_blank_enum_members() {
    let cases: [(&str, Option<&[&str]>); 5] = [
        (
            r#"{"type":"string","enum":["open",null,"closed","   "]}"#,
            Some(&["open", "closed"]),
        ),
        (r#"{"type":"string","enum":[null,"","  "]}"#, None),
        (r#"{"type":"string","enum":[null,null]}"#, None),
        (r#"{"type":"string","enum":["a","b"]}"#, Some(&["a", "b"])),
        (
            r#"{"enum":["x",null],"anyOf":[{"enum":[null,"y"]}]}"#,
            Some(&["y"]),
        ),
    ];
    for (input, want) in cases {
        let want = want.map(|members| members.iter().map(|m| (*m).to_owned()).collect::<Vec<_>>());
        assert_eq!(enum_of(input), want, "{input}");
    }
}

// go: internal/translator/schema_unknown_keywords_test.go::TestCleanParametersSchema_DropsKeywordsTheProtoDoesNotDefine
#[test]
fn clean_schema_drops_keywords_the_proto_does_not_define() {
    let unknown = [
        "minContains",
        "maxContains",
        "externalDocs",
        "discriminator",
        "xml",
        "$id",
        "$anchor",
        "$dynamicRef",
        "contentSchema",
        "unevaluatedItems",
    ];
    for keyword in unknown {
        let schema =
            json!({"type": "object", "properties": {"a": {"type": "string"}}, keyword: "value"});
        let out = clean_parameters_schema(&schema);
        assert!(
            out.get(keyword).is_none(),
            "{keyword} survived the sanitizer; Gemini answers 400 Unknown name"
        );
        assert!(
            out.get("properties").is_some(),
            "the sanitizer dropped a keyword the proto DOES define: properties"
        );
    }
}
