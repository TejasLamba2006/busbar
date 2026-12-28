use super::models_list::{
    CopilotCapabilities, CopilotEndpoint, CopilotEntry, CopilotPolicy, copilot_entry_is_routable,
    copilot_token_from_data, parse_copilot_catalog,
};

// go: internal/handlers/dashboard/github_catalog_test.go::TestIsRoutableCopilotChatModel
#[test]
fn copilot_catalog_routability_matches_go() {
    let item =
        |id: &str, kind: Option<&str>, policy: Option<&str>, endpoints: Vec<&str>| CopilotEntry {
            id: Some(id.into()),
            model: None,
            name: None,
            capabilities: kind.map(|kind| CopilotCapabilities {
                r#type: Some(kind.into()),
                family: None,
            }),
            supported_endpoints: (!endpoints.is_empty()).then(|| {
                endpoints
                    .into_iter()
                    .map(|endpoint| CopilotEndpoint {
                        endpoint: endpoint.into(),
                    })
                    .collect()
            }),
            policy: policy.map(|state| CopilotPolicy {
                state: Some(state.into()),
            }),
        };
    for (entry, want) in [
        (item("gpt-5", Some("chat"), Some("enabled"), vec![]), true),
        (
            item("gpt-5", Some("chat"), Some(" disabled "), vec![]),
            false,
        ),
        (item("gpt-5", Some("chat"), None, vec![]), true),
        (
            item("text-embed-3", Some("embeddings"), None, vec![]),
            false,
        ),
        (item("", Some("chat"), None, vec![]), false),
        (item("legacy", None, None, vec!["/chat/completions"]), true),
        (item("legacy", None, None, vec!["/embeddings"]), false),
    ] {
        assert_eq!(copilot_entry_is_routable(&entry), want);
    }
}

// go: internal/handlers/dashboard/github_catalog_test.go::TestParseCopilotCatalog
#[test]
fn copilot_catalog_filters_sorts_and_carries_name() {
    let raw = br#"{"data":[{"id":"gpt-5","name":"GPT 5","capabilities":{"type":"chat","family":"reasoning"},"policy":{"state":"enabled"}},{"id":"gpt-4","capabilities":{"type":"chat"},"policy":{"state":"disabled"}},{"id":"text-embed-3","capabilities":{"type":"embeddings"},"policy":{"state":"enabled"}},{"id":"o3-mini","supported_endpoints":[{"endpoint":"/chat/completions"}]},{"id":"empty-entry"}]}"#;
    let models = parse_copilot_catalog(raw);
    let ids = models
        .iter()
        .map(|model| model.id.as_deref().or(model.model.as_deref()).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(ids, ["gpt-5", "o3-mini"]);
    assert_eq!(models[0].name.as_deref(), Some("GPT 5"));
    assert_eq!(
        models[0].capabilities.as_ref().unwrap().family.as_deref(),
        Some("reasoning")
    );
}

// go: internal/handlers/dashboard/github_catalog_test.go::TestParseCopilotCatalog_BareArray
#[test]
fn copilot_catalog_parses_bare_array() {
    let models = parse_copilot_catalog(
        br#"[{"id":"gpt-5","capabilities":{"type":"chat"},"policy":{"state":"enabled"}}]"#,
    );
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id.as_deref(), Some("gpt-5"));
}

// go: internal/handlers/dashboard/github_catalog_test.go::TestParseCopilotCatalog_Garbage
#[test]
fn copilot_catalog_garbage_returns_empty() {
    for raw in [b"".as_slice(), b"not json", b"[]"] {
        assert!(parse_copilot_catalog(raw).is_empty());
    }
}

// go: internal/handlers/dashboard/github_catalog_test.go::TestCopilotTokenFromData
#[test]
fn copilot_token_prefers_derived_token_then_falls_back() {
    for (data, want) in [
        (
            r#"{"accessToken":"gh-token","providerSpecificData":{"copilotToken":"copilot-bearer"}}"#,
            "copilot-bearer",
        ),
        (r#"{"accessToken":"gh-token"}"#, "gh-token"),
        (r#"{"apiKey":"sk-x"}"#, "sk-x"),
        ("", ""),
        ("{not json", ""),
    ] {
        let value = serde_json::from_str::<serde_json::Value>(data).unwrap_or_default();
        assert_eq!(copilot_token_from_data(&value).unwrap_or_default(), want);
    }
}
