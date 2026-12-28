//! A first start, before any database exists.

#[path = "it/common.rs"]
mod common;

use common::{Env, chat_body};
use serde_json::json;

#[tokio::test]
async fn a_new_installation_stores_no_prompts_until_told_to() {
    let (env, _up) = Env::provider().await;
    let chat = chat_body("deepseek/deepseek-chat", false);
    env.post("/v1/chat/completions", &chat).await.assert_status(200);
    assert_eq!(env.usage_rows().await.len(), 1);
    assert_eq!(env.request_details().await.len(), 0);

    let on = json!({"enableObservability": true});
    busbar_db::settings::patch_settings(&env.db, on.as_object().unwrap()).unwrap();
    env.post("/v1/chat/completions", &chat).await.assert_status(200);
    assert_eq!(env.usage_rows().await.len(), 2);
    assert_eq!(env.request_details().await.len(), 1);
}
