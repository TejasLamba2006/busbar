use super::*;

fn fixture(id: &str) -> &'static str {
    match id {
        "claude" | "opencode" | "droid" | "crush" | "kilo" | "pi" | "cline" => {
            "{\n  // user comment\n  \"keepMe\": \"yes\"\n}\n"
        }
        "codex" => "# user comment\nkeep_me = \"yes\"\n",
        "omp" => "# user comment\nkeepMe: \"yes\"\n",
        _ => "",
    }
}

fn write_fixture(path: &std::path::Path, value: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, value).unwrap();
}

#[test]
// go: internal/clientconfig/adapter_matrix_test.go::TestAdapterS1RoundTrip
fn adapter_s1_round_trip_all_clients() {
    for tool in ALL {
        let home = tempfile::tempdir().unwrap();
        let mut options = Options {
            home: home.path().to_string_lossy().into_owned(),
            base_url: "http://localhost:20130".into(),
            api_key: "sk-s1".into(),
            model: "m1".into(),
            ..Options::default()
        };
        let paths = tool.paths(&options).unwrap();
        let initial = fixture(tool.id());
        for target in &paths {
            write_fixture(&target.path, initial);
        }
        if tool == Tool::Omp {
            options.model.clear();
        }
        tool.apply(&options).unwrap();
        for target in &paths {
            assert_ne!(
                std::fs::read_to_string(&target.path).unwrap(),
                initial,
                "{} Apply changed nothing",
                target.purpose
            );
        }
        tool.reset(&options).unwrap();
        for target in paths {
            let content = std::fs::read_to_string(&target.path).unwrap_or_default();
            if tool != Tool::Kilo {
                assert!(
                    !content.contains("9router"),
                    "{} Reset left 9router behind:\n{content}",
                    target.purpose
                );
            }
        }
    }
}

#[test]
// go: internal/clientconfig/adapter_matrix_test.go::TestAdapterS2PreservesForeignContent
fn adapter_s2_preserves_foreign_content() {
    for tool in ALL {
        let home = tempfile::tempdir().unwrap();
        let options = Options {
            home: home.path().to_string_lossy().into_owned(),
            base_url: "http://h:1".into(),
            api_key: "k".into(),
            model: "m".into(),
            ..Options::default()
        };
        let paths = tool.paths(&options).unwrap();
        let initial = fixture(tool.id());
        for target in &paths {
            write_fixture(&target.path, initial);
        }
        tool.apply(&options).unwrap();
        for target in paths {
            let content = std::fs::read_to_string(target.path).unwrap();
            for wanted in ["user comment", "keepMe", "keep_me"] {
                if initial.contains(wanted) {
                    assert!(
                        content.contains(wanted),
                        "{} Apply lost {wanted:?}:\n{content}",
                        target.purpose
                    );
                }
            }
        }
    }
}

#[test]
// go: internal/clientconfig/adapter_matrix_test.go::TestAdapterS3RefusesMalformed
fn adapter_s3_refuses_malformed_files_without_mutation() {
    let broken = |tool| match tool {
        Tool::Claude
        | Tool::OpenCode
        | Tool::Droid
        | Tool::Crush
        | Tool::Kilo
        | Tool::Pi
        | Tool::Cline => "{\"a\": ",
        Tool::Codex => "model = \n[[[",
        Tool::Omp => "\t\tbad: [\n",
    };
    for tool in ALL {
        let home = tempfile::tempdir().unwrap();
        let options = Options {
            home: home.path().to_string_lossy().into_owned(),
            base_url: "http://h:1".into(),
            api_key: "k".into(),
            model: "m".into(),
            ..Options::default()
        };
        let paths = tool.paths(&options).unwrap();
        for target in &paths {
            write_fixture(&target.path, broken(tool));
        }
        assert!(
            tool.apply(&options).is_err(),
            "{} accepted malformed config",
            tool.id()
        );
        for target in paths {
            assert_eq!(
                std::fs::read_to_string(target.path).unwrap(),
                broken(tool),
                "{} changed malformed config",
                tool.id()
            );
        }
    }
}
