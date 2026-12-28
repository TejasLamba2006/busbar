use busbar_translator::shared::openai_filter::{FilterOptions, filter_openai_format};
use serde_json::json;

// go: internal/translator/openai_filter_flatten_test.go::TestFilterToOpenAIFormatFlattenContent
#[test]
fn test_filter_to_openai_format_flatten_content() {
    let source = || {
        json!({"messages":[
            {"role":"user","content":[
                {"type":"text","text":"Hello "},
                {"type":"image_url","image_url":{"url":"https://example.com/pic.png"}},
                {"type":"text","text":"world!"}
            ]},
            {"role":"assistant","content":[
                {"type":"text","text":"Answer part 1. "},
                {"type":"input_audio","input_audio":{"data":"audio"}},
                {"type":"text","text":"Answer part 2."}
            ]}
        ]})
    };

    let mut flattened = source();
    filter_openai_format(
        &mut flattened,
        FilterOptions {
            flatten_content: true,
            ..FilterOptions::default()
        },
    )
    .unwrap();
    assert_eq!(flattened["messages"].as_array().unwrap().len(), 2);
    assert_eq!(flattened["messages"][0]["content"], "Hello world!");
    assert_eq!(
        flattened["messages"][1]["content"],
        "Answer part 1. Answer part 2."
    );

    let mut untouched = source();
    filter_openai_format(&mut untouched, FilterOptions::default()).unwrap();
    assert_eq!(
        untouched["messages"][0]["content"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        untouched["messages"][1]["content"]
            .as_array()
            .unwrap()
            .len(),
        3
    );

    let mut json_input = json!({"messages":[{"role":"user","content":[
        {"type":"text","text":"foo "},
        {"type":"image_url","image_url":{"url":"x"}},
        {"type":"text","text":"bar"}
    ]}]});
    filter_openai_format(
        &mut json_input,
        FilterOptions {
            flatten_content: true,
            ..FilterOptions::default()
        },
    )
    .unwrap();
    let encoded = serde_json::to_vec(&json_input).unwrap();
    let decoded: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(decoded["messages"][0]["content"], "foo bar");
}
