//! Go `live_catalog_claude_test.go`: the Claude Code OAuth lane lists models with a bearer and the
//! oauth beta header; the x-api-key `anthropic` lane keeps its own wire contract.

use busbar_chat::live_catalog::{Endpoints, resolve};

use crate::{Answer, conn, fixture_with, upstream};

fn anthropic_endpoint(url: &str) -> Endpoints {
    Endpoints {
        anthropic: Some(url.to_owned()),
        ..Endpoints::default()
    }
}

// go: internal/handlers/chat/live_catalog_claude_test.go::TestFetchClaudeLiveCatalog_OAuthBearer
#[tokio::test]
async fn claude_oauth_lane_sends_a_bearer_and_the_oauth_beta() {
    let up = upstream(|_, _| {
        Answer::json(
            r#"{"data":[
            {"id":"claude-opus-5","display_name":"Claude Opus 5"},
            {"id":"claude-haiku-4-5","display_name":"Claude Haiku 4.5"},
            {"id":"claude-fable-5"}
        ]}"#,
        )
    })
    .await;
    let fixture = fixture_with(anthropic_endpoint(&up.url));
    let row = conn("conn-claude", "claude", r#"{"accessToken":"sk-ant-oat-token"}"#);
    let got = resolve(&fixture.state, &row, "claude").await.expect("the three feed entries");

    let seen = up.last();
    assert_eq!(seen.header("authorization"), "Bearer sk-ant-oat-token");
    assert_eq!(seen.header("anthropic-beta"), "oauth-2025-04-20");
    assert_eq!(seen.header("anthropic-version"), "2023-06-01");
    assert_eq!(seen.header("x-api-key"), "", "x-api-key present on the OAuth lane");
    assert_eq!(
        got.iter().map(|model| model.id.as_str()).collect::<Vec<_>>(),
        ["claude-opus-5", "claude-haiku-4-5", "claude-fable-5"]
    );
}

// go: internal/handlers/chat/live_catalog_claude_test.go::TestFetchClaudeLiveCatalog_NoToken
#[tokio::test]
async fn claude_without_a_token_keeps_the_static_registry() {
    let up = upstream(|_, _| Answer::json(r#"{"data":[{"id":"claude-opus-5"}]}"#)).await;
    let fixture = fixture_with(anthropic_endpoint(&up.url));
    let row = conn("conn-claude", "claude", "{}");
    assert!(resolve(&fixture.state, &row, "claude").await.is_none());
    assert_eq!(up.hits(), 0, "no credential, nothing to ask with");
}

// go: internal/handlers/chat/live_catalog_claude_test.go::TestFetchAnthropicLiveCatalog_NoOAuthBeta
#[tokio::test]
async fn anthropic_api_key_lane_carries_no_oauth_beta() {
    let up = upstream(|_, _| Answer::json(r#"{"data":[{"id":"claude-opus-5"}]}"#)).await;
    let fixture = fixture_with(anthropic_endpoint(&up.url));
    let row = conn("conn-anthropic", "anthropic", r#"{"apiKey":"sk-ant-api"}"#);
    let got = resolve(&fixture.state, &row, "anthropic").await.expect("one entry");

    let seen = up.last();
    assert_eq!(seen.header("anthropic-beta"), "", "the api-key lane must not carry the OAuth beta");
    assert_eq!(seen.header("x-api-key"), "sk-ant-api");
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].id, "claude-opus-5");
}
