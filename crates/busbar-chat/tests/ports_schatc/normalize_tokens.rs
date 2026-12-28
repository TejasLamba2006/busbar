//! Go `normalize_tokens_test.go`: at most one of `max_tokens` / `max_completion_tokens` goes upstream.

use serde_json::Value;

use crate::common::{Reply, call, fixture, spawn_mock};

// go: internal/handlers/chat/normalize_tokens_test.go::TestNormalizeChatTokenFields
#[tokio::test]
async fn at_most_one_token_budget_reaches_the_upstream() {
    // (name, client body, keys the upstream must see, keys it must not)
    let rows: [(&str, &str, &[&str], &[&str]); 8] = [
        (
            "both fields keep max_completion_tokens",
            r#"{"model":"deepseek/m","messages":[{"role":"user","content":"hi"}],"max_tokens":1024,"max_completion_tokens":2048}"#,
            &["max_completion_tokens"],
            &["max_tokens"],
        ),
        (
            "only max_tokens is left alone",
            r#"{"model":"deepseek/m","messages":[{"role":"user","content":"hi"}],"max_tokens":1024}"#,
            &["max_tokens"],
            &["max_completion_tokens"],
        ),
        (
            "only max_completion_tokens is left alone",
            r#"{"model":"deepseek/m","messages":[{"role":"user","content":"hi"}],"max_completion_tokens":2048}"#,
            &["max_completion_tokens"],
            &["max_tokens"],
        ),
        (
            "neither field is left alone",
            r#"{"model":"deepseek/m","messages":[{"role":"user","content":"hi"}]}"#,
            &[],
            &["max_tokens", "max_completion_tokens"],
        ),
        (
            "values outside float64 precision keep their bytes",
            r#"{"model":"deepseek/m","messages":[{"role":"user","content":"hi"}],"seed":9007199254740993,"max_tokens":1,"max_completion_tokens":2}"#,
            &["max_completion_tokens", "seed"],
            &["max_tokens"],
        ),
        (
            "both keys escaped are still the keys",
            r#"{"model":"deepseek/m","messages":[{"role":"user","content":"hi"}],"\u006dax_tokens":1024,"\u006dax_completion_tokens":2048}"#,
            &["max_completion_tokens"],
            &["max_tokens"],
        ),
        (
            "an escaped value without token fields is untouched",
            r#"{"model":"deepseek/m","messages":[{"role":"user","content":"caf\u00e9"}]}"#,
            &[],
            &["max_tokens", "max_completion_tokens"],
        ),
        (
            "a differently cased key is not the key",
            r#"{"model":"deepseek/m","messages":[{"role":"user","content":"hi"}],"MAX_TOKENS":1024,"Max_Completion_Tokens":2048}"#,
            &["MAX_TOKENS", "Max_Completion_Tokens"],
            &["max_tokens", "max_completion_tokens"],
        ),
    ];
    for (name, body, keep, drop) in rows {
        let up = spawn_mock(|_, _| Reply::ok("ok")).await;
        let f = fixture();
        f.upstream_conn("deepseek", "conn-norm", 1, &up.url);
        let request: Value = serde_json::from_str(body).expect(name);
        let (status, _, text) = call(&f.app(), "/chat/completions", &request).await;
        assert_eq!(status.as_u16(), 200, "{name}: {text}");
        let sent = up.bodies.lock()[0].clone();
        let sent = sent.as_object().expect(name);
        for key in keep {
            assert!(sent.contains_key(*key), "{name}: upstream lost {key}: {sent:?}");
        }
        for key in drop {
            assert!(!sent.contains_key(*key), "{name}: upstream still got {key}: {sent:?}");
        }
        if name.starts_with("both fields") {
            assert_eq!(sent["max_completion_tokens"], 2048);
        }
    }
}
