//! A first start as Busbar, before any database exists. Alone in its file: the mode is read once
//! per process.

#[path = "it/common.rs"]
mod common;

use common::{Env, chat_body};
use serde_json::json;

#[test]
fn a_new_busbar_installation_stores_no_prompts_until_told_to() {
    // SAFETY: the only test of this binary, and the runtime's threads do not exist yet.
    unsafe { std::env::set_var("BUSBAR_RUNTIME", "1") };
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let (env, _up) = Env::provider().await;
        let chat = chat_body("deepseek/deepseek-chat", false);
        env.post("/v1/chat/completions", &chat).await.assert_status(200);
        assert_eq!(env.usage_rows().await.len(), 1);
        assert_eq!(env.request_details().await.len(), 0);

        let on = json!({"enableObservability": true});
        nr_db::settings::patch_settings(&env.db, on.as_object().unwrap()).unwrap();
        env.post("/v1/chat/completions", &chat).await.assert_status(200);
        assert_eq!(env.usage_rows().await.len(), 2);
        assert_eq!(env.request_details().await.len(), 1);
    });
}
