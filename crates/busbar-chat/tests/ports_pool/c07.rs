//! Batch of ported Go tests (busbar-chat-c07).

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use async_trait::async_trait;
use busbar_auth::token_refresh::{RefreshedToken, TokenRefresher};
use busbar_chat::connections::SelectCtx;
use busbar_chat::service::{RefreshMode, refresh_oauth_connection};
use busbar_core::Error;
use busbar_db::repo::{Obj, connection_oauth_lock_until};
use serde_json::{Map, Value, json};

use crate::common::{Fixture, Reply, call, chat, fixture, iso_in};

// ---- oauth_lock_test.go: the account park ----

/// A provider id no built-in refresher claims; the stub decides what the token endpoint answers.
const LOCK_PROVIDER: &str = "oauth-lock-test";

/// Go `oauthRefresherStub`: status 0 succeeds, anything else is the token endpoint's refusal.
struct Stub {
    status: u16,
    body: &'static str,
    calls: AtomicUsize,
}

fn stub(status: u16, body: &'static str) -> Arc<Stub> {
    Arc::new(Stub {
        status,
        body,
        calls: AtomicUsize::new(0),
    })
}

#[async_trait]
impl TokenRefresher for Stub {
    async fn refresh(
        &self,
        _provider: &str,
        _connection: &Map<String, Value>,
    ) -> Result<RefreshedToken, Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.status == 0 {
            return Ok(RefreshedToken {
                access_token: "fresh-token".into(),
                refresh_token: Some("fresh-refresh".into()),
                expires_at: Some(chrono::Utc::now().timestamp() + 3600),
                extra: Map::new(),
            });
        }
        Err(Error::Upstream {
            status: self.status,
            body: self.body.into(),
        })
    }
}

fn install(f: &mut Fixture, stub: &Arc<Stub>) {
    f.state = f.state.clone().with_token_refresher(stub.clone());
}

fn insert_oauth(f: &Fixture, id: &str, priority: i64) {
    let data = json!({
        "accessToken": "stale-token",
        "refreshToken": "revoked-grant",
        "expiresAt": iso_in(chrono::Duration::hours(-1)),
        "projectId": "project-1",
    });
    f.repo
        .create_provider_connection(
            id,
            LOCK_PROVIDER,
            "oauth",
            id,
            Some(priority),
            &serde_json::from_value::<Obj>(data).expect("connection data"),
        )
        .expect("insert connection");
}

fn data_of(f: &Fixture, id: &str) -> Value {
    serde_json::from_str(&f.connection_data(id)).expect("connection data")
}

fn parked(f: &Fixture, id: &str) -> bool {
    connection_oauth_lock_until(&f.connection_data(id)).is_some()
}

/// Go `forceRefreshOAuthToken`: the refreshed access token.
async fn force(f: &Fixture, id: &str) -> Result<String, Error> {
    let mode = RefreshMode::Forced {
        rejected_access_token: String::new(),
    };
    refresh_oauth_connection(&f.state, id, mode)
        .await
        .map(|row| access_of(&row.expect("row").data))
}

/// Go `refreshOAuthTokenIfExpired`.
async fn lazy(f: &Fixture, id: &str) -> Result<String, Error> {
    let mode = RefreshMode::Expired {
        lead_seconds: busbar_chat::service::CHAT_REFRESH_LEAD_SECONDS,
    };
    refresh_oauth_connection(&f.state, id, mode)
        .await
        .map(|row| access_of(&row.expect("row").data))
}

fn access_of(data: &str) -> String {
    serde_json::from_str::<Value>(data).expect("data")["accessToken"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

/// The refresh slots and attempt records are process-wide and keyed by connection id (Go resets
/// them per test): tests that share the `conn-broken` id take turns.
static BROKEN_TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Go `parkAccount`: a rejected refresh of `conn-broken`, with a healthy `conn-healthy` beside it.
async fn park_account(status: u16) -> (Fixture, Arc<Stub>, tokio::sync::MutexGuard<'static, ()>) {
    let turn = BROKEN_TURN.lock().await;
    let mut f = fixture();
    let rejecting = stub(status, "");
    install(&mut f, &rejecting);
    insert_oauth(&f, "conn-broken", 1);
    insert_oauth(&f, "conn-healthy", 2);
    force(&f, "conn-broken").await.expect_err("the rejected refresh reports an error");
    (f, rejecting, turn)
}

fn pick(f: &Fixture, pinned: &str, model: &str) -> Result<String, String> {
    f.state
        .get_best_connection(LOCK_PROVIDER, pinned, &[], model, &SelectCtx::default())
        .map(|selected| selected.conn.id)
        .map_err(|error| error.0)
}

// go: internal/handlers/chat/oauth_lock_test.go::TestRejectedOAuthRefreshSurfacesReauthRequired
#[tokio::test]
async fn a_revoked_grant_is_stamped_reauth_required_and_repaired_by_a_refresh() {
    let mut f = fixture();
    install(&mut f, &stub(401, ""));
    insert_oauth(&f, "conn-dead-oauth", 1);
    force(&f, "conn-dead-oauth").await.expect_err("the rejected refresh reports an error");
    let until = connection_oauth_lock_until(&f.connection_data("conn-dead-oauth")).expect("the account is parked");
    assert!(until > chrono::Utc::now(), "park until is not in the future");
    assert_eq!(data_of(&f, "conn-dead-oauth")["testStatus"], "reauth_required");
    install(&mut f, &stub(0, ""));
    assert_eq!(force(&f, "conn-dead-oauth").await.expect("refresh after repair"), "fresh-token");
    assert!(!parked(&f, "conn-dead-oauth"), "a successful refresh must release the park");
    assert!(data_of(&f, "conn-dead-oauth")["testStatus"].is_null());
}

// go: internal/handlers/chat/oauth_lock_test.go::TestRejectedOAuthRefreshParksAccount
#[tokio::test]
async fn only_a_rejected_grant_parks_the_account_on_either_refresh_path() {
    let _turn = BROKEN_TURN.lock().await;
    for forced in [true, false] {
        for (name, status, body, want_parked) in [
            ("revoked grant is parked", 401, "invalid_grant", true),
            ("400 invalid_grant is parked", 400, "invalid_grant", true),
            ("400 refresh_token_reused is parked", 400, "refresh_token_reused", true),
            ("invalid request is not parked", 400, "invalid_scope", false),
            ("token endpoint down is not parked", 500, "", false),
        ] {
            let mut f = fixture();
            install(&mut f, &stub(status, body));
            insert_oauth(&f, "conn-broken", 1);
            let outcome = if forced { force(&f, "conn-broken").await } else { lazy(&f, "conn-broken").await };
            assert!(outcome.is_err(), "forced={forced} {name}: the rejected refresh reports an error");
            assert_eq!(parked(&f, "conn-broken"), want_parked, "forced={forced} {name}");
        }
    }
}

// go: internal/handlers/chat/oauth_lock_test.go::TestParkedAccountIsSkippedByRouting
#[tokio::test]
async fn a_parked_account_is_never_handed_out_again() {
    for (name, pinned, model) in [("rotation", "", "model-1"), ("client pin", "conn-broken", "model-1"), ("request without a model", "", "")] {
        let (f, rejecting, _turn) = park_account(401).await;
        for _ in 0..3 { assert_ne!(pick(&f, pinned, model).unwrap_or_else(|error| panic!("{name}: {error}")), "conn-broken"); }
        assert_eq!(rejecting.calls.load(Ordering::SeqCst), 1);
    }
}

// go: internal/handlers/chat/oauth_lock_test.go::TestParkedAccountReturnsToRotationAfterCooldown
#[tokio::test]
async fn a_park_that_ran_out_returns_the_account_to_rotation() {
    let (f, _, _turn) = park_account(401).await;
    f.exec("UPDATE providerConnections SET data = json_set(data, '$.oauthLockedUntil', ?) WHERE id = 'conn-broken'", vec![iso_in(chrono::Duration::minutes(-1))]);
    assert_eq!(pick(&f, "", "model-1").expect("selection"), "conn-broken");
}

// go: internal/handlers/chat/oauth_lock_test.go::TestAllAccountsParkedReportsEarliestReset
#[tokio::test]
async fn all_accounts_parked_reports_the_earliest_reset() {
    let (f, _, _turn) = park_account(401).await;
    f.exec("DELETE FROM providerConnections WHERE id = 'conn-healthy'", vec![]);
    let error = pick(&f, "", "model-1").expect_err("every account is parked");
    let until = connection_oauth_lock_until(&f.connection_data("conn-broken")).expect("the connection carries a park").to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    assert!(error.contains("cooldown") && error.contains(&until), "error should name the earliest reset {until}, got: {error}");
}

// go: internal/handlers/chat/oauth_lock_test.go::TestUnreadableParkFailsOpen
#[tokio::test]
async fn an_unreadable_park_fails_open() {
    for (name, patch) in [("field missing", "json_remove(data, '$.oauthLockedUntil')"), ("field is null", "json_set(data, '$.oauthLockedUntil', NULL)"), ("field is not a timestamp", "json_set(data, '$.oauthLockedUntil', 'soon')"), ("field is the wrong type", "json_set(data, '$.oauthLockedUntil', 12345)"), ("no readable timestamp and no readable counter", "json_set(data, '$.oauthLockedUntil', 'soon', '$.oauthFailureCount', 'many')")] {
        let (f, _, _turn) = park_account(401).await;
        f.exec(&format!("UPDATE providerConnections SET data = {patch} WHERE id = 'conn-broken'"), vec![]);
        assert_eq!(pick(&f, "", "model-1").unwrap_or_else(|error| panic!("{name}: {error}")), "conn-broken", "{name}");
    }
}

// go: internal/handlers/chat/oauth_lock_test.go::TestSuccessfulRefreshReleasesThePark
#[tokio::test]
async fn a_successful_refresh_releases_the_park_and_resets_the_count() {
    let (mut f, _, _turn) = park_account(401).await;
    install(&mut f, &stub(0, ""));
    assert_eq!(force(&f, "conn-broken").await.expect("refresh after repair"), "fresh-token");
    assert!(!parked(&f, "conn-broken"));
    assert_eq!(f.repo.connection_oauth_failures("conn-broken"), 0);
}

// go: internal/handlers/chat/oauth_probe_test.go::TestProbeOAuthConnectionMatchesTheGeneralPath
#[test]
fn oauth_connection_fields_match_general_decode_shapes() {
    use busbar_providers::oauth::OAuthConnectionData;
    let cases = [
        (r#"{"provider":"gemini","accessToken":"at-1","refreshToken":"rt-1","expiresAt":"2030-01-01T00:00:00Z","projectId":"p-1"}"#, Some(("at-1","rt-1","2030-01-01T00:00:00Z","p-1"))),
        (r#"{"provider":"gemini"}"#, Some(("","","",""))), (r#"{}"#, Some(("","","",""))),
        (r#"{"accessToken":null,"refreshToken":null,"expiresAt":null,"projectId":null}"#, Some(("","","",""))),
        (r#"{"accessToken":"","refreshToken":"","expiresAt":"","projectId":""}"#, Some(("","","",""))),
        (r#"{"accessToken":"at-1","apiKey":"sk-live"}"#, Some(("at-1","","",""))),
        (r#"{"accessToken":"at-1","apiKey":""}"#, Some(("at-1","","",""))),
        (r#"{"accessToken":"at-1"}"#, Some(("at-1","","",""))),
        (r#"{"provider":"gemini","authType":"oauth","baseUrl":"https://example.invalid","quota":{"daily":1000},"catalog":[{"id":"m1"},{"id":"m2"}],"accessToken":"at-1","refreshToken":"rt-1"}"#, Some(("at-1","rt-1","",""))),
        (r#"{"accessToken":123,"refreshToken":"rt-1"}"#, Some(("","rt-1","",""))),
        (r#"{"projectId":{"id":"p"},"accessToken":"at-1"}"#, Some(("at-1","","",""))),
        (r#"{"expiresAt":true,"accessToken":"at-1"}"#, Some(("at-1","","",""))),
        (r#"{"apiKey":7,"accessToken":"at-1"}"#, Some(("at-1","","",""))),
        (r#"{"accessToken":"# ,None),("this is not json",None),("null",None),("[]",None),(r#""hello""#,None),
    ];
    for (raw,want) in cases {
        let got=serde_json::from_str::<Value>(raw).ok().and_then(|value|OAuthConnectionData::parse(&value)).map(|d|(d.access_token,d.refresh_token,d.expires_at,d.project_id));
        assert_eq!(got,want.map(|(a,b,c,d)|(a.into(),b.into(),c.into(),d.into())),"{raw}");
    }
}

// go: internal/handlers/chat/oauth_probe_test.go::TestProbeOAuthConnectionReadsTheStoredMemberNames
#[test]
fn oauth_stored_member_names_are_read() {
    let value:Value=serde_json::from_str(r#"{"accessToken":"at","refreshToken":"rt","expiresAt":"2030-01-01T00:00:00Z","projectId":"p"}"#).unwrap();
    let got=busbar_providers::oauth::OAuthConnectionData::parse(&value).unwrap();
    assert_eq!(got,busbar_providers::oauth::OAuthConnectionData{access_token:"at".into(),refresh_token:"rt".into(),expires_at:"2030-01-01T00:00:00Z".into(),project_id:"p".into()});
}

// go: internal/handlers/chat/opencode_go_borrow_test.go::TestBorrowZenKeyForGo
#[test]
fn opencode_go_borrows_zen_key() {
    let f=fixture();f.insert_conn("opencode-zen","c07-zen-key",1,r#"{"apiKey":"sk-zen-borrowed"}"#);
    let selected=f.state.get_best_connection("opencode-go","",&[],"glm-5.2",&SelectCtx::default()).unwrap();
    assert_eq!(selected.conn.id,"c07-zen-key");assert_eq!(selected.conn.provider,"opencode-go");
    let data:Value=serde_json::from_str(&selected.conn.data).unwrap();assert_eq!(data["apiKey"],"sk-zen-borrowed");assert_eq!(data.as_object().unwrap().len(),1);
}

// go: internal/handlers/chat/opencode_go_borrow_test.go::TestBorrowZenKeyForGo_NoZenConnection
#[test]
fn opencode_go_without_zen_connection_errors() {
    let f=fixture();let error=f.state.borrow_zen_key_for_go(&[],"glm-5.2",&SelectCtx::default()).unwrap_err();assert!(error.0.contains("no active opencode-zen connection"),"{}",error.0);
// The pool selection then reports the go lane's own empty pool.
assert!(f.state.get_best_connection("opencode-go","",&[],"glm-5.2",&SelectCtx::default()).is_err());
}

// go: internal/handlers/chat/openrouter_cache_control_test.go::TestPreservesOpenRouterAnthropicCacheControl
#[test]
fn openrouter_cache_control_policy_matches_all_cases() {
    for(p,m,w)in[("openrouter","anthropic/claude-3.5-sonnet",true),("openrouter","Anthropic/claude-sonnet-4",true),("openrouter","meta-llama/llama-3.1-70b-instruct",false),("alicode","anthropic/claude-3.5-sonnet",false),("openrouter","anthropic/",true)]{assert_eq!(busbar_translator::claude::preserves_openrouter_anthropic_cache_control(p,m),w,"{p}/{m}");}
}

// go: internal/handlers/chat/openrouter_cache_control_test.go::TestOpenRouterAnthropicCacheControlEndToEnd
#[test]
fn openrouter_cache_control_filter_matches_all_cases() {
    use busbar_translator::shared::openai_filter::{FilterOptions,filter_openai_format};
    for(p,m,w)in[("openrouter","anthropic/claude-3.5-sonnet",true),("openrouter","meta-llama/llama-3.1-70b-instruct",false),("alicode","qwen3-coder",true)]{
        let mut body=json!({"messages":[{"role":"user","content":[{"type":"text","text":"hi","cache_control":{"type":"ephemeral"}}]}]});
        let preserve=busbar_translator::claude::preserves_claude_cache_control(p,m);
        filter_openai_format(&mut body,FilterOptions{preserve_cache_control:preserve,..Default::default()}).unwrap();assert_eq!(body.to_string().contains("cache_control"),w,"{p}/{m}");
    }
}

const QWEN_CLAUDE_REPLY: &str = r#"{"id":"msg_1","type":"message","role":"assistant","model":"qwen4-max","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}"#;
const QWEN_RESPONSES_REPLY: &str = r#"{"id":"resp_1","object":"response","status":"completed","model":"qwen4-max","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"ok"}]}],"usage":{"input_tokens":120,"output_tokens":5,"input_tokens_details":{"cached_tokens":100}}}"#;

/// One request as the relay in front of qwencloud saw it: the lane the gateway chose is the
/// relayed path, the credential and version headers are the ones that lane needs.
struct Lane {
    path: String,
    headers: std::collections::HashMap<String, String>,
    body: Value,
}

impl Lane {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }
}

/// Sends `body` to `route` on a fresh gateway holding a Token Plan key (no `baseUrl` of its own,
/// so every lane URL is the registry's) whose relay lands the dial on a loopback upstream.
async fn qwencloud_request(route: &str, body: &Value, reply: &str) -> Lane {
    let reply = reply.to_owned();
    let upstream = crate::common::spawn_mock(move |_, _| Reply::json(200, &reply)).await;
    let f = fixture();
    f.insert_conn(
        "qwencloud",
        "conn-qwencloud",
        1,
        &json!({"apiKey": "sk-sp-qwencloud", "allowPrivateNetworking": true, "providerSpecificData": {"vercelRelayUrl": upstream.url}}).to_string(),
    );
    let (status, _, text) = call(&f.app(), route, body).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{route}: {text}");
    assert_eq!(upstream.hits(), 1, "{route}");
    let headers = upstream.headers.lock()[0].clone();
    assert_eq!(headers["x-relay-target"], "https://token-plan.maas.qwencloudapi.com");
    let body = upstream.bodies.lock()[0].clone();
    Lane { path: headers["x-relay-path"].clone(), headers, body }
}

// go: internal/handlers/chat/qwencloud_lanes_test.go::TestQwenCloudClaudeLane_Selection
#[tokio::test]
async fn qwencloud_claude_lane_selects_url_auth_and_body_shape() {
    let claude_body=json!({"model":"qwencloud/qwen4-max","max_tokens":16,"system":"be brief","messages":[{"role":"user","content":"hi"}]});
    let lane=qwencloud_request("/messages",&claude_body,QWEN_CLAUDE_REPLY).await;
    assert_eq!(lane.path,"/apps/anthropic/v1/messages");
    assert_eq!(lane.header("x-api-key"),Some("sk-sp-qwencloud"),"the raw key");
    assert_eq!(lane.header("authorization"),None,"the Messages endpoint reads x-api-key only");
    assert_eq!(lane.header("anthropic-version"),Some("2023-06-01"));
    assert_eq!(lane.body["system"],"be brief","the top-level system field survives");
    for key in ["tools","tool_choice","stream_options"]{assert!(lane.body.get(key).is_none(),"claude lane body carries OpenAI-only key {key}: {}",lane.body);}
    // The chat lane is unchanged: same host, bearer, no version header.
    let chat_lane=qwencloud_request("/chat/completions",&chat("qwencloud/qwen4-max"),&Reply::ok("ok").body).await;
    assert_eq!(chat_lane.path,"/compatible-mode/v1/chat/completions");
    assert_eq!(chat_lane.header("authorization"),Some("Bearer sk-sp-qwencloud"));
    assert_eq!(chat_lane.header("x-api-key"),None);
    assert_eq!(chat_lane.header("anthropic-version"),None);
}
// go: internal/handlers/chat/qwencloud_lanes_test.go::TestQwenCloudResponsesLane_Selection
#[tokio::test]
async fn qwencloud_responses_lane_selects_responses_url_and_keeps_chat_lane() {
    let responses_body=json!({"model":"qwencloud/qwen4-max","max_output_tokens":16,"input":[{"role":"user","content":[{"type":"input_text","text":"hi"}]}]});
    let lane=qwencloud_request("/responses",&responses_body,QWEN_RESPONSES_REPLY).await;
    assert_eq!(lane.path,"/compatible-mode/v1/responses");
    assert_eq!(lane.header("authorization"),Some("Bearer sk-sp-qwencloud"));
    assert_eq!(lane.header("x-api-key"),None);
    assert!(lane.body.get("input").is_some(),"the body was converted to Chat: {}",lane.body);
    assert!(lane.body.get("messages").is_none(),"a Responses endpoint rejects messages[]: {}",lane.body);
    // A Chat Completions caller on the same key stays on the chat lane.
    let chat_lane=qwencloud_request("/chat/completions",&chat("qwencloud/qwen4-max"),&Reply::ok("ok").body).await;
    assert_eq!(chat_lane.path,"/compatible-mode/v1/chat/completions");
}
// go: internal/handlers/chat/qwencloud_lanes_test.go::TestQwenCloudLanes_Registry
#[test]
fn qwencloud_registry_lanes_are_isolated() {
    let c=busbar_providers::registry::get("qwencloud").unwrap();assert_eq!(c.claude_messages_url,Some("https://token-plan.maas.qwencloudapi.com/apps/anthropic/v1/messages"));assert_eq!(c.responses_url,Some("https://token-plan.maas.qwencloudapi.com/compatible-mode/v1/responses"));assert_eq!(c.base_url,Some("https://token-plan.maas.qwencloudapi.com/compatible-mode/v1/chat/completions"));assert_eq!(c.claude_auth_header,Some("x-api-key"));assert_eq!(c.claude_auth_scheme,Some(busbar_providers::registry::AuthScheme::Raw));
    for sibling in ["alitp-intl","alims-intl","alicode-intl"]{assert_eq!(busbar_providers::registry::get(sibling).and_then(|cfg|cfg.responses_url),None,"{sibling}");}
}

fn responses_sse(events:&[Value])->Reply{let mut body=String::new();for event in events{body.push_str("data: ");body.push_str(&event.to_string());body.push_str("\n\n");}body.push_str("data: [DONE]\n\n");Reply::json(200,&body).header("content-type","text/event-stream")}

// go: internal/handlers/chat/opencode_mock_e2e_test.go::TestE2E_Opencode_MuseSpark_Mock_NonStream_ToolCall
#[tokio::test]
async fn opencode_muse_spark_nonstream_tool_call() {
    let upstream=crate::common::spawn_mock(|_,_|responses_sse(&[json!({"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","id":"call_mock","name":"get_weather","arguments":""}}),json!({"type":"response.function_call_arguments.delta","output_index":0,"delta":r#"{"location":"Bandung","unit":"celsius"}"#}),json!({"type":"response.function_call_arguments.done","output_index":0,"arguments":r#"{"location":"Bandung","unit":"celsius"}"#}),json!({"type":"response.completed","response":{"usage":{"input_tokens":60,"output_tokens":25,"input_tokens_details":{"cached_tokens":10}}}})])).await;
    let caps=busbar_providers::caps::get_capabilities_for_model("opencode","muse-spark-1.2-contributor-free");assert!(caps.vision&&caps.reasoning&&caps.tools);
    let f=fixture();f.upstream_conn("opencode","c07-muse-tool",1,&format!("{}/chat/completions",upstream.url));let request=json!({"model":"oc/muse-spark-1.2-contributor-free","messages":[{"role":"user","content":"Weather in Bandung?"}],"stream":false,"reasoning_effort":"max","tools":[{"type":"function","function":{"name":"get_weather","description":"Get weather","parameters":{"type":"object","properties":{"location":{"type":"string"},"unit":{"type":"string","enum":["celsius","fahrenheit"]}},"required":["location"]}}}]});
    let(status,_,response)=call(&f.app(),"/chat/completions",&request).await;assert_eq!(status,axum::http::StatusCode::OK,"{response}");let sent=upstream.bodies.lock()[0].clone();assert_eq!(sent["model"],"muse-spark-1.2-contributor-free");assert!(sent["input"].is_array());assert_eq!(sent["reasoning"]["effort"],"xhigh");assert!(sent["tools"].is_array());assert!(upstream.paths.lock()[0].ends_with("/responses"),"{:?}",upstream.paths.lock());assert_eq!(upstream.headers.lock()[0].get("x-opencode-client").map(String::as_str),Some("cli"));let result:Value=serde_json::from_str(&response).unwrap();let function=&result["choices"][0]["message"]["tool_calls"][0]["function"];assert_eq!(function["name"],"get_weather");let args:Value=serde_json::from_str(function["arguments"].as_str().unwrap()).unwrap();assert_eq!(args["location"],"Bandung");assert_eq!(upstream.hits(),1);
}
// go: internal/handlers/chat/opencode_mock_e2e_test.go::TestE2E_Opencode_MuseSpark_Mock_Stream_ToolCall
#[tokio::test]
async fn opencode_muse_spark_stream_tool_call() {
    let upstream=crate::common::spawn_mock(|_,_|responses_sse(&[json!({"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","id":"call_mock","name":"get_weather","arguments":""}}),json!({"type":"response.function_call_arguments.delta","output_index":0,"delta":r#"{"location":"Jakarta"}"#}),json!({"type":"response.function_call_arguments.done","output_index":0,"arguments":r#"{"location":"Jakarta"}"#}),json!({"type":"response.completed","response":{"usage":{"input_tokens":55,"output_tokens":20}}})])).await;
    let f=fixture();f.upstream_conn("opencode","c07-muse-stream",1,&format!("{}/chat/completions",upstream.url));let request=json!({"model":"oc/muse-spark-1.2-contributor-free","messages":[{"role":"user","content":"Weather Jakarta?"}],"stream":true,"tools":[{"type":"function","function":{"name":"get_weather","description":"Get weather","parameters":{"type":"object","properties":{"location":{"type":"string"}},"required":["location"]}}}]});let(status,_,body)=call(&f.app(),"/chat/completions",&request).await;assert_eq!(status,axum::http::StatusCode::OK,"{body}");assert!(upstream.paths.lock()[0].ends_with("/responses"),"{:?}",upstream.paths.lock());assert!(body.contains("get_weather")&&body.contains("Jakarta")&&body.contains("tool_calls"));assert!(!body.contains("get_weatherget_weather"));assert!(!body.contains(r#""location":"Jakarta"}{"location":"Jakarta""#));
}
// go: internal/handlers/chat/opencode_mock_e2e_test.go::TestE2E_Opencode_MuseSpark_Mock_Vision
#[tokio::test]
async fn opencode_muse_spark_vision() {
    let upstream=crate::common::spawn_mock(|_,_|responses_sse(&[json!({"type":"response.output_text.delta","delta":"Image is a cat"}),json!({"type":"response.completed","response":{"usage":{"input_tokens":40,"output_tokens":10}}})])).await;assert!(busbar_providers::caps::get_capabilities_for_model("opencode","muse-spark-1.2-contributor-free").vision);let f=fixture();f.upstream_conn("opencode","c07-muse-vision",1,&format!("{}/chat/completions",upstream.url));let request=json!({"model":"oc/muse-spark-1.2-contributor-free","messages":[{"role":"user","content":[{"type":"text","text":"What is in image?"},{"type":"image_url","image_url":{"url":"data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB"}}]}],"stream":false});let(status,_,body)=call(&f.app(),"/chat/completions",&request).await;assert_eq!(status,axum::http::StatusCode::OK,"{body}");assert!(upstream.bodies.lock()[0].to_string().contains("image_url"));assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["choices"][0]["message"]["content"],"Image is a cat");
}
// go: internal/handlers/chat/opencode_mock_e2e_test.go::TestE2E_Opencode_SpaceBunny_ChatCompletions_Shape
#[tokio::test]
async fn opencode_space_bunny_chat_shape() {
    let upstream=crate::common::spawn_mock(|_,_|Reply::json(200,"data: {\"id\":\"chunk-1\",\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\ndata: [DONE]\n\n").header("content-type","text/event-stream")).await;let f=fixture();f.upstream_conn("opencode","c07-space-bunny",1,&format!("{}/chat/completions",upstream.url));let request=json!({"model":"oc/space-bunny-free","messages":[{"role":"user","content":"hi"}],"stream":false});let(status,_,body)=call(&f.app(),"/chat/completions",&request).await;assert_eq!(status,axum::http::StatusCode::OK,"{body}");assert!(upstream.paths.lock()[0].ends_with("/chat/completions"),"{:?}",upstream.paths.lock());let sent=upstream.bodies.lock()[0].clone();assert_eq!(sent["model"],"space-bunny-free");let tools=sent["tools"].as_array().unwrap();assert_eq!(tools.len(),12);let mut names=std::collections::HashSet::new();for tool in tools{let function=tool.get("function").unwrap();let name=function["name"].as_str().unwrap();assert!(!name.is_empty());assert!(function["description"].as_str().is_some_and(|value|!value.is_empty()));assert_eq!(function["parameters"]["type"],"object");names.insert(name);}for name in ["read","shell","edit","write","glob","grep"]{assert!(names.contains(name));}let first=sent["messages"].as_array().unwrap().first().unwrap();assert_eq!(first["role"],"system");assert!(first["content"].as_str().unwrap().starts_with("You are an AI agent running in OpenCode"));assert_ne!(sent["tool_choice"],"none");
}

// go: internal/handlers/chat/opencode_acp_success_test.go::TestHandleChatCompletionsOpenCodeACPSuccess
// go: internal/handlers/chat/opencode_acp_e2e_test.go::TestHandleChatCompletionsOpenCodeACP
#[cfg(unix)]
#[tokio::test]
async fn opencode_acp_fake_cli_serves_chat_request() {
    use std::os::unix::fs::PermissionsExt;
    let dir=tempfile::tempdir().unwrap();let binary=dir.path().join("fake-opencode");
    std::fs::write(&binary,r##"#!/bin/sh
while IFS= read -r line; do
 id=$(printf '%s' "$line"|sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p'); method=$(printf '%s' "$line"|sed -n 's/.*"method":"\([^"]*\)".*/\1/p')
 case "$method" in
 initialize) result='"protocolVersion":1,"agentInfo":{"name":"fake","version":"1"}' ;;
 session/new) result='"sessionId":"s-1","configOptions":[{"id":"model","name":"Model","category":"model","type":"select","currentValue":"opencode/big-pickle","options":[{"value":"opencode/big-pickle"}]}]' ;;
 session/set_config_option) result='' ;;
 session/prompt) printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"PONG"}}}}\n'; result='"stopReason":"end_turn","content":[{"type":"text","text":"PONG"}]' ;;
 *) continue ;;
 esac
 printf '{"jsonrpc":"2.0","id":%s,"result":{%s}}\n' "$id" "$result"
done
"##).unwrap();std::fs::set_permissions(&binary,std::fs::Permissions::from_mode(0o700)).unwrap();let home=dir.path().join("home");std::fs::create_dir_all(&home).unwrap();
    let f=fixture();f.insert_conn("opencode-acp","c07-acp",1,&json!({"opencodePath":binary,"opencodeHome":home}).to_string());f.exec("UPDATE providerConnections SET authType='none' WHERE id='c07-acp'",vec![]);
    let(status,_,body)=call(&f.app(),"/chat/completions",&json!({"model":"ocacp/big-pickle","messages":[{"role":"user","content":"Reply with exactly: PONG"}],"stream":false})).await;assert_eq!(status,axum::http::StatusCode::OK,"{body}");let result:Value=serde_json::from_str(&body).unwrap();assert!(result["choices"].as_array().is_some_and(|choices|!choices.is_empty()));assert!(result.to_string().contains("PONG"));
}

/// The burn estimator is process-wide (Go resets it per test): the two quota tests take turns.
static QUOTA_TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

// go: internal/handlers/chat/quota_burn_test.go::TestRefreshAntigravityQuotaFeedsBurnEstimator
#[tokio::test]
async fn antigravity_refresh_feeds_burn_estimator() {
    use chrono::{Duration,Utc};use busbar_chat::{lanes::antigravity,quota};let _turn=QUOTA_TURN.lock().await;
    quota::set_min_sample_age(Duration::zero());quota::reset();antigravity::clear_quota_cache();antigravity::set_min_quota_refresh_interval(Duration::zero());
    let reset=(Utc::now()+Duration::hours(1)).to_rfc3339_opts(chrono::SecondsFormat::Secs,true);let captured=reset.clone();let upstream=crate::common::spawn_mock(move|hit,_|{let fraction=if hit==1{1.0}else{0.9};Reply::json(200,&format!(r#"{{"models":{{"gemini-4-carbon":{{"quotaInfo":{{"remainingFraction":{fraction},"resetTime":"{captured}"}}}}}}}}"#))}).await;
    let old=antigravity::quota_base_url();antigravity::set_quota_base_url(&upstream.url);let client=reqwest::Client::new();
    assert!(antigravity::refresh_quota(&client,"c07-ag-burn","tok","proj").await.is_some());assert!(quota::rates_for("c07-ag-burn").is_empty());assert!(antigravity::refresh_quota(&client,"c07-ag-burn","tok","proj").await.is_some());let rates=quota::rates_for("c07-ag-burn");let rate=rates.get("gemini-4-carbon").unwrap();assert!(rate.fraction_per_hour>0.0&&rate.fraction_per_hour<=quota::MAX_BURN_FRACTION_PER_HOUR);let expected:chrono::DateTime<Utc>=chrono::DateTime::parse_from_rfc3339(&reset).unwrap().into();assert_eq!(rate.reset_at,expected);
    quota::set_min_sample_age(Duration::seconds(60));antigravity::set_min_quota_refresh_interval(Duration::seconds(30));antigravity::set_quota_base_url(&old);antigravity::clear_quota_cache();quota::reset();
}

// go: internal/handlers/chat/quota_burn_test.go::TestRefreshCodexQuotaFeedsBurnEstimator
#[tokio::test]
async fn codex_refresh_feeds_burn_estimator() {
    use chrono::{Duration,Utc};use busbar_chat::{codex_quota_block,codexquota,quota};let _turn=QUOTA_TURN.lock().await;
    quota::set_min_sample_age(Duration::zero());quota::reset();codex_quota_block::clear_codex_quota_cache();codex_quota_block::set_min_codex_quota_refresh_interval(std::time::Duration::ZERO);
    let reset=(Utc::now()+Duration::hours(2)).timestamp();let payload=|session:usize,weekly:usize|format!(r#"{{"rate_limit":{{"primary_window":{{"used_percent":{session},"reset_at":{reset}}},"secondary_window":{{"used_percent":{weekly},"reset_at":{reset}}}}}}}"#);
    let first=crate::common::spawn_mock({let body=payload(10,5);move|_,_|Reply::json(200,&body)}).await;let second=crate::common::spawn_mock({let body=payload(20,5);move|_,_|Reply::json(200,&body)}).await;
    let endpoints=|base:&str|codexquota::Endpoints{usage:format!("{base}/usage"),subscription:format!("{base}/subscription"),reset_credits:format!("{base}/credits"),consume_reset_credits:format!("{base}/credits/consume")};let client=reqwest::Client::new();
    assert!(codex_quota_block::refresh_codex_quota(&client,&endpoints(&first.url),"c07-codex-burn","tok").await.is_ok());assert!(codex_quota_block::refresh_codex_quota(&client,&endpoints(&second.url),"c07-codex-burn","tok").await.is_ok());let rates=quota::rates_for("c07-codex-burn");assert!(rates.get("session").unwrap().fraction_per_hour>0.0);assert!(!rates.contains_key("weekly"));
    codex_quota_block::set_min_codex_quota_refresh_interval(std::time::Duration::from_secs(30));codex_quota_block::clear_codex_quota_cache();quota::reset();
}
