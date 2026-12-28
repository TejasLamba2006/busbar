use busbar_db::repo::{
    EXTRA_BODY_ALLOWED_KEYS, EXTRA_BODY_MAX_BYTES, EXTRA_BODY_PROVIDER, Repo,
    extra_body_provider_allowed, parse_extra_body,
};
use busbar_db::{Db, schema};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = TempDir::new().expect("temp dir");
    let db = Db::open(dir.path().join("extra-body.sqlite")).expect("database");
    schema::ensure_core_schema(&db).expect("schema");
    (dir, Repo::new(db))
}

#[test]
fn test_custom_model_extra_body_round_trip_and_invalidation() {
    let (_dir, repo) = setup();
    repo.set_kv("customModels", "openrouter|anthropic/claude-x:free|llm", r#"{"providerAlias":"openrouter","id":"anthropic/claude-x:free","type":"llm","extraBody":{"top_p":0.5,"seed":12345678901234567}}"#).expect("save custom model");
    let customs = repo.get_custom_models().expect("custom models");
    assert_eq!(customs.len(), 1);
    let seed = customs[0].extra_body.as_ref().expect("extra body")["seed"].to_string();
    assert_eq!(
        customs[0].extra_body.as_ref().expect("extra body")["top_p"],
        0.5
    );
    assert_eq!(seed, "12345678901234567");
    let extra = repo
        .custom_model_extra_body("openrouter", "anthropic/claude-x:free")
        .expect("indexed extra body");
    assert_eq!(extra["seed"].to_string(), "12345678901234567");

    repo.set_kv(
        "customModels",
        "openrouter|anthropic/claude-x:free|llm",
        r#"{"providerAlias":"openrouter","id":"anthropic/claude-x:free","type":"llm"}"#,
    )
    .expect("clear extra body");
    assert!(
        repo.custom_model_extra_body("openrouter", "anthropic/claude-x:free")
            .is_none()
    );

    repo.db().with(|conn| {
        conn.execute("INSERT INTO kv (scope,key,value) VALUES ('customModels', ?, ?)", ("or|bad|llm", r#"{"providerAlias":"or","id":"bad","extraBody":{"model":"other","provider":{"order":["x"]},"top_k":4}}"#)).expect("seed legacy row");
        Ok(())
    }).expect("seed legacy row");
    repo.invalidate_custom_model_extra_body();
    let filtered = repo
        .custom_model_extra_body("openrouter", "bad")
        .expect("allowed legacy field");
    assert!(!filtered.contains_key("model"));
    assert!(!filtered.contains_key("provider"));
    assert_eq!(filtered["top_k"], 4);
}

#[test]
fn test_parse_extra_body() {
    let valid = [
        r#"{"temperature":0.7,"reasoning":{"effort":"high"}}"#,
        "{}",
        r#"{"temperature":0.5}"#,
        r#"{"top_p":0.9}"#,
        r#"{"top_k":40}"#,
        r#"{"min_p":0.1}"#,
        r#"{"top_a":0.1}"#,
        r#"{"repetition_penalty":1.1}"#,
        r#"{"frequency_penalty":-1}"#,
        r#"{"presence_penalty":1}"#,
        r#"{"seed":12345678901234567}"#,
        r#"{"seed":5.0}"#,
        r#"{"stop":"x"}"#,
        r#"{"stop":["a","b"]}"#,
        r#"{"logit_bias":{"12":-5,"7":1.5}}"#,
        r#"{"logprobs":true}"#,
        r#"{"top_logprobs":5}"#,
        r#"{"max_completion_tokens":512}"#,
        r#"{"reasoning_effort":"xhigh"}"#,
        r#"{"temperature":null,"stop":null,"reasoning":null,"reasoning_effort":null}"#,
        r#"{"reasoning":{"effort":"max","enabled":true,"exclude":false,"summary":"auto","context":"all_turns","mode":"pro"}}"#,
        r#"{"reasoning":{"max_tokens":100,"effort":null}}"#,
    ];
    for raw in valid {
        parse_extra_body(raw.as_bytes()).unwrap_or_else(|error| panic!("valid {raw}: {error}"));
    }

    let invalid = [
        ("array", "[1]", "object"),
        ("null", "null", "object"),
        ("duplicate", r#"{"top_p":0.1,"top_p":0.2}"#, ""),
        ("syntax", r#"{"top_p":"#, ""),
        ("temperature", r#"{"temperature":"hot"}"#, "temperature"),
        ("top_p", r#"{"top_p":"1"}"#, "top_p"),
        ("top_k", r#"{"top_k":1.5}"#, "top_k"),
        ("min_p", r#"{"min_p":true}"#, "min_p"),
        ("top_a", r#"{"top_a":[1]}"#, "top_a"),
        (
            "repetition",
            r#"{"repetition_penalty":"1"}"#,
            "repetition_penalty",
        ),
        (
            "frequency",
            r#"{"frequency_penalty":"1"}"#,
            "frequency_penalty",
        ),
        (
            "presence",
            r#"{"presence_penalty":"1"}"#,
            "presence_penalty",
        ),
        ("seed", r#"{"seed":1.5}"#, "seed"),
        ("stop", r#"{"stop":1}"#, "stop"),
        ("stop mixed", r#"{"stop":["a",1]}"#, "stop"),
        ("logit bias", r#"{"logit_bias":[1]}"#, "logit_bias"),
        ("logit value", r#"{"logit_bias":{"1":"x"}}"#, "logit_bias"),
        ("logprobs", r#"{"logprobs":1}"#, "logprobs"),
        ("top logprobs", r#"{"top_logprobs":"5"}"#, "top_logprobs"),
        (
            "max completion",
            r#"{"max_completion_tokens":"9"}"#,
            "max_completion_tokens",
        ),
        (
            "reasoning effort",
            r#"{"reasoning_effort":"extreme"}"#,
            "reasoning_effort",
        ),
        ("reasoning type", r#"{"reasoning":"high"}"#, "reasoning"),
        ("provider", r#"{"provider":{"order":["a"]}}"#, "provider"),
        ("plugins", r#"{"plugins":[]}"#, "plugins"),
        ("model", r#"{"model":"x"}"#, "model"),
        ("messages", r#"{"messages":[]}"#, "messages"),
        ("max tokens", r#"{"max_tokens":5}"#, "max_tokens"),
        ("case variant", r#"{"Temperature":1}"#, "Temperature"),
        ("uppercase", r#"{"STREAM":true}"#, "STREAM"),
        (
            "reason subkey",
            r#"{"reasoning":{"foo":1}}"#,
            "reasoning.foo",
        ),
        (
            "reason effort",
            r#"{"reasoning":{"effort":"x"}}"#,
            "reasoning.effort",
        ),
        (
            "reason summary",
            r#"{"reasoning":{"summary":"long"}}"#,
            "reasoning.summary",
        ),
        (
            "reason context",
            r#"{"reasoning":{"context":"x"}}"#,
            "reasoning.context",
        ),
        (
            "reason mode",
            r#"{"reasoning":{"mode":"x"}}"#,
            "reasoning.mode",
        ),
        (
            "reason max tokens",
            r#"{"reasoning":{"max_tokens":1.5}}"#,
            "reasoning.max_tokens",
        ),
        (
            "reason enabled",
            r#"{"reasoning":{"enabled":"yes"}}"#,
            "reasoning.enabled",
        ),
        (
            "reason exclude",
            r#"{"reasoning":{"exclude":1}}"#,
            "reasoning.exclude",
        ),
        (
            "max tokens conflict",
            r#"{"reasoning":{"max_tokens":5,"effort":"low"}}"#,
            "cannot be combined",
        ),
        (
            "effort conflict",
            r#"{"reasoning":{"max_tokens":5},"reasoning_effort":"low"}"#,
            "cannot be combined",
        ),
    ];
    for (name, raw, fragment) in invalid {
        let error = parse_extra_body(raw.as_bytes())
            .expect_err(name)
            .to_string();
        if !fragment.is_empty() {
            assert!(error.contains(fragment), "{name}: {error}");
        }
    }
    let oversized = format!(r#"{{"stop":"{}"}}"#, "a".repeat(EXTRA_BODY_MAX_BYTES));
    assert!(parse_extra_body(oversized.as_bytes()).is_err());
}

#[test]
fn test_parse_extra_body_unknown_key_lists_allowed() {
    let error = parse_extra_body(br#"{"provider":{}}"#)
        .expect_err("unknown key")
        .to_string();
    assert!(error.contains(&EXTRA_BODY_ALLOWED_KEYS.join(", ")));
}

#[test]
fn test_extra_body_provider_allowed() {
    for (alias, expected) in [
        ("openrouter", true),
        ("or", true),
        ("openai", false),
        ("opencode", false),
        ("", false),
    ] {
        assert_eq!(extra_body_provider_allowed(alias), expected, "{alias}");
    }
    assert_eq!(EXTRA_BODY_PROVIDER, "openrouter");
}

#[test]
fn test_custom_model_extra_body_invalidation_during_build() {
    let (_dir, repo) = setup();
    repo.set_kv(
        "customModels",
        "openrouter|vendor/m|llm",
        r#"{"providerAlias":"openrouter","id":"vendor/m","extraBody":{"top_k":1}}"#,
    )
    .expect("initial write");
    let first = repo
        .custom_model_extra_body("openrouter", "vendor/m")
        .expect("initial snapshot");
    assert_eq!(first["top_k"], 1);
    repo.set_kv(
        "customModels",
        "openrouter|vendor/m|llm",
        r#"{"providerAlias":"openrouter","id":"vendor/m","extraBody":{"top_k":2}}"#,
    )
    .expect("concurrent write");
    assert_eq!(
        repo.custom_model_extra_body("openrouter", "vendor/m")
            .expect("rebuilt snapshot")["top_k"],
        2
    );
}

#[test]
fn test_custom_model_extra_body_read_failure_not_cached() {
    let (_dir, repo) = setup();
    repo.set_kv(
        "customModels",
        "openrouter|vendor/m|llm",
        r#"{"providerAlias":"openrouter","id":"vendor/m","extraBody":{"top_k":3}}"#,
    )
    .expect("write model");
    repo.db()
        .with(|conn| {
            conn.execute_batch("ALTER TABLE kv RENAME TO kv_hidden")
                .expect("hide KV");
            Ok(())
        })
        .expect("hide KV");
    assert!(
        repo.custom_model_extra_body("openrouter", "vendor/m")
            .is_none()
    );
    repo.db()
        .with(|conn| {
            conn.execute_batch("ALTER TABLE kv_hidden RENAME TO kv")
                .expect("restore KV");
            Ok(())
        })
        .expect("restore KV");
    assert_eq!(
        repo.custom_model_extra_body("openrouter", "vendor/m")
            .expect("retry read")["top_k"],
        3
    );
}
