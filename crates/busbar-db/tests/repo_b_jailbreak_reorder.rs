use busbar_db::{
    Db,
    repo::{JailbreakDoc, Repo},
    schema,
};

#[test]
fn test_reorder_jailbreak_presets_skips_missing_without_wiping_default() {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("jailbreak.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    let repo = Repo::new(db);
    repo.save_jailbreak_doc(&JailbreakDoc {
        id: "default".into(),
        name: "Default".into(),
        prompt: "keep default prompt".into(),
        ..Default::default()
    })
    .expect("save default");
    repo.save_jailbreak_preset(&JailbreakDoc {
        id: "coder".into(),
        name: "Coder".into(),
        prompt: "coder prompt".into(),
        ..Default::default()
    })
    .expect("save coder");
    repo.reorder_jailbreak_presets(&["deleted-preset".into(), "coder".into()])
        .expect("reorder presets");
    assert_eq!(
        repo.get_jailbreak_doc().expect("get default").prompt,
        "keep default prompt"
    );
    assert_eq!(
        repo.get_jailbreak_preset("coder")
            .expect("get coder")
            .expect("coder row")
            .order,
        2
    );
}
