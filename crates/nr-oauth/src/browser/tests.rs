use super::cookies::normalize_cookie_header_input;

#[test]
fn normalize_cookie_header_input_accepts_cookie_editor_json() {
    assert_eq!(
        normalize_cookie_header_input(r#"Bearer cookie: [{"name":"sid","value":"a=b"}]"#)
            .expect("cookie export"),
        "sid=a=b"
    );
    assert_eq!(
        normalize_cookie_header_input("SID=a=b").expect("header"),
        "SID=a=b"
    );
    assert!(normalize_cookie_header_input(r#"["sid=a"]"#).is_err());
}
