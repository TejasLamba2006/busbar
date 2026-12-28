use busbar_translator::gemini::parts::normalize_contents_for_model;
use busbar_translator::gemini::{Content, FuncResp, FunctionCall, FunctionResponse, Part};
use serde_json::json;

fn user(text: &str) -> Content {
    Content {
        role: "user".into(),
        parts: vec![Part::text(text)],
    }
}
fn model(parts: Vec<Part>) -> Content {
    Content {
        role: "model".into(),
        parts,
    }
}
fn call(id: &str, name: &str) -> Part {
    Part {
        function_call: Some(FunctionCall {
            id: id.into(),
            name: name.into(),
            args: Default::default(),
        }),
        ..Part::default()
    }
}
fn response(id: &str, name: &str) -> Part {
    Part {
        function_response: Some(FunctionResponse {
            id: id.into(),
            name: name.into(),
            response: Some(FuncResp {
                result: json!("Continue."),
            }),
        }),
        ..Part::default()
    }
}

#[test]
fn test_normalize_gemini_contents_terminal_turn_guards() {
    let cases = [
        (
            "model text turn ending",
            vec![user("hi"), model(vec![Part::text("hello")])],
            vec![
                user("hi"),
                model(vec![Part::text("hello")]),
                user("Continue."),
            ],
        ),
        (
            "call answered with id",
            vec![user("run"), model(vec![call("call_1", "search")])],
            vec![
                user("run"),
                model(vec![call("call_1", "search")]),
                Content {
                    role: "user".into(),
                    parts: vec![response("call_1", "search")],
                },
            ],
        ),
        (
            "every call answered",
            vec![
                user("run"),
                model(vec![call("call_1", "fn_1"), call("call_2", "fn_2")]),
            ],
            vec![
                user("run"),
                model(vec![call("call_1", "fn_1"), call("call_2", "fn_2")]),
                Content {
                    role: "user".into(),
                    parts: vec![response("call_1", "fn_1"), response("call_2", "fn_2")],
                },
            ],
        ),
        (
            "text and call in one turn",
            vec![
                user("run"),
                model(vec![Part::text("Executing..."), call("call_3", "exec")]),
            ],
            vec![
                user("run"),
                model(vec![Part::text("Executing..."), call("call_3", "exec")]),
                Content {
                    role: "user".into(),
                    parts: vec![response("call_3", "exec")],
                },
            ],
        ),
        (
            "lone model gets both brackets",
            vec![model(vec![Part::text("prefill")])],
            vec![
                user("..."),
                model(vec![Part::text("prefill")]),
                user("Continue."),
            ],
        ),
        (
            "user terminal unchanged",
            vec![user("question")],
            vec![user("question")],
        ),
        (
            "nameless idless call fallback",
            vec![user("Go"), model(vec![call("", "")])],
            vec![
                user("Go"),
                model(vec![call("", "")]),
                Content {
                    role: "user".into(),
                    parts: vec![response("", "tool")],
                },
            ],
        ),
        (
            "adjacent model turns merge",
            vec![
                user("Prompt"),
                model(vec![Part::text("Part A")]),
                model(vec![Part::text("Part B")]),
            ],
            vec![
                user("Prompt"),
                model(vec![Part::text("Part A"), Part::text("Part B")]),
                user("Continue."),
            ],
        ),
        (
            "thought parts count as model turn",
            vec![
                user("Solve math"),
                model(vec![
                    Part {
                        text: "Let 2x = 4...".into(),
                        thought: Some(true),
                        ..Part::default()
                    },
                    Part {
                        thought_signature: "sig123".into(),
                        ..Part::default()
                    },
                ]),
            ],
            vec![
                user("Solve math"),
                model(vec![
                    Part {
                        text: "Let 2x = 4...".into(),
                        thought: Some(true),
                        ..Part::default()
                    },
                    Part {
                        thought_signature: "sig123".into(),
                        ..Part::default()
                    },
                ]),
                user("Continue."),
            ],
        ),
        ("empty stays empty", Vec::new(), Vec::new()),
    ];
    for (name, input, expected) in cases {
        assert_eq!(normalize_contents_for_model(input, ""), expected, "case: {name}");
    }
}
