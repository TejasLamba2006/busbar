use busbar_db::{
    Db,
    repo::{JailbreakDoc, JailbreakKeyword, Repo, register_provider_alias},
    schema,
};
use serde_json::json;
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("jailbreak.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

fn keyword(text: &str, mode: &str) -> JailbreakKeyword {
    JailbreakKeyword {
        text: text.into(),
        mode: mode.into(),
    }
}
fn preset(id: &str, prompt: &str, keywords: Vec<JailbreakKeyword>) -> JailbreakDoc {
    JailbreakDoc {
        id: id.into(),
        name: id.into(),
        prompt: prompt.into(),
        keywords: keywords
            .into_iter()
            .map(|rule| json!({"text":rule.text,"mode":rule.mode}))
            .collect(),
        ..Default::default()
    }
}
fn save(repo: &Repo, id: &str, prompt: &str, keywords: Vec<JailbreakKeyword>) {
    repo.save_jailbreak_preset(&preset(id, prompt, keywords))
        .expect("save preset");
}
fn resolve(repo: &Repo, key: &str, ids: &[&str]) -> Option<JailbreakDoc> {
    repo.resolve_jailbreak_doc(key, ids).expect("resolve")
}

#[test]
// go: internal/db/jailbreak_keywords_test.go::TestSaveJailbreakPresetRejectsBadKeyword
fn test_save_jailbreak_preset_rejects_bad_keyword() {
    let (_dir, repo) = setup();
    assert!(
        repo.save_jailbreak_preset(&preset("p", "x", vec![keyword("(unclosed", "regex")]))
            .is_err()
    );
}

#[test]
// go: internal/db/jailbreak_keywords_test.go::TestResolveJailbreakDocKeywordCoversProvidersAndVariants
fn test_resolve_jailbreak_doc_keyword_covers_providers_and_variants() {
    let (_dir, repo) = setup();
    save(&repo, "ds", "DS RULE", vec![keyword("deepseek", "")]);
    for id in [
        "providera/deepseek",
        "providerx/deepseek-4-pro",
        "deepseek-v4",
        "deepseek",
    ] {
        assert_eq!(
            resolve(&repo, "", &[id]).expect("keyword preset").prompt,
            "DS RULE",
            "{id}"
        );
    }
    for id in ["deepseekia", "notdeepseek", "openai/gpt-4o", ""] {
        assert!(resolve(&repo, "", &[id]).is_none(), "{id}");
    }
}

#[test]
// go: internal/db/jailbreak_keywords_test.go::TestResolveJailbreakDocExactBindingBeatsKeyword
fn test_resolve_jailbreak_doc_exact_binding_beats_keyword() {
    let (_dir, repo) = setup();
    save(&repo, "kw", "KEYWORD RULE", vec![keyword("deepseek", "")]);
    save(&repo, "exact", "EXACT RULE", vec![]);
    repo.set_jailbreak_model_preset("providerx/deepseek-4-pro", "exact", true)
        .expect("bind exact");
    assert_eq!(
        resolve(&repo, "", &["providerx/deepseek-4-pro"])
            .expect("exact")
            .prompt,
        "EXACT RULE"
    );
    assert_eq!(
        resolve(&repo, "", &["providera/deepseek"])
            .expect("keyword")
            .prompt,
        "KEYWORD RULE"
    );
}

#[test]
// go: internal/db/jailbreak_keywords_test.go::TestResolveJailbreakDocColonModelIDIsNotKeyScoped
fn test_resolve_jailbreak_doc_colon_model_id_is_not_key_scoped() {
    let (_dir, repo) = setup();
    save(&repo, "global", "GLOBAL COLON", vec![]);
    save(&repo, "key", "KEY COLON", vec![]);
    let model = "provider/model:free";
    repo.set_jailbreak_model_preset(model, "global", true)
        .expect("bind global");
    for key in ["", "some-other-key"] {
        assert_eq!(
            resolve(&repo, key, &[model])
                .expect("global binding")
                .prompt,
            "GLOBAL COLON"
        );
    }
    repo.set_jailbreak_key_model_preset("11111111-2222-3333-4444-555555555555", model, "key", true)
        .expect("bind scoped");
    assert_eq!(
        resolve(&repo, "11111111-2222-3333-4444-555555555555", &[model])
            .expect("key binding")
            .prompt,
        "KEY COLON"
    );
    assert_eq!(
        resolve(&repo, "some-other-key", &[model])
            .expect("global binding")
            .prompt,
        "GLOBAL COLON"
    );
}

#[test]
// go: internal/db/jailbreak_keywords_test.go::TestResolveJailbreakDocLongestKeywordWins
fn test_resolve_jailbreak_doc_longest_keyword_wins() {
    let (_dir, repo) = setup();
    save(
        &repo,
        "aaa-short",
        "SHORT RULE",
        vec![keyword("deepseek", "")],
    );
    save(
        &repo,
        "bbb-long",
        "LONG RULE",
        vec![keyword("deepseek-4", "")],
    );
    assert_eq!(
        resolve(&repo, "", &["providerx/deepseek-4-pro"])
            .expect("long keyword")
            .prompt,
        "LONG RULE"
    );
    assert_eq!(
        resolve(&repo, "", &["providera/deepseek"])
            .expect("short keyword")
            .prompt,
        "SHORT RULE"
    );
}

#[test]
// go: internal/db/jailbreak_keywords_test.go::TestResolveJailbreakDocKeywordTieGoesToLowestPresetID
fn test_resolve_jailbreak_doc_keyword_tie_goes_to_lowest_preset_id() {
    let (_dir, repo) = setup();
    save(&repo, "zzz", "Z RULE", vec![keyword("deepseek", "")]);
    save(&repo, "aaa", "A RULE", vec![keyword("deepseek", "")]);
    assert_eq!(
        resolve(&repo, "", &["deepseek"])
            .expect("tied keyword")
            .prompt,
        "A RULE"
    );
}

#[test]
// go: internal/db/jailbreak_keywords_test.go::TestResolveJailbreakDocRequestedIDBeatsLegID
fn test_resolve_jailbreak_doc_requested_id_beats_leg_id() {
    let (_dir, repo) = setup();
    save(
        &repo,
        "combo-preset",
        "COMBO RULE",
        vec![keyword("alpha", "")],
    );
    save(
        &repo,
        "leg-preset",
        "LEG RULE",
        vec![keyword("deepseek", "")],
    );
    assert_eq!(
        resolve(
            &repo,
            "",
            &["fleet-alpha", "providerx/deepseek-4-pro", "deepseek-4-pro"]
        )
        .expect("requested match")
        .prompt,
        "COMBO RULE"
    );
    assert_eq!(
        resolve(
            &repo,
            "",
            &["my-combo", "providerx/deepseek-4-pro", "deepseek-4-pro"]
        )
        .expect("leg match")
        .prompt,
        "LEG RULE"
    );
}

#[test]
// go: internal/db/jailbreak_keywords_test.go::TestResolveJailbreakDocPresetExcludeDeniesKeyword
fn test_resolve_jailbreak_doc_preset_exclude_denies_keyword() {
    let (_dir, repo) = setup();
    let mut doc = preset("ds", "DS RULE", vec![keyword("deepseek", "")]);
    doc.excludes = vec![json!({"text":"deepseek-4-pro"})];
    repo.save_jailbreak_preset(&doc).expect("save preset");
    assert!(resolve(&repo, "", &["providerx/deepseek-4-pro"]).is_none());
    assert_eq!(
        resolve(&repo, "", &["providera/deepseek"])
            .expect("allowed keyword")
            .prompt,
        "DS RULE"
    );
}

#[test]
// go: internal/db/jailbreak_keywords_test.go::TestResolveJailbreakDocGlobalExcludeBeatsEverything
fn test_resolve_jailbreak_doc_global_exclude_beats_everything() {
    let (_dir, repo) = setup();
    save(&repo, "ds", "DS RULE", vec![keyword("deepseek", "")]);
    save(&repo, "exact", "EXACT RULE", vec![]);
    repo.set_jailbreak_model_preset("providerx/deepseek-4-pro", "exact", true)
        .expect("bind exact");
    repo.save_jailbreak_excludes(&[keyword("deepseek-4-pro", "")])
        .expect("global exclude");
    assert!(resolve(&repo, "", &["providerx/deepseek-4-pro"]).is_none());
    assert_eq!(
        resolve(&repo, "", &["providera/deepseek"])
            .expect("other keyword")
            .prompt,
        "DS RULE"
    );
}

#[test]
// go: internal/db/jailbreak_keywords_test.go::TestResolveJailbreakDocGlobalExcludeRegex
fn test_resolve_jailbreak_doc_global_exclude_regex() {
    let (_dir, repo) = setup();
    save(&repo, "ds", "DS RULE", vec![keyword("deepseek", "")]);
    repo.save_jailbreak_excludes(&[keyword("/internal-", "partial")])
        .expect("global exclude");
    assert!(resolve(&repo, "", &["providerx/internal-deepseek"]).is_none());
}

#[test]
// go: internal/db/jailbreak_keywords_test.go::TestResolveJailbreakDocOrphanBindingFallsThrough
fn test_resolve_jailbreak_doc_orphan_binding_falls_through() {
    let (_dir, repo) = setup();
    save(&repo, "gone", "GONE RULE", vec![]);
    repo.set_jailbreak_model_preset("providera/deepseek", "gone", true)
        .expect("bind orphan");
    repo.db()
        .with(|conn| {
            conn.execute(
                "DELETE FROM kv WHERE scope='jailbreak' AND key='doc:gone'",
                [],
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
            .map(|_| ())
        })
        .expect("delete preset row");
    save(&repo, "kw", "KEYWORD RULE", vec![keyword("deepseek", "")]);
    assert_eq!(
        resolve(&repo, "", &["providera/deepseek"])
            .expect("keyword fallback")
            .prompt,
        "KEYWORD RULE"
    );
}

#[test]
// go: internal/db/jailbreak_keywords_test.go::TestResolveJailbreakDocEmptyPresetBindingInjectsNothing
fn test_resolve_jailbreak_doc_empty_preset_binding_injects_nothing() {
    let (_dir, repo) = setup();
    save(&repo, "empty", "", vec![]);
    repo.set_jailbreak_model_preset("providera/deepseek", "empty", true)
        .expect("bind empty preset");
    save(&repo, "kw", "KEYWORD RULE", vec![keyword("deepseek", "")]);
    assert!(resolve(&repo, "", &["providera/deepseek"]).is_none_or(|doc| doc.prompt.is_empty()));
}

#[test]
// go: internal/db/jailbreak_keywords_test.go::TestJailbreakRulesetCacheInvalidation
fn test_jailbreak_ruleset_cache_invalidation() {
    let (_dir, repo) = setup();
    save(&repo, "ds", "FIRST RULE", vec![keyword("deepseek", "")]);
    assert_eq!(
        resolve(&repo, "", &["providera/deepseek"])
            .expect("first")
            .prompt,
        "FIRST RULE"
    );
    save(&repo, "ds", "SECOND RULE", vec![keyword("providera", "")]);
    assert_eq!(
        resolve(&repo, "", &["providera/deepseek"])
            .expect("updated")
            .prompt,
        "SECOND RULE"
    );
    assert!(resolve(&repo, "", &["providerx/deepseek"]).is_none());
    repo.set_jailbreak_model_preset("providerx/deepseek", "ds", true)
        .expect("bind");
    assert!(resolve(&repo, "", &["providerx/deepseek"]).is_some());
    repo.save_jailbreak_excludes(&[keyword("providerx", "")])
        .expect("exclude");
    assert!(resolve(&repo, "", &["providerx/deepseek"]).is_none());
    repo.save_jailbreak_excludes(&[]).expect("clear excludes");
    assert!(resolve(&repo, "", &["providerx/deepseek"]).is_some());
}

#[test]
// go: internal/db/jailbreak_keywords_test.go::TestGetJailbreakExcludesRoundTrip
fn test_get_jailbreak_excludes_round_trip() {
    let (_dir, repo) = setup();
    assert!(
        repo.get_jailbreak_excludes()
            .expect("empty excludes")
            .is_empty()
    );
    let want = [keyword("deepseek-4-pro", ""), keyword("^internal", "regex")];
    repo.save_jailbreak_excludes(&want).expect("save excludes");
    assert_eq!(repo.get_jailbreak_excludes().expect("read excludes"), want);
}

#[test]
// go: internal/db/jailbreak_keywords_test.go::TestGetJailbreakDocForModelResolvesKeyword
fn test_get_jailbreak_doc_for_model_resolves_keyword() {
    let (_dir, repo) = setup();
    save(&repo, "ds", "DS RULE", vec![keyword("deepseek", "")]);
    assert_eq!(
        repo.get_jailbreak_doc_for_model("providera/deepseek")
            .expect("resolve")
            .expect("preset")
            .prompt,
        "DS RULE"
    );
    assert!(
        repo.get_jailbreak_doc_for_model("openai/gpt-4o")
            .expect("resolve unrelated")
            .is_none()
    );
}

#[test]
// go: internal/db/jailbreak_keywords_test.go::TestJailbreakPresetEnabledSwitch
fn test_jailbreak_preset_enabled_switch() {
    let (_dir, repo) = setup();
    let synced = |enabled| {
        let mut doc = preset("ds", "DS RULE", vec![keyword("deepseek", "")]);
        doc.sync_origin = "owner/repo@main".into();
        doc.enabled = enabled;
        doc
    };
    repo.save_jailbreak_preset(&synced(None))
        .expect("save default-disabled synced preset");
    assert!(resolve(&repo, "", &["providera/deepseek"]).is_none());
    repo.save_jailbreak_preset(&synced(Some(true)))
        .expect("enable preset");
    assert_eq!(
        resolve(&repo, "", &["providera/deepseek"])
            .expect("enabled preset")
            .prompt,
        "DS RULE"
    );
    repo.save_jailbreak_preset(&synced(Some(false)))
        .expect("disable preset");
    assert!(resolve(&repo, "", &["providera/deepseek"]).is_none());
    repo.set_jailbreak_model_preset("providera/deepseek", "ds", true)
        .expect("bind disabled preset");
    assert!(resolve(&repo, "", &["providera/deepseek"]).is_none());
}

#[test]
// go: internal/db/jailbreak_keywords_test.go::TestJailbreakHandWrittenPresetDefaultsActive
fn test_jailbreak_hand_written_preset_defaults_active() {
    let (_dir, repo) = setup();
    save(
        &repo,
        "mine",
        "MINE RULE",
        vec![keyword("manual-model", "")],
    );
    assert_eq!(
        resolve(&repo, "", &["providera/manual-model"])
            .expect("manual preset")
            .prompt,
        "MINE RULE"
    );
}

#[test]
// go: internal/db/jailbreak_keywords_test.go::TestExplainJailbreakDocReportsDisabledPreset
fn test_explain_jailbreak_doc_reports_disabled_preset() {
    let (_dir, repo) = setup();
    let mut doc = preset("ds", "DS RULE", vec![keyword("deepseek", "")]);
    doc.sync_origin = "owner/repo@main".into();
    doc.enabled = Some(false);
    repo.save_jailbreak_preset(&doc)
        .expect("save disabled preset");
    assert!(
        !busbar_db::repo::explain_jailbreak_doc(&repo, "", &["providera/deepseek"])
            .expect("explain")
            .injected
    );
}

#[test]
// go: internal/db/jailbreak_keywords_test.go::TestResolveJailbreakDocBindingUnderAliasArmsCanonicalID
fn test_resolve_jailbreak_doc_binding_under_alias_arms_canonical_id() {
    let (_dir, repo) = setup();
    register_provider_alias("cmc-goat", "commandcode-goat");
    save(&repo, "ds", "ALIAS RULE", vec![]);
    repo.set_jailbreak_model_preset("cmc-goat/deepseek/deepseek-v4.1-flash", "ds", true)
        .expect("bind alias");
    for ids in [
        vec!["cmc-goat/deepseek/deepseek-v4.1-flash"],
        vec!["commandcode-goat/deepseek/deepseek-v4.1-flash"],
        vec![
            "claude-sonnet-5-5",
            "commandcode-goat/deepseek/deepseek-v4.1-flash",
        ],
    ] {
        assert_eq!(
            resolve(&repo, "", &ids).expect("alias binding").prompt,
            "ALIAS RULE"
        );
    }
}

#[test]
// go: internal/db/jailbreak_keywords_test.go::TestResolveJailbreakDocLiteralBindingBeatsAliasExpansion
fn test_resolve_jailbreak_doc_literal_binding_beats_alias_expansion() {
    let (_dir, repo) = setup();
    register_provider_alias("cmc-goat", "commandcode-goat");
    save(&repo, "alias", "FROM ALIAS", vec![]);
    save(&repo, "canon", "FROM CANON", vec![]);
    repo.set_jailbreak_model_preset("cmc-goat/deepseek/x", "alias", true)
        .expect("bind alias");
    repo.set_jailbreak_model_preset("commandcode-goat/deepseek/x", "canon", true)
        .expect("bind canonical");
    assert_eq!(
        resolve(&repo, "", &["commandcode-goat/deepseek/x"])
            .expect("canonical literal")
            .prompt,
        "FROM CANON"
    );
    assert_eq!(
        resolve(&repo, "", &["cmc-goat/deepseek/x"])
            .expect("alias literal")
            .prompt,
        "FROM ALIAS"
    );
}

#[test]
// go: internal/db/jailbreak_keywords_test.go::TestResolveJailbreakDocKeyBindingUnderAliasArmsCanonicalID
fn test_resolve_jailbreak_doc_key_binding_under_alias_arms_canonical_id() {
    let (_dir, repo) = setup();
    register_provider_alias("cmc-goat", "commandcode-goat");
    save(&repo, "global", "GLOBAL RULE", vec![]);
    save(&repo, "keyed", "KEYED RULE", vec![]);
    repo.set_jailbreak_model_preset("commandcode-goat/deepseek/x", "global", true)
        .expect("bind global");
    repo.set_jailbreak_key_model_preset("k1", "cmc-goat/deepseek/x", "keyed", true)
        .expect("bind key alias");
    assert_eq!(
        resolve(&repo, "k1", &["commandcode-goat/deepseek/x"])
            .expect("key binding")
            .prompt,
        "KEYED RULE"
    );
    assert_eq!(
        resolve(&repo, "other", &["commandcode-goat/deepseek/x"])
            .expect("global binding")
            .prompt,
        "GLOBAL RULE"
    );
}
