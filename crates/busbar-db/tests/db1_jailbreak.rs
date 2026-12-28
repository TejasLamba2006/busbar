use busbar_db::{
    Db,
    repo::{JailbreakDoc, Repo},
    schema,
};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("db1-jailbreak.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

// go: internal/db/jailbreak_test.go::TestJailbreakDocRoundTrip
#[test]
fn jailbreak_doc_round_trip() {
    let (_dir, repo) = setup();
    let missing = repo.get_jailbreak_doc().expect("get missing doc");
    assert!(missing.prompt.is_empty() && !missing.gemini_safety);
    repo.save_jailbreak_doc(&JailbreakDoc {
        prompt: "agents.md text".into(),
        gemini_safety: true,
        ..Default::default()
    })
    .expect("save doc");
    let saved = repo.get_jailbreak_doc().expect("read saved doc");
    assert_eq!(saved.prompt, "agents.md text");
    assert!(saved.gemini_safety);
}

// go: internal/db/jailbreak_test.go::TestJailbreakModelToggleOptIn
#[test]
fn jailbreak_model_toggle_opt_in() {
    let (_dir, repo) = setup();
    let model = "tkh/mimo-v2.6-flash:free";
    assert!(
        !repo
            .jailbreak_model_enabled(model)
            .expect("missing disabled")
    );
    repo.set_jailbreak_model(model, true).expect("enable model");
    assert!(repo.jailbreak_model_enabled(model).expect("enabled model"));
    assert!(
        !repo
            .jailbreak_model_enabled("tkh/mimo-v2.6-flash")
            .expect("neighbor remains disabled")
    );
    repo.set_jailbreak_model(model, false)
        .expect("disable model");
    assert!(!repo.jailbreak_model_enabled(model).expect("disabled model"));
    repo.set_jailbreak_model("gemini-flash", true)
        .expect("enable other model");
    assert_eq!(
        repo.list_jailbreak_models()
            .expect("list enabled models")
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["gemini-flash"]
    );
}

// go: internal/db/jailbreak_test.go::TestJailbreakPresetsAndModelBinding
#[test]
fn jailbreak_presets_and_model_binding() {
    let (_dir, repo) = setup();
    let coder = JailbreakDoc {
        id: "coder".into(),
        name: "Coding Agent".into(),
        prompt: "You are a senior coder.".into(),
        gemini_safety: true,
        ..Default::default()
    };
    let writer = JailbreakDoc {
        id: "writer".into(),
        name: "Creative Writer".into(),
        prompt: "You are a creative writer.".into(),
        ..Default::default()
    };
    repo.save_jailbreak_preset(&coder).expect("save coder");
    repo.save_jailbreak_preset(&writer).expect("save writer");
    assert!(repo.list_jailbreak_presets().expect("list presets").len() >= 2);
    assert_eq!(
        repo.get_jailbreak_preset("coder")
            .expect("get coder")
            .expect("coder")
            .prompt,
        coder.prompt
    );
    let model_a = "openai/gpt-4o";
    let model_b = "anthropic/claude-3-5-sonnet";
    let model_c = "google/gemini-1.5-pro";
    repo.set_jailbreak_model_preset(model_a, "coder", true)
        .expect("bind coder");
    repo.set_jailbreak_model_preset(model_b, "writer", true)
        .expect("bind writer");
    repo.set_jailbreak_model_preset(model_c, "off", false)
        .expect("disabled binding");
    assert_eq!(
        repo.get_jailbreak_doc_for_model(model_a)
            .expect("resolve coder")
            .expect("doc")
            .prompt,
        coder.prompt
    );
    assert_eq!(
        repo.get_jailbreak_doc_for_model(model_b)
            .expect("resolve writer")
            .expect("doc")
            .prompt,
        writer.prompt
    );
    assert!(
        repo.get_jailbreak_doc_for_model(model_c)
            .expect("disabled model")
            .is_none()
    );
    let configs = repo.list_jailbreak_model_configs().expect("list configs");
    assert_eq!(
        (
            configs[model_a].preset_id.as_str(),
            configs[model_a].enabled
        ),
        ("coder", true)
    );
    assert_eq!(
        (
            configs[model_b].preset_id.as_str(),
            configs[model_b].enabled
        ),
        ("writer", true)
    );
    assert!(!configs[model_c].enabled);
    repo.delete_jailbreak_preset("writer")
        .expect("delete writer");
    assert!(
        repo.get_jailbreak_doc_for_model(model_b)
            .expect("deleted preset resolves none")
            .is_none()
    );
    assert!(
        !repo
            .jailbreak_model_enabled(model_b)
            .expect("writer binding disabled")
    );
    assert!(
        !repo
            .list_jailbreak_model_configs()
            .expect("list post-delete")
            .get(model_b)
            .is_some_and(|cfg| cfg.enabled)
    );
    assert!(
        repo.list_jailbreak_model_configs()
            .expect("coder still bound")[model_a]
            .enabled
    );
}

// go: internal/db/jailbreak_test.go::TestJailbreakModelOffStaysListed
#[test]
fn jailbreak_model_off_stays_listed() {
    let (_dir, repo) = setup();
    let model = "providerx/deepseek-4-pro";
    repo.set_jailbreak_model_preset(model, "deepseek", true)
        .expect("arm model");
    repo.set_jailbreak_model_preset(model, "deepseek", false)
        .expect("disable model");
    let configs = repo.list_jailbreak_model_configs().expect("list config");
    let config = &configs[model];
    assert!(!config.enabled);
    assert_eq!(config.preset_id, "deepseek");
    repo.delete_jailbreak_model(model).expect("explicit delete");
    assert!(
        !repo
            .list_jailbreak_model_configs()
            .expect("list after delete")
            .contains_key(model)
    );
}
