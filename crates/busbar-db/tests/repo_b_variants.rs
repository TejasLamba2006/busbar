use busbar_db::{
    Db,
    repo::{JailbreakDoc, JailbreakKeyword, Repo, explain_jailbreak_doc},
    schema,
};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("variants.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

fn backing(repo: &Repo, name: &str) -> Vec<String> {
    let combo = repo
        .get_combo_by_name(name)
        .expect("get combo")
        .expect("variant combo");
    serde_json::from_str(&combo.models).expect("decode combo models")
}

#[test]
fn test_variant_lifecycle_keeps_combo_in_sync() {
    let (_dir, repo) = setup();
    repo.create_variant("gpt4o-artful", "openai/gpt-4o", "VARIANT PROMPT")
        .expect("create variant");
    assert_eq!(
        repo.get_variant("gpt4o-artful")
            .expect("get variant")
            .expect("variant")
            .prompt,
        "VARIANT PROMPT"
    );
    let combo = repo
        .get_combo_by_name("gpt4o-artful")
        .expect("get combo")
        .expect("combo");
    assert_eq!(combo.kind.as_deref(), Some("variant"));
    assert_eq!(backing(&repo, "gpt4o-artful"), ["openai/gpt-4o"]);
    repo.update_variant("gpt4o-artful", "gpt4o-vivid", "", "")
        .expect("rename variant");
    assert!(
        repo.get_variant("gpt4o-artful")
            .expect("old variant")
            .is_none()
    );
    assert!(
        repo.get_variant("gpt4o-vivid")
            .expect("new variant")
            .is_some()
    );
    assert!(
        repo.get_combo_by_name("gpt4o-vivid")
            .expect("renamed combo")
            .is_some()
    );
    assert!(
        repo.get_combo_by_name("gpt4o-artful")
            .expect("old combo")
            .is_none()
    );
    repo.update_variant("gpt4o-vivid", "", "openai/gpt-4o-mini", "")
        .expect("rebind variant");
    assert_eq!(backing(&repo, "gpt4o-vivid"), ["openai/gpt-4o-mini"]);
    repo.update_variant("gpt4o-vivid", "", "", "SECOND PROMPT")
        .expect("edit prompt");
    assert_eq!(
        repo.get_variant("gpt4o-vivid")
            .expect("get edited")
            .expect("variant")
            .prompt,
        "SECOND PROMPT"
    );
    repo.delete_variant("gpt4o-vivid").expect("delete variant");
    assert!(
        repo.get_variant("gpt4o-vivid")
            .expect("deleted variant")
            .is_none()
    );
    assert!(
        repo.get_combo_by_name("gpt4o-vivid")
            .expect("deleted combo")
            .is_none()
    );
}

#[test]
fn test_combo_writers_keep_variant_record_synced() {
    let (_dir, repo) = setup();
    repo.create_variant("gpt4o-artful", "openai/gpt-4o", "VARIANT PROMPT")
        .expect("create variant");
    let combo = repo
        .get_combo_by_name("gpt4o-artful")
        .expect("get combo")
        .expect("combo");
    repo.update_combo(
        &combo.id,
        "gpt4o-vivid",
        Some("variant"),
        &combo.models,
        "",
        "",
    )
    .expect("rename combo");
    assert!(
        repo.get_variant("gpt4o-artful")
            .expect("old variant")
            .is_none()
    );
    assert!(
        repo.get_variant("gpt4o-vivid")
            .expect("renamed variant")
            .is_some()
    );
    repo.delete_combo(&combo.id).expect("delete combo");
    assert!(
        repo.get_variant("gpt4o-vivid")
            .expect("deleted variant")
            .is_none()
    );
}

#[test]
fn test_variant_resolver_tier_order() {
    let (_dir, repo) = setup();
    repo.save_jailbreak_preset(&JailbreakDoc {
        id: "backpreset".into(),
        name: "Back".into(),
        prompt: "BACKING MODEL BINDING".into(),
        ..Default::default()
    })
    .expect("save preset");
    repo.set_jailbreak_model_preset("openai/gpt-4o", "backpreset", true)
        .expect("bind model preset");
    repo.create_variant("gpt4o-artful", "openai/gpt-4o", "VARIANT PROMPT")
        .expect("create variant");
    let variant = repo
        .resolve_jailbreak_doc("", &["gpt4o-artful", "openai/gpt-4o", "gpt-4o"])
        .expect("resolve variant")
        .expect("variant doc");
    assert_eq!(variant.prompt, "VARIANT PROMPT");
    let raw = repo
        .resolve_jailbreak_doc("", &["openai/gpt-4o", "gpt-4o"])
        .expect("resolve backing")
        .expect("backing doc");
    assert_eq!(raw.prompt, "BACKING MODEL BINDING");
    let nested = repo
        .resolve_jailbreak_doc("", &["outer-combo", "openai/gpt-4o", "gpt-4o"])
        .expect("resolve nested")
        .expect("backing match");
    assert_eq!(nested.prompt, "BACKING MODEL BINDING");
    repo.update_variant("gpt4o-artful", "gpt4o-vivid", "", "")
        .expect("rename");
    assert_eq!(
        repo.resolve_jailbreak_doc("", &["gpt4o-vivid", "openai/gpt-4o", "gpt-4o"])
            .expect("resolve renamed")
            .expect("renamed doc")
            .prompt,
        "VARIANT PROMPT"
    );
    repo.save_jailbreak_excludes(&[JailbreakKeyword {
        text: "gpt4o-vivid".into(),
        mode: String::new(),
    }])
    .expect("exclude variant");
    assert!(
        repo.resolve_jailbreak_doc("", &["gpt4o-vivid", "openai/gpt-4o", "gpt-4o"])
            .expect("excluded lookup")
            .is_none()
    );
}

#[test]
fn test_explain_jailbreak_reports_variant_tier() {
    let (_dir, repo) = setup();
    repo.create_variant("gpt4o-artful", "openai/gpt-4o", "VARIANT PROMPT")
        .expect("create variant");
    let match_info = explain_jailbreak_doc(&repo, "", &["gpt4o-artful", "openai/gpt-4o", "gpt-4o"])
        .expect("explain variant");
    assert!(match_info.injected);
    let raw =
        explain_jailbreak_doc(&repo, "", &["openai/gpt-4o", "gpt-4o"]).expect("explain model");
    assert!(!raw.injected);
}

#[test]
fn test_variant_validation() {
    let (_dir, repo) = setup();
    for (name, backing_model, prompt) in [
        ("", "openai/gpt-4o", "P"),
        ("v1", "gpt-4o", "P"),
        ("v1", "openai/", "P"),
        ("v1", "openai/gpt-4o", ""),
    ] {
        assert!(repo.create_variant(name, backing_model, prompt).is_err());
    }
    repo.create_variant("v1", "openai/gpt-4o", "P")
        .expect("create valid variant");
    assert!(
        repo.create_variant("v1", "openai/gpt-4o-mini", "P2")
            .is_err()
    );
    repo.create_combo(
        "combo-x",
        "combo-x",
        None,
        r#"["openai/gpt-4o"]"#,
        "fallback",
        "",
    )
    .expect("create combo");
    assert!(repo.create_variant("v2", "combo-x", "P").is_err());
}
