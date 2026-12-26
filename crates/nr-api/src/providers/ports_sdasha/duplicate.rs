use serde_json::{Map, Value, json};

use crate::admin::test_support::test_state;
use crate::providers::duplicate::{
    ConnectionIdentity, find_duplicate_connection, identity_of, same_identity,
};

fn obj(value: Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap()
}

// go: internal/handlers/dashboard/duplicate_test.go::TestIdentityOf_GitHub
#[test]
fn identity_of_reads_the_provider_specific_account() {
    let cases = [
        (
            "github",
            json!({"providerSpecificData":{"githubUserId":"12345","githubLogin":"alice"}}),
            "githubUserId",
            "12345",
        ),
        (
            "github",
            json!({"providerSpecificData":{"githubLogin":"alice"}}),
            "githubLogin",
            "alice",
        ),
        (
            "antigravity",
            json!({"email":"user@gmail.com"}),
            "googleEmail",
            "user@gmail.com",
        ),
        (
            "codebuddy-intl",
            json!({"accessToken":"eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJ1c2VyLWQifQ.xxx"}),
            "jwtSubject",
            "user-d",
        ),
        ("openai", json!({"apiKey":"sk-..."}), "", ""),
    ];
    for (provider, data, kind, value) in cases {
        let got = identity_of(provider, &obj(data.clone()));
        assert_eq!((got.kind, got.value.as_str()), (kind, value), "{provider} {data}");
    }
}

// go: internal/handlers/dashboard/duplicate_test.go::TestSameIdentity
#[test]
fn same_identity_needs_matching_non_empty_kind_and_value() {
    let id = |kind, value: &str| ConnectionIdentity {
        kind,
        value: value.into(),
    };
    let a = id("jwtSubject", "user-1");
    assert!(same_identity(&a, &id("jwtSubject", "user-1")));
    assert!(!same_identity(&a, &id("jwtSubject", "user-2")));
    assert!(!same_identity(&a, &id("githubUserId", "user-1")));
    assert!(!same_identity(&a, &id("", "user-1")));
}

// go: internal/handlers/dashboard/duplicate_test.go::TestFindDuplicateConnection
#[test]
fn find_duplicate_connection_matches_the_first_row_with_the_same_subject() {
    let (_file, state) = test_state();
    for (id, name, token) in [
        ("conn-1", "Account A", "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJ1c2VyLWQifQ.xxx"),
        ("conn-2", "Account B", "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJ1c2VyLWQifQ.yyy"),
    ] {
        state
            .repo
            .create_provider_connection(
                id,
                "codebuddy-intl",
                "oauth",
                name,
                None,
                &obj(json!({"accessToken":token})),
            )
            .unwrap();
    }
    let incoming = obj(json!({"accessToken":"eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJ1c2VyLWQifQ.zzz"}));
    let (dup, kind) = find_duplicate_connection(&state, "codebuddy-intl", &incoming).unwrap();
    assert_eq!(dup.id, "conn-1");
    assert_eq!(kind, "jwtSubject");
}
