use busbar_translator::{
    gemini::{
        GeminiContext, ModelCaps, ThinkingPlanner, stores::NoStores, translate_openai_to_gemini,
    },
    shared::schema::clean_parameters_schema,
};
use serde_json::{Value, json};

struct Caps;
impl ModelCaps for Caps {
    fn supports_thinking(&self, _: &str, _: &str) -> bool {
        false
    }
    fn thinking_format(&self, _: &str, _: &str) -> Option<&str> {
        None
    }
    fn max_output_tokens(&self, _: &str, _: &str) -> Option<u64> {
        None
    }
    fn supported_thinking_levels(&self, _: &str, _: &str) -> &[String] {
        &[]
    }
}
struct Planner;
impl ThinkingPlanner for Planner {
    fn plan(
        &self,
        _: &str,
        _: &Value,
        _: &dyn ModelCaps,
    ) -> Option<busbar_translator::gemini::ThinkingPlan> {
        None
    }
}
fn translate(body: Value) -> Value {
    let caps = Caps;
    let planner = Planner;
    let context = GeminiContext {
        stores: &NoStores,
        caps: &caps,
        thinking: &planner,
        session_id: "s",
        api_key_id: "k",
    };
    translate_openai_to_gemini(&body, &context).unwrap()
}
fn contains_key(value: &Value, key: &str) -> bool {
    match value {
        Value::Object(object) => object
            .iter()
            .any(|(name, child)| name == key || contains_key(child, key)),
        Value::Array(items) => items.iter().any(|item| contains_key(item, key)),
        _ => false,
    }
}

#[test]
fn test_clean_parameters_schema_any_of_const() {
    let clean = clean_parameters_schema(
        &json!({"type":"object","properties":{"value":{"anyOf":[{"type":"string","const":"A"},{"type":"null"}]}}}),
    );
    assert!(!contains_key(&clean, "const"), "{clean}");
}

#[test]
fn test_clean_parameters_schema_one_of_const() {
    let clean = clean_parameters_schema(
        &json!({"type":"object","properties":{"value":{"oneOf":[{"type":"string","const":"X"},{"type":"null"}]}}}),
    );
    assert!(!contains_key(&clean, "const"), "{clean}");
}

#[test]
fn test_clean_parameters_schema_parses_string_int_constraints() {
    let clean = clean_parameters_schema(
        &json!({"type":"object","properties":{"name":{"type":"string","minLength":"1"},"grid":{"type":"array","minItems":"2","maxItems":"5","items":{"type":"integer"}},"count":{"type":"integer","minimum":"0","maximum":"100"}},"anyOf":[{"type":"object","maxLength":"5"}]}),
    );
    assert_eq!(clean["properties"]["name"]["minLength"], 1);
    assert_eq!(clean["properties"]["grid"]["minItems"], 2);
    assert_eq!(clean["properties"]["grid"]["maxItems"], 5);
    assert_eq!(clean["properties"]["count"]["minimum"], 0);
    assert_eq!(clean["properties"]["count"]["maximum"], 100);
    assert_eq!(clean["maxLength"], 5);
}

#[test]
fn test_clean_parameters_schema_strips_non_integer_constraints() {
    let clean = clean_parameters_schema(
        &json!({"type":"number","exclusiveMinimum":"1","exclusiveMaximum":"2","format":"date","multipleOf":"5"}),
    );
    for key in [
        "exclusiveMinimum",
        "exclusiveMaximum",
        "format",
        "multipleOf",
    ] {
        assert!(clean.get(key).is_none(), "{clean}");
    }
}

#[test]
fn test_clean_parameters_schema_filters_empty_strings_from_enum() {
    let clean = clean_parameters_schema(&json!({"type":"string","enum":["","foo","","bar"]}));
    assert_eq!(clean["enum"], json!(["foo", "bar"]));
    let empty = clean_parameters_schema(&json!({"type":"string","enum":["", "", ""]}));
    assert!(empty.get("enum").is_none());
    let flattened =
        clean_parameters_schema(&json!({"enum":["","foo"],"anyOf":[{"enum":["","baz"]}]}));
    assert_eq!(flattened["enum"], json!(["baz"]));
    let converted = clean_parameters_schema(&json!({"type":"string","enum":[1,"","0",""]}));
    assert_eq!(converted["enum"], json!(["1", "0"]));
}

#[test]
fn test_clean_parameters_schema_enum_gets_string_type_when_missing() {
    let clean = clean_parameters_schema(&json!({"enum":["", "foo"]}));
    assert_eq!(clean["type"], "string");
    assert_eq!(clean["enum"], json!(["foo"]));
}

#[test]
fn test_clean_parameters_schema_strips_null_and_blank_enum_members() {
    let clean =
        clean_parameters_schema(&json!({"type":"string","enum":["open",null,"closed","   "]}));
    assert_eq!(clean["enum"], json!(["open", "closed"]));
    for enum_value in [json!([null, "", "  "]), json!([null, null])] {
        assert!(
            clean_parameters_schema(&json!({"type":"string","enum":enum_value}))
                .get("enum")
                .is_none()
        );
    }
    let flattened =
        clean_parameters_schema(&json!({"enum":["x",null],"anyOf":[{"enum":[null,"y"]}]}));
    assert_eq!(flattened["enum"], json!(["y"]));
}

#[test]
fn test_clean_parameters_schema_drops_keywords_proto_does_not_define() {
    for key in [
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
    ] {
        let clean = clean_parameters_schema(
            &json!({"type":"object","properties":{"a":{"type":"string"}},(key):"value"}),
        );
        assert!(clean.get(key).is_none(), "{key} survived: {clean}");
        assert!(
            clean.get("properties").is_some(),
            "defined keyword lost: {clean}"
        );
    }
}

#[test]
fn test_clean_parameters_schema_keeps_defined_keywords() {
    let clean = clean_parameters_schema(
        &json!({"type":"object","description":"kept","properties":{"n":{"type":"integer","minimum":0,"maximum":10},"s":{"type":"string","pattern":"^a","enum":["a","b"]}},"required":["n"]}),
    );
    for key in ["type", "description", "properties", "required"] {
        assert!(clean.get(key).is_some(), "{key} missing: {clean}");
    }
    assert_eq!(clean["properties"]["n"]["minimum"], 0);
    assert_eq!(clean["properties"]["n"]["maximum"], 10);
}

#[test]
fn test_clean_parameters_schema_preserves_keyword_named_parameters() {
    for name in [
        "title",
        "default",
        "const",
        "x-custom",
        "format",
        "pattern",
        "required",
        "properties",
        "items",
        "enum",
        "example",
        "examples",
        "description",
    ] {
        let clean = clean_parameters_schema(
            &json!({"type":"object","properties":{(name):{"type":"string","description":"d"},"keep":{"type":"string"}},"required":[name,"keep"]}),
        );
        assert!(clean["properties"].get(name).is_some(), "{name}: {clean}");
        assert!(clean["properties"].get("keep").is_some(), "{name}: {clean}");
        assert!(
            clean["required"].as_array().unwrap().contains(&json!(name)),
            "{name}: {clean}"
        );
    }
}

#[test]
fn test_clean_parameters_schema_does_not_treat_properties_map_as_schema() {
    for schema in [
        json!({"type":"object","properties":{"properties":{"type":"object","properties":{"a":{"type":"string"}},"required":["a"]}}}),
        json!({"type":"object","properties":{"query":{"type":"string"},"properties":{"type":"object","properties":{"a":{"type":"string"}}}}}),
        json!({"type":"object","properties":{"outer":{"type":"object","properties":{"properties":{"type":"object","properties":{"a":{"type":"string"}}}}}}}),
        json!({"type":"object","properties":{"list":{"type":"array","items":{"type":"object","properties":{"properties":{"type":"object","properties":{"a":{"type":"string"}}}}}}}}),
        json!({"type":"object","properties":{"mode":{"anyOf":[{"type":"object","properties":{"properties":{"type":"string"}}},{"type":"null"}]}}}),
    ] {
        let clean = clean_parameters_schema(&schema);
        assert!(clean.get("type").is_some(), "{clean}");
        assert!(
            contains_key(&clean, "properties"),
            "parameter lost: {clean}"
        );
    }
}

#[test]
fn test_clean_parameters_schema_does_not_convert_const_parameter_to_enum() {
    let clean = clean_parameters_schema(
        &json!({"type":"object","properties":{"const":{"type":"string"}},"required":["const"]}),
    );
    assert_eq!(clean["properties"]["const"]["type"], "string");
    assert!(clean["properties"]["const"].get("enum").is_none());
}

#[test]
fn test_clean_gemini_schema_property_names_survive_non_schema_values() {
    for name in ["type", "required", "items", "properties", "x-option"] {
        for shape in [
            json!({"type":"string"}),
            json!(true),
            Value::Null,
            json!("s"),
        ] {
            let clean = clean_parameters_schema(
                &json!({"type":"object","properties":{(name):shape},"required":[name]}),
            );
            assert!(clean["properties"].get(name).is_some(), "{name}: {clean}");
            assert_eq!(clean["required"], json!([name]));
        }
    }
}

#[test]
fn test_clean_gemini_schema_property_names_in_required_list() {
    let clean = clean_parameters_schema(
        &json!({"type":"object","unknownKeyword":true,"properties":{"type":{"type":"string"},"required":{"type":"string"},"items":{"type":"integer"},"properties":{"type":"boolean"},"x-option":{"type":"string"}},"required":["type","required","items","properties","x-option","missing","items"]}),
    );
    assert_eq!(
        clean["required"],
        json!(["type", "required", "items", "properties", "x-option"])
    );
    for name in ["type", "required", "items", "properties", "x-option"] {
        assert!(clean["properties"].get(name).is_some(), "{clean}");
    }
}

#[test]
fn test_clean_gemini_schema_property_names_nested_mcp() {
    let clean = clean_parameters_schema(
        &json!({"type":"object","properties":{"requestedSchema":{"type":"object","properties":{"required":{"type":"array","items":{"type":"string","unknownKeyword":true}}},"required":["required","missing"]}}}),
    );
    assert_eq!(
        clean["properties"]["requestedSchema"]["properties"]["required"]["type"],
        "array"
    );
    assert!(
        clean["properties"]["requestedSchema"]["properties"]["required"]["items"]
            .get("unknownKeyword")
            .is_none()
    );
    assert_eq!(
        clean["properties"]["requestedSchema"]["required"],
        json!(["required"])
    );
}

#[test]
fn test_clean_parameters_schema_nested_array_items() {
    let cases = [
        (
            json!({"type":"object","properties":{"query":{"type":"object","properties":{"where":{"type":"array","items":{"type":"array","items":{}}}}}}}),
            "/properties/query/properties/where/items/items",
            "string",
        ),
        (
            json!({"type":"object","properties":{"grid":{"type":"array","items":{"items":{"type":"number"}}}}}),
            "/properties/grid/items",
            "array",
        ),
        (
            json!({"type":"object","properties":{"rows":{"type":"array","items":{"properties":{"cell":{"type":"string"}}}}}}),
            "/properties/rows/items",
            "object",
        ),
        (
            json!({"type":"object","properties":{"tags":{"type":"array","items":{"title":"Tag","default":"x","description":"keep me"}}}}),
            "/properties/tags/items",
            "string",
        ),
        (
            json!({"type":"array","items":{"type":"array","items":{"type":"array","items":{}}}}),
            "/items/items/items",
            "string",
        ),
        (
            json!({"type":"object","properties":{"flags":{"type":"array"}}}),
            "/properties/flags/items",
            "string",
        ),
        (
            json!({"type":"array","items":[{}, {"type":"number"}]}),
            "/items",
            "number",
        ),
        (json!({"type":"array","items":[{},{}]}), "/items", "string"),
        (
            json!({"type":"array","items":{"type":"array","items":[{}, {"items":{"type":"boolean"}}]}}),
            "/items/items",
            "array",
        ),
        (json!({"type":"array","items":true}), "/items", "string"),
        (
            json!({"type":"array","items":{"type":"array","items":{"type":"string","description":"keep me"}}}),
            "/items/items",
            "string",
        ),
        (
            json!({"type":"object","properties":{"choices":{"type":"array","items":{"anyOf":[{"enum":["a","b"]},{"type":"number"}]}}}}),
            "/properties/choices/items",
            "string",
        ),
        (
            json!({"type":"object","properties":{"matrix":{"type":"array","items":{"anyOf":[{"items":{"type":"string"}},{"type":"string"}]}}}}),
            "/properties/matrix/items",
            "array",
        ),
        (
            json!({"type":"object","properties":{"grid":{"type":"array","items":{"type":"array","items":{"oneOf":[{"enum":["x","y"]},{"type":"integer"}]}}}}}),
            "/properties/grid/items/items",
            "string",
        ),
    ];
    for (schema, path, expected) in cases {
        let clean = clean_parameters_schema(&schema);
        assert_eq!(
            clean
                .pointer(path)
                .and_then(Value::as_object)
                .and_then(|item| item.get("type"))
                .and_then(Value::as_str),
            Some(expected),
            "{path}: {clean}"
        );
    }
}

#[test]
fn test_sanitize_open_ai_tools_nested_array_items() {
    let out = translate(
        json!({"model":"gemini-3.5-flash","messages":[{"role":"user","content":"hi"}],"tools":[{"type":"function","function":{"name":"run_query","parameters":{"type":"object","properties":{"query":{"type":"object","properties":{"where":{"type":"array","items":{"type":"array","items":{}}}}}}}}}]}),
    );
    assert_eq!(
        out["tools"][0]["functionDeclarations"][0]["name"],
        "run_query"
    );
    assert_eq!(
        out["tools"][0]["functionDeclarations"][0]["parameters"]["properties"]["query"]["properties"]
            ["where"]["items"]["items"]["type"],
        "string"
    );
}

#[test]
fn test_clean_parameters_schema_strips_tuple_keywords() {
    let cases = [
        json!({"type":"array","items":{"type":"string"},"description":"keep me","additionalItems":{"type":"integer"}}),
        json!({"type":"array","items":{"type":"string"},"description":"keep me","additionalItems":null}),
        json!({"type":"array","items":{"type":"string"},"description":"keep me","additionalItems":false}),
        json!({"type":"array","items":{"type":"string"},"description":"keep me","additionalItems":true}),
        json!({"type":"array","items":{"type":"string"},"description":"keep me","additionalItems":[{"type":"integer"}]}),
        json!({"type":"object","properties":{"v":{"anyOf":[{"type":"array","items":{"type":"string"},"additionalItems":{"type":"integer"}}]}}}),
        json!({"type":"array","description":"keep me","prefixItems":[{"type":"string"},{"type":"number"}]}),
        json!({"type":"array","items":{"type":"number"},"description":"keep me","prefixItems":[{"type":"string"}]}),
        json!({"type":"object","properties":{"pair":{"type":"array","prefixItems":[{"type":"array","items":{"type":"string"},"additionalItems":{"type":"integer"}},{"type":"number"}]}}}),
    ];
    for schema in cases {
        let clean = clean_parameters_schema(&schema);
        assert!(!contains_key(&clean, "additionalItems"), "{clean}");
        assert!(!contains_key(&clean, "prefixItems"), "{clean}");
    }
    let first = clean_parameters_schema(
        &json!({"type":"array","description":"keep me","prefixItems":[{"type":"string"},{"type":"number"}]}),
    );
    assert_eq!(first["items"]["type"], "string");
    let existing = clean_parameters_schema(
        &json!({"type":"array","items":{"type":"number"},"prefixItems":[{"type":"string"}]}),
    );
    assert_eq!(existing["items"]["type"], "number");
}

#[test]
fn test_sanitize_open_ai_tools_strips_additional_items() {
    use busbar_translator::shared::schema::sanitize_openai_tools;

    let body = json!({
        "model":"gemini-3.5-flash",
        "tools":[{"type":"function","function":{
            "name":"write_rows", "description":"keep me",
            "parameters":{
                "type":"object",
                "properties":{"rows":{"type":"array","items":{"type":"object","properties":{"values":{"type":"array","items":{"type":"string"},"additionalItems":false}}}}},
                "additionalItems":false
            }
        }}]
    });
    let sanitized: Value =
        serde_json::from_slice(&sanitize_openai_tools(body.to_string().as_bytes()).unwrap())
            .unwrap();
    assert!(!contains_key(&sanitized, "additionalItems"), "{sanitized}");
    assert_eq!(sanitized["tools"][0]["function"]["name"], "write_rows");
    assert_eq!(sanitized["tools"][0]["function"]["description"], "keep me");
    assert_eq!(
        sanitized.pointer(
            "/tools/0/function/parameters/properties/rows/items/properties/values/items/type"
        ),
        Some(&json!("string"))
    );
}

#[test]
fn test_translate_open_ai_to_gemini_strips_mcp_annotation_keywords() {
    let schema = json!({"type":"object","properties":{"name":{"type":"string","markdownDescription":"The setting name","doNotSuggest":false,"suggestSortText":"aaa"},"shape":{"type":"object","errorMessage":"bad shape","errorMessages":{"name":"must be set"},"minProperties":1,"maxProperties":9,"properties":{"retries":{"type":"integer","errorMessage":"must be >= 0"}}}},"required":["name"]});
    let out = translate(
        json!({"model":"gemini-3.5-flash","messages":[{"role":"user","content":"validate"}],"tools":[{"type":"function","function":{"name":"validate_config","description":"Check a config file","parameters":schema}}]}),
    );
    for keyword in [
        "errorMessage",
        "errorMessages",
        "markdownDescription",
        "doNotSuggest",
        "suggestSortText",
        "minProperties",
        "maxProperties",
    ] {
        assert!(!contains_key(&out, keyword), "{keyword}: {out}");
    }
    assert_eq!(
        out["tools"][0]["functionDeclarations"][0]["name"],
        "validate_config"
    );
    for keyword_name in ["name", "shape", "retries", "required"] {
        assert!(
            contains_key(
                &out["tools"][0]["functionDeclarations"][0]["parameters"],
                keyword_name
            ),
            "{keyword_name}: {out}"
        );
    }
}

#[test]
fn test_translate_open_ai_to_gemini_strips_tilde_optional() {
    let schema = json!({
        "type":"object", "~optional":true,
        "properties":{
            "query":{"type":"string","description":"Search query","optional":true,"~optional":true},
            "options":{"type":"object","~optional":true,"properties":{
                "tags":{"type":"array","~optional":true,"items":{"type":"object","~optional":true,"properties":{
                    "key":{"type":"string","~optional":false},"val":{"type":"string","~optional":true}
                }}}
            }}
        },
        "required":["query"]
    });
    let out = translate(
        json!({"model":"gemini-3.5-flash","messages":[{"role":"user","content":"search"}],"tools":[{"type":"function","function":{"name":"search","description":"Search codebase","parameters":schema}}]}),
    );
    assert!(!contains_key(&out, "~optional"), "{out}");
    assert!(!contains_key(&out, "optional"), "{out}");
    for name in ["query", "options", "tags", "key", "val", "required"] {
        assert!(
            contains_key(
                &out["tools"][0]["functionDeclarations"][0]["parameters"],
                name
            ),
            "{name}: {out}"
        );
    }
}
