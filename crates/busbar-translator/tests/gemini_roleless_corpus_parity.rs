use busbar_translator::gemini::parts::normalize_contents_for_model;
use busbar_translator::gemini::{Content, Part};

fn user(parts: Vec<Part>) -> Content {
    Content {
        role: "user".into(),
        parts,
    }
}
fn model(parts: Vec<Part>) -> Content {
    Content {
        role: "model".into(),
        parts,
    }
}

#[test]
fn test_normalize_gemini_contents_for_model_roleless_content_defaults_to_user() {
    let cases = [
        (
            vec![
                user(vec![Part::text("question")]),
                Content {
                    role: String::new(),
                    parts: vec![Part::text("subagent reply")],
                },
            ],
            vec![user(vec![
                Part::text("question"),
                Part::text("subagent reply"),
            ])],
        ),
        (
            vec![
                user(vec![Part::text("question")]),
                Content {
                    role: "  \t ".into(),
                    parts: vec![Part::text("agent_message")],
                },
                model(vec![Part::text("answer")]),
            ],
            vec![
                user(vec![Part::text("question"), Part::text("agent_message")]),
                model(vec![Part::text("answer")]),
                user(vec![Part::text("Continue.")]),
            ],
        ),
        (
            vec![
                user(vec![Part::text("question")]),
                Content {
                    role: String::new(),
                    parts: vec![Part::default()],
                },
                Content {
                    role: String::new(),
                    parts: vec![],
                },
            ],
            vec![user(vec![Part::text("question")])],
        ),
        (
            vec![
                user(vec![Part::text("one")]),
                model(vec![Part::text("two")]),
                user(vec![Part::text("three")]),
            ],
            vec![
                user(vec![Part::text("one")]),
                model(vec![Part::text("two")]),
                user(vec![Part::text("three")]),
            ],
        ),
    ];
    for (input, expected) in cases {
        assert_eq!(normalize_contents_for_model(input, ""), expected);
    }
}
