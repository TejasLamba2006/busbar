mod common;
use common::fixture;
use busbar_chat::resolution::wire_model_for_node;

// go: internal/handlers/chat/node_wire_prefix_test.go::TestWireModelForNode
#[test]
fn node_wire_model_strips_only_its_own_prefix() {
    let cases = [
        (
            "openai-compatible-chat-bansos",
            "bansos/gpt-6-luna",
            "gpt-6-luna",
        ),
        ("openai-compatible-chat-bansos", "gpt-6-luna", "gpt-6-luna"),
        (
            "openai-compatible-chat-bansos",
            "other/gpt-6-luna",
            "other/gpt-6-luna",
        ),
        (
            "openai-compatible-chat-bansos",
            "bansosx/gpt-6-luna",
            "bansosx/gpt-6-luna",
        ),
        ("openai", "openai/gpt-4o", "openai/gpt-4o"),
        (
            "openai-compatible-chat-missing",
            "bansos/gpt-6-luna",
            "bansos/gpt-6-luna",
        ),
    ];
    for (provider, model, expected) in cases {
        let f = fixture();
        if provider == "openai-compatible-chat-bansos" {
            f.exec("INSERT INTO providerNodes(id,type,name,data,createdAt,updatedAt) VALUES(?1,'openai-compatible','Bansos',?2,'2026-07-18T00:00:00Z','2026-07-18T00:00:00Z')", vec![provider.into(), r#"{"prefix":"bansos","apiType":"chat"}"#.into()]);
        }
        let node = f.repo.get_provider_node_by_id(provider).unwrap().map(|node| {
            busbar_chat::attempt::NodeRoute {
                prefix: busbar_db::repo::ProviderNodeData::from_json(&node.data.to_string()).prefix,
                ..Default::default()
            }
        });
        assert_eq!(
            wire_model_for_node(provider, node.as_ref(), model),
            expected,
            "provider={provider} model={model}"
        );
    }
}
