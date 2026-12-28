use busbar_policy::models::{Combo, ComboModel};

// go: internal/models/combo_test.go::TestComboModel_UnmarshalJSON
#[test]
fn combo_model_unmarshal_json() {
    let cases = [
        (r#""openai/gpt-4o""#, "openai/gpt-4o", 1),
        (
            r#"{"model":"openai/gpt-4o","weight":3}"#,
            "openai/gpt-4o",
            3,
        ),
        (
            r#"{"model":"anthropic/claude-3-5-sonnet"}"#,
            "anthropic/claude-3-5-sonnet",
            1,
        ),
        (
            r#"{"model":"deepseek/chat","weight":0}"#,
            "deepseek/chat",
            0,
        ),
        (
            r#"{"fullModel":"openai/gpt-4o","weight":2}"#,
            "openai/gpt-4o",
            2,
        ),
        (r#"{"model":"m1","weight":-5}"#, "m1", 0),
        (r#"{"model":"m1","weight":9999}"#, "m1", 1000),
    ];

    for (input, model, weight) in cases {
        let got: ComboModel = serde_json::from_str(input).unwrap();
        assert_eq!(
            got,
            ComboModel {
                model: model.into(),
                weight
            }
        );
    }
}

// go: internal/models/combo_test.go::TestCombo_ParsedModels
#[test]
fn combo_parsed_models() {
    let combo = Combo {
        models: r#"[{"model":"fast","weight":3},"default",{"model":"disabled","weight":0}]"#.into(),
        ..Combo::default()
    };

    assert_eq!(
        combo.parsed_models(),
        [
            ComboModel {
                model: "fast".into(),
                weight: 3
            },
            ComboModel {
                model: "default".into(),
                weight: 1
            },
            ComboModel {
                model: "disabled".into(),
                weight: 0
            },
        ]
    );
}
