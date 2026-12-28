use super::*;

fn rule(pattern: &str) -> Rule {
    Rule {
        id: String::new(),
        pattern: pattern.into(),
        mode: MODE_GLOB.into(),
        effect: EFFECT_INCLUDE.into(),
        enabled: true,
        max_members: DEFAULT_MAX_MEMBERS,
        all_kinds: false,
        resolved: vec![],
        excluded: vec![],
    }
}
fn candidate(id: &str, kind: &str, addable: bool, live: bool) -> Candidate {
    let (alias, bare) = id.split_once('/').map_or(("", id), |(a, b)| (a, b));
    Candidate {
        id: id.into(),
        bare: bare.into(),
        alt_id: alias.into(),
        kind: kind.into(),
        addable,
        live,
    }
}

#[test]
fn validation_modes_and_explicit_unlimited_cap_are_preserved() {
    let cases = [
        (rule(" "), "EMPTY_PATTERN"),
        (rule("!x"), "INVALID_RULE_PATTERN"),
        (rule("-x"), "INVALID_RULE_PATTERN"),
    ];
    for (value, code) in cases {
        assert_eq!(validate(&value).unwrap_err().code, code);
    }
    let mut bad = rule("x");
    bad.mode = MODE_REGEX.into();
    assert_eq!(validate(&bad).unwrap_err().code, "INVALID_REGEX");
    bad.pattern = "re:[".into();
    assert_eq!(validate(&bad).unwrap_err().code, "INVALID_REGEX");
    bad = rule("x");
    bad.mode = "sql".into();
    assert_eq!(validate(&bad).unwrap_err().code, "INVALID_RULE_MODE");
    bad = rule("x");
    bad.effect = "maybe".into();
    assert_eq!(validate(&bad).unwrap_err().code, "INVALID_RULE_EFFECT");
    bad = rule("x");
    bad.max_members = -1;
    assert_eq!(validate(&bad).unwrap_err().code, "INVALID_RULE_LIMIT");
    assert_eq!(
        parse_rules(r#"[{"pattern":"p/*","maxMembers":0}]"#).unwrap()[0].max_members,
        0
    );
}

#[test]
fn parser_normalizes_empty_double_encoded_invalid_and_roundtrip() {
    for raw in ["", " ", "[]", "null", r#""[]""#] {
        assert!(parse_rules(raw).unwrap().is_empty(), "{raw}");
    }
    let rules = parse_rules(r#"[{"pattern":"deep*","enabled":false}]"#).unwrap();
    assert_eq!(rules[0].id, "r1");
    assert!(!rules[0].enabled);
    assert_eq!(
        parse_rules(&serde_json::to_string(r#"[{"pattern":"deep"}]"#).unwrap()).unwrap()[0].mode,
        MODE_GLOB
    );
    assert!(
        parse_rules("{not-json")
            .unwrap_err()
            .to_string()
            .starts_with("smart: stored rules unreadable:")
    );
    let encoded = encode_rules(&rules).unwrap();
    assert_eq!(parse_rules(&encoded).unwrap(), rules);
    assert!(!busbar_db::repo::combo_rules_present("null"));
    assert!(busbar_db::repo::combo_rules_present("[{}]"));
}

#[test]
fn rules_match_all_spellings_and_reconcile_live_denied_unreachable_and_kinds() {
    let models = vec!["deepseek/deepseek-v4".into()];
    let mut r = rule("deep");
    r.mode = MODE_KEYWORD.into();
    assert_eq!(
        reconcile(&[], &[r], &[candidate("ds/deepseek-v4", "llm", true, true)])
            .unwrap()
            .0
            .len(),
        1
    );
    let mut exclude = rule("*preview*");
    exclude.effect = EFFECT_EXCLUDE.into();
    let include = rule("ds/*");
    let cs = vec![
        candidate("ds/chat", "llm", true, true),
        candidate("ds/chat-preview", "llm", true, true),
    ];
    assert_eq!(
        reconcile(&[], &[include, exclude], &cs).unwrap().0,
        ["ds/chat"]
    );
    let frozen = rule("ds/*");
    assert_eq!(
        reconcile(
            &models,
            &[frozen],
            &[candidate("deepseek/deepseek-v4", "llm", false, true)]
        )
        .unwrap()
        .0,
        models
    );
    let mut embed = rule("ds/*");
    assert_eq!(
        reconcile(
            &[],
            &[embed.clone()],
            &[
                candidate("ds/chat", "llm", true, true),
                candidate("ds/embed", "embedding", true, true)
            ]
        )
        .unwrap()
        .0,
        ["ds/chat"]
    );
    embed.all_kinds = true;
    assert_eq!(
        reconcile(
            &[],
            &[embed],
            &[
                candidate("ds/chat", "llm", true, true),
                candidate("ds/embed", "embedding", true, true)
            ]
        )
        .unwrap()
        .0
        .len(),
        2
    );
}

fn full_rule(id: &str, pattern: &str, effect: &str, enabled: bool, max: i64) -> Rule {
    Rule {
        id: id.into(),
        pattern: pattern.into(),
        mode: MODE_GLOB.into(),
        effect: effect.into(),
        enabled,
        max_members: max,
        all_kinds: false,
        resolved: vec![],
        excluded: vec![],
    }
}
fn inc(id: &str, pattern: &str, max: i64) -> Rule {
    full_rule(id, pattern, EFFECT_INCLUDE, true, max)
}
fn strs(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}
fn llm(id: &str) -> Candidate {
    candidate(id, KIND_LLM, true, true)
}

// go: internal/combos/smart/smart_test.go::TestValidate
#[test]
fn validate_codes() {
    let mk = |pattern: &str, mode: &str, effect: &str, max: i64| {
        let mut r = full_rule("", pattern, effect, true, max);
        r.mode = mode.into();
        r
    };
    let cases = [
        (mk("kenari/deepseek*", MODE_GLOB, EFFECT_INCLUDE, 20), ""),
        (mk("deepseek", MODE_KEYWORD, EFFECT_INCLUDE, 20), ""),
        (
            mk(r"re:^kenari/deepseek-v\d+$", MODE_REGEX, EFFECT_INCLUDE, 20),
            "",
        ),
        (mk("*preview*", MODE_GLOB, EFFECT_EXCLUDE, 20), ""),
        (mk("  ", MODE_GLOB, EFFECT_INCLUDE, 0), "EMPTY_PATTERN"),
        (
            mk("!deepseek", MODE_GLOB, EFFECT_INCLUDE, 0),
            "INVALID_RULE_PATTERN",
        ),
        (
            mk("-deepseek", MODE_GLOB, EFFECT_INCLUDE, 0),
            "INVALID_RULE_PATTERN",
        ),
        (
            mk("^kenari/", MODE_REGEX, EFFECT_INCLUDE, 0),
            "INVALID_REGEX",
        ),
        (
            mk("re:^kenari/(unclosed", MODE_REGEX, EFFECT_INCLUDE, 0),
            "INVALID_REGEX",
        ),
        (mk("x", "sql", EFFECT_INCLUDE, 0), "INVALID_RULE_MODE"),
        (mk("x", MODE_GLOB, "maybe", 0), "INVALID_RULE_EFFECT"),
        (mk("x", MODE_GLOB, EFFECT_INCLUDE, -1), "INVALID_RULE_LIMIT"),
    ];
    for (rule, want) in cases {
        let code = validate(&rule).err().map_or("", |e| e.code);
        assert_eq!(code, want, "{rule:?}");
    }
}

// go: internal/combos/smart/smart_test.go::TestParseRulesDefaults
#[test]
fn parse_rules_defaults() {
    for raw in ["", "   ", "[]", "null"] {
        assert!(parse_rules(raw).unwrap().is_empty(), "{raw:?}");
    }
    let rules = parse_rules(r#"[{"pattern":"deepseek"}]"#).unwrap();
    assert_eq!(rules.len(), 1);
    let r = &rules[0];
    assert!(r.enabled);
    assert_eq!(r.max_members, DEFAULT_MAX_MEMBERS);
    assert_eq!(r.mode, MODE_GLOB);
    assert_eq!(r.effect, EFFECT_INCLUDE);
    assert_eq!(r.id, "r1");
}

// go: internal/combos/smart/smart_test.go::TestParseRules
#[test]
fn parse_rules_table() {
    let ok = [
        ("", 0),
        ("[]", 0),
        ("null", 0),
        (r#"[{"pattern":"deepseek"}]"#, 1),
        (r#""[{\"pattern\":\"deepseek\"}]""#, 1),
        (r#""[]""#, 0),
    ];
    for (raw, len) in ok {
        let rules = parse_rules(raw).unwrap_or_else(|e| panic!("{raw}: {e}"));
        assert_eq!(rules.len(), len, "{raw}");
        if len > 0 {
            assert_eq!(rules[0].pattern, "deepseek");
        }
    }
    for raw in ["{not-valid-json", "[123]", r#""invalid-inner-json""#] {
        let err = parse_rules(raw).expect_err(raw).to_string();
        assert!(
            err.contains("smart: stored rules unreadable: "),
            "{raw}: {err}"
        );
    }
}

// go: internal/combos/smart/smart_test.go::TestEncodeRulesRoundTrip
#[test]
fn encode_rules_round_trip() {
    assert_eq!(encode_rules(&[]).unwrap(), "[]");
    let mut rule = inc("r1", "a*", 5);
    rule.resolved = strs(&["x/y"]);
    let out = parse_rules(&encode_rules(&[rule]).unwrap()).unwrap();
    assert!(out.len() == 1 && out[0].pattern == "a*" && out[0].max_members == 5);
    assert_eq!(out[0].resolved, ["x/y"]);
}

// go: internal/combos/smart/smart_test.go::TestDecodeRulesFromRequestBody
#[test]
fn decode_rules_from_request_body() {
    let rules = decode_rules(&serde_json::json!([
        {"pattern": "deepseek", "mode": "keyword"},
        {"pattern": "re:^x/", "mode": "regex", "enabled": false, "maxMembers": 0}
    ]))
    .unwrap();
    assert_eq!(rules.len(), 2);
    assert!(rules[0].enabled && rules[0].mode == MODE_KEYWORD);
    assert!(!rules[1].enabled && rules[1].max_members == 0);
    assert_eq!(rules[1].id, "r2");
}

// go: internal/combos/smart/smart_test.go::TestMatchModes
#[test]
fn match_modes() {
    let mk = |pattern: &str, mode: &str| {
        let mut r = inc("x", pattern, 0);
        r.mode = mode.into();
        r
    };
    let glob = mk("kenari/deepseek*", MODE_GLOB);
    let globstar = mk("*deepseek*", MODE_GLOB);
    let keyword = mk("DEEPSEEK", MODE_KEYWORD);
    let regex = mk(r"re:^kenari/deepseek-v\d+$", MODE_REGEX);
    let cases = [
        (&glob, "kenari/deepseek-v4", true),
        (&glob, "other/deepseek-v4", false),
        (&globstar, "other/deepseek-v4", true),
        (&keyword, "kenari/deepseek-v4", true),
        (&keyword, "kenari/glm-5", false),
        (&regex, "kenari/deepseek-v4", true),
        (&regex, "kenari/deepseek-v4-preview", false),
    ];
    for (rule, id, want) in cases {
        assert_eq!(matches(rule, &llm(id)), want, "{} vs {id}", rule.pattern);
    }
}

// go: internal/combos/smart/smart_test.go::TestReconcileAddsMatchingModel
#[test]
fn reconcile_adds_matching_model() {
    let rules = [inc("r1", "kenari/deepseek*", 20)];
    let candidates = [llm("kenari/deepseek-v4")];
    let (models, got, changed) = reconcile(&[], &rules, &candidates).unwrap();
    assert!(changed);
    assert_eq!(models, ["kenari/deepseek-v4"]);
    assert_eq!(got[0].resolved, ["kenari/deepseek-v4"]);
    let (again, _, changed) = reconcile(&models, &got, &candidates).unwrap();
    assert!(!changed, "reconcile is not idempotent");
    assert_eq!(again, models);
}

// go: internal/combos/smart/smart_test.go::TestReconcilePrunesDeadMember
#[test]
fn reconcile_prunes_dead_member() {
    let mut rule = inc("r1", "kenari/deepseek*", 20);
    rule.resolved = strs(&["kenari/deepseek-v4"]);
    let (models, got, changed) = reconcile(&strs(&["kenari/deepseek-v4"]), &[rule], &[]).unwrap();
    assert!(changed && models.is_empty());
    assert!(got[0].resolved.is_empty());
}

// go: internal/combos/smart/smart_test.go::TestReconcileKeepsUnreachableMember
#[test]
fn reconcile_keeps_unreachable_member() {
    let mut rule = inc("r1", "kenari/*", 20);
    rule.resolved = strs(&["kenari/deepseek-v4"]);
    let candidates = [candidate("kenari/deepseek-v4", KIND_LLM, false, true)];
    let (models, _, changed) =
        reconcile(&strs(&["kenari/deepseek-v4"]), &[rule], &candidates).unwrap();
    assert!(!changed);
    assert_eq!(models, ["kenari/deepseek-v4"]);
}

// go: internal/combos/smart/smart_test.go::TestReconcileKeepsAlternateSpelling
#[test]
fn reconcile_keeps_alternate_spelling() {
    let mut rule = inc("r1", "ds/*", 20);
    rule.resolved = strs(&["deepseek/deepseek-chat"]);
    let candidates = [Candidate {
        id: "ds/deepseek-chat".into(),
        bare: "deepseek-chat".into(),
        alt_id: "deepseek/deepseek-chat".into(),
        kind: KIND_LLM.into(),
        addable: true,
        live: true,
    }];
    let (models, _, changed) =
        reconcile(&strs(&["deepseek/deepseek-chat"]), &[rule], &candidates).unwrap();
    assert!(!changed);
    assert_eq!(models, ["deepseek/deepseek-chat"]);
}

// go: internal/combos/smart/smart_test.go::TestReconcileCap
#[test]
fn reconcile_cap() {
    let candidates = [llm("ds/a"), llm("ds/b"), llm("ds/c")];
    let (models, got, _) = reconcile(&[], &[inc("r1", "ds/*", 2)], &candidates).unwrap();
    assert_eq!(models.len(), 2);
    assert_eq!(got[0].resolved, ["ds/a", "ds/b"]);
}

// go: internal/combos/smart/smart_test.go::TestReconcileExcludeWins
#[test]
fn reconcile_exclude_wins() {
    let rules = [
        inc("r1", "ds/*", 20),
        full_rule("r2", "*preview*", EFFECT_EXCLUDE, true, 20),
    ];
    let candidates = [llm("ds/chat"), llm("ds/chat-preview")];
    assert_eq!(reconcile(&[], &rules, &candidates).unwrap().0, ["ds/chat"]);
}

// go: internal/combos/smart/smart_test.go::TestReconcileRemembersManualRemoval
#[test]
fn reconcile_remembers_manual_removal() {
    let mut rule = inc("r1", "ds/*", 20);
    rule.resolved = strs(&["ds/a", "ds/b"]);
    let candidates = [llm("ds/a"), llm("ds/b")];
    let (models, got, changed) = reconcile(&strs(&["ds/a"]), &[rule], &candidates).unwrap();
    assert!(changed);
    assert_eq!(models, ["ds/a"]);
    assert!(got[0].excluded.contains(&"ds/b".to_owned()));
    let (again, _, changed) = reconcile(&models, &got, &candidates).unwrap();
    assert!(!changed);
    assert!(!again.contains(&"ds/b".to_owned()));
}

// go: internal/combos/smart/smart_test.go::TestReconcileKindGate
#[test]
fn reconcile_kind_gate() {
    let candidates = [
        llm("ds/chat"),
        candidate("ds/text-embedding-3", "embedding", true, true),
    ];
    let (models, _, _) = reconcile(&[], &[inc("r1", "ds/*", 20)], &candidates).unwrap();
    assert_eq!(models, ["ds/chat"]);
    let mut wide = inc("r1", "ds/*", 20);
    wide.all_kinds = true;
    assert_eq!(reconcile(&[], &[wide], &candidates).unwrap().0.len(), 2);
}

// go: internal/combos/smart/smart_test.go::TestReconcileDisabledRuleFreezes
#[test]
fn reconcile_disabled_rule_freezes() {
    let mut rule = full_rule("r1", "ds/*", EFFECT_INCLUDE, false, 20);
    rule.resolved = strs(&["ds/a"]);
    let (models, got, changed) = reconcile(&strs(&["ds/a"]), &[rule], &[llm("ds/b")]).unwrap();
    assert!(!changed);
    assert_eq!(models, ["ds/a"]);
    assert_eq!(got[0].resolved, ["ds/a"]);
}

// go: internal/combos/smart/smart_test.go::TestAutoMembers
#[test]
fn auto_members_only_enabled_include_claims() {
    let mut r1 = inc("r1", "a/*", 0);
    r1.resolved = strs(&["a/1", "a/2"]);
    let mut r2 = full_rule("r2", "b/*", EFFECT_INCLUDE, false, 0);
    r2.resolved = strs(&["b/1"]);
    let r3 = full_rule("r3", "c/*", EFFECT_EXCLUDE, true, 0);
    assert_eq!(auto_members(&[r1, r2, r3]), ["a/1", "a/2"]);
}

// go: internal/combos/smart/smart_test.go::TestPreview
#[test]
fn preview_reports_added_capped_and_pins() {
    let res = preview(
        &strs(&["pinned/x"]),
        &[inc("r1", "ds/*", 1)],
        &[llm("ds/a"), llm("ds/b")],
    )
    .unwrap();
    assert_eq!(res.added, ["ds/a"]);
    assert_eq!(res.rules.len(), 1);
    let rp = &res.rules[0];
    assert!(rp.capped && rp.matched == 2 && rp.applied == 1);
    assert!(res.models.contains(&"pinned/x".to_owned()));
}

// go: internal/combos/smart/smart_test.go::TestReconcileManualRemovalHoldsUnderEverySpelling
#[test]
fn reconcile_manual_removal_holds_under_every_spelling() {
    let cand = |id: &str, bare: &str, alt: &str| Candidate {
        id: id.into(),
        bare: bare.into(),
        alt_id: alt.into(),
        kind: KIND_LLM.into(),
        addable: true,
        live: true,
    };
    let registry = cand(
        "cutad/deepseek-v4-flash",
        "deepseek-v4-flash",
        "node-cutad/deepseek-v4-flash",
    );
    let other = cand("cutad/glm-5", "glm-5", "node-cutad/glm-5");
    let mut rule = inc("r1", "cutad/*", 20);
    rule.resolved = strs(&["cutad/deepseek-v4-flash", "cutad/glm-5"]);
    rule.excluded = strs(&["node-cutad/deepseek-v4-flash"]);
    let cands = [registry.clone(), other.clone()];
    let (models, got, _) = reconcile(&strs(&["cutad/glm-5"]), &[rule], &cands).unwrap();
    assert_eq!(models, ["cutad/glm-5"]);
    assert!(
        got[0]
            .excluded
            .contains(&"node-cutad/deepseek-v4-flash".to_owned())
    );

    let mut rule2 = inc("r1", "cutad/*", 20);
    rule2.resolved = strs(&["cutad/deepseek-v4-flash", "cutad/glm-5"]);
    rule2.excluded = strs(&["cutad/glm-5"]);
    let (models2, _, _) = reconcile(&strs(&["cutad/deepseek-v4-flash"]), &[rule2], &cands).unwrap();
    assert_eq!(models2, ["cutad/deepseek-v4-flash"]);
}

// go: internal/combos/smart/smart_test.go::TestReconcileCapKeepsExistingMembersFirst
#[test]
fn reconcile_cap_keeps_existing_members_first() {
    let candidates = [llm("ds/aaa"), llm("ds/mmm"), llm("ds/zzz")];
    let rules = [inc("r1", "ds/*", 2)];
    let (models, _, changed) = reconcile(&strs(&["ds/mmm"]), &rules, &candidates).unwrap();
    assert!(changed);
    assert_eq!(models, ["ds/mmm", "ds/aaa"]);
    let p = preview(&strs(&["ds/mmm"]), &rules, &candidates).unwrap();
    assert!(p.rules.len() == 1 && p.rules[0].capped);
    let (models2, got2, _) = reconcile(&[], &rules, &candidates).unwrap();
    assert_eq!(models2, ["ds/aaa", "ds/mmm"]);
    let (again, _, changed2) = reconcile(&models2, &got2, &candidates).unwrap();
    assert!(!changed2);
    assert_eq!(again, models2);
}

// go: internal/combos/smart/smart_test.go::TestMatchGlobSegmentNegation
#[test]
fn match_glob_segment_negation() {
    let cases = [
        ("*!deepseek*", "ds/glm-5", true),
        ("*!deepseek*", "ds/deepseek-chat", false),
        ("*!deepseek*", "deepseek-chat", false),
        ("ds/*!preview*", "ds/chat", true),
        ("ds/*!preview*", "ds/chat-preview", false),
        ("!deepseek*", "ds/glm-5", false),
        ("!deepseek*", "ds/deepseek-chat", false),
        ("ds/*", "ds/chat", true),
        ("ds/*", "oc/chat", false),
        ("ds/deep!seek*", "ds/deep!seek-chat", true),
        ("ds/deep!seek*", "ds/deepseek-chat", false),
    ];
    for (pattern, target, want) in cases {
        assert_eq!(match_glob(pattern, target), want, "{pattern} vs {target}");
    }
}

// go: internal/combos/smart/smart_test.go::TestValidateRejectsMisplacedNegation
#[test]
fn validate_rejects_misplaced_negation() {
    let code = |pattern: &str| validate(&inc("", pattern, 20)).err().map_or("", |e| e.code);
    assert_eq!(code("ds/*!"), "INVALID_RULE_PATTERN");
    assert_eq!(code("*!deepseek*"), "");
    assert_eq!(code("!deepseek*"), "INVALID_RULE_PATTERN");
    assert_eq!(code("ds/deep!seek*"), "");
}
