use busbar_translator::shared::sanitize::sanitize_tool_args;
use serde_json::Value;

#[test]
fn test_sanitize_tool_args() {
    let cases = [
        (
            "Read",
            r#"{"limit":3000,"offset":-10,"file_path":"test.txt","pages":"1-5"}"#,
            &["/limit=2000", "/offset=0"][..],
            &["/pages"][..],
        ),
        (
            "Read",
            r#"{"limit":150,"offset":20,"file_path":"doc.pdf","pages":"1-5"}"#,
            &["/pages=1-5"][..],
            &[][..],
        ),
        (
            "proxy_Read",
            r#"{"limit":999}"#,
            &["/limit=999"][..],
            &[][..],
        ),
        ("get_weather", r#"{"location":"Paris"}"#, &[][..], &[][..]),
        ("Read", "not-json", &[][..], &[][..]),
        ("Read", r#"{"limit":0}"#, &[][..], &["/limit"][..]),
        (
            "WebSearch",
            r#"{"q":"makanan favorit prabowo"}"#,
            &["/query=makanan favorit prabowo"][..],
            &[][..],
        ),
        (
            "search_web",
            r#"{"query":["makanan favorit prabowo"]}"#,
            &["/query=makanan favorit prabowo"][..],
            &[][..],
        ),
        (
            "Bash",
            r#"{"cmd":"ls -la"}"#,
            &["/command=ls -la"][..],
            &[][..],
        ),
        (
            "WebSearch",
            r#"{"queries":[{"q":"makanan favorit prabowo"}]}"#,
            &["/query=makanan favorit prabowo"][..],
            &[][..],
        ),
        (
            "web_search",
            r#"{"input":{"search_query":"makanan favorit prabowo"}}"#,
            &["/query=makanan favorit prabowo"][..],
            &[][..],
        ),
        (
            "Read",
            r#"{"path":"/tmp/code.go","thought":"reading file"}"#,
            &["/file_path=/tmp/code.go"][..],
            &["/path", "/thought"][..],
        ),
        (
            "Write",
            r#"{"filePath":"/tmp/main.go","contents":"package main","description":"saving file"}"#,
            &["/file_path=/tmp/main.go", "/content=package main"][..],
            &["/description"][..],
        ),
        (
            "Edit",
            r#"{"path":"/tmp/test.go","old_text":"foo","new_text":"bar","replaceAll":true,"explanation":"replace"}"#,
            &[
                "/file_path=/tmp/test.go",
                "/old_string=foo",
                "/new_string=bar",
                "/replace_all=true",
            ][..],
            &["/explanation"][..],
        ),
        (
            "Grep",
            r#"{"query":"func Test","dir":"/workspace","n":true}"#,
            &["/pattern=func Test", "/path=/workspace"][..],
            &["/n"][..],
        ),
        (
            "Monitor",
            r#"{"command":"python3 script.py","ws":{"protocols":[],"url":"wss://localhost"}}"#,
            &["/command=python3 script.py"][..],
            &["/ws"][..],
        ),
        (
            "Skill",
            r#"{"name":"impeccable","args":"init"}"#,
            &["/skill=impeccable"][..],
            &["/name"][..],
        ),
        (
            "Agent",
            r#"{"model":"sonnet","prompt":"Task 1: review độc lập read-only publication for PR #101"}"#,
            &[
                "/prompt=Task 1: review độc lập read-only publication for PR #101",
                "/description=Task 1: review độc lập",
            ][..],
            &[][..],
        ),
        (
            "Agent_ide",
            r#"{"task":"do work","summary":"my summary"}"#,
            &["/prompt=do work", "/description=my summary"][..],
            &["/task"][..],
        ),
    ];
    for (tool, raw, expected, absent) in cases {
        let output = sanitize_tool_args(tool, raw);
        if tool == "get_weather" || raw == "not-json" {
            assert_eq!(output, raw);
            continue;
        }
        let parsed: Value = serde_json::from_str(&output)
            .unwrap_or_else(|error| panic!("{tool}: {output}: {error}"));
        for path_value in expected {
            let (path, value) = path_value
                .split_once('=')
                .unwrap_or_else(|| panic!("bad assertion: {path_value}"));
            let pointer = path;
            let actual = parsed
                .pointer(pointer)
                .unwrap_or_else(|| panic!("{tool}: missing {pointer} in {parsed}"));
            if value == "true" {
                assert_eq!(actual, true);
            } else if let Ok(number) = value.parse::<i64>() {
                assert_eq!(actual, number);
            } else {
                assert_eq!(actual, value);
            }
        }
        for path in absent {
            let pointer = path;
            assert!(
                parsed.pointer(pointer).is_none(),
                "{tool}: unexpected {pointer} in {parsed}"
            );
        }
    }
}

#[test]
fn test_is_valid_pdf_pages_arg() {
    for (path, pages, expected) in [
        ("doc.pdf", "1-5", true),
        ("doc.pdf", "1", true),
        ("doc.pdf", "", false),
        ("", "1-5", false),
        ("doc.txt", "1-5", false),
        ("doc.pdf", "abc", false),
        ("doc.PDF", "1-5", true),
    ] {
        let args: Value = serde_json::from_str(&sanitize_tool_args(
            "Read",
            &format!("{{\"file_path\":{path:?},\"pages\":{pages:?}}}"),
        ))
        .unwrap();
        assert_eq!(
            args.get("pages").is_some(),
            expected,
            "{path}, {pages}: {args}"
        );
    }
}
