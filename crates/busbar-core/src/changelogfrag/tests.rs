use super::*;
use chrono::TimeZone;

/// Writes a temporary repository root holding the given files (paths relative to the root).
fn new_repo(files: &[(&str, &str)]) -> tempfile::TempDir {
    let root = tempfile::tempdir().expect("temp root");
    for (path, body) in files {
        let full = root.path().join(path.trim_end_matches('/'));
        fs::create_dir_all(full.parent().unwrap()).expect("mkdir");
        fs::write(&full, body).expect("write fixture");
    }
    root
}

const RELEASED: &str = "# Changelog\n\n## [Unreleased]\n\n## [v1.9.9] - 2026-10-01\n\n- initial\n";

fn merge_time() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 9, 0, 0, 0).unwrap()
}

/// Walks `want` in sequence and fails on the first part that is missing or out of order:
/// position is the contract, every failure was a reordering, not a disappearance.
fn assert_order(got: &str, want: &[&str]) {
    let mut at = 0;
    for part in want {
        let next = got[at..]
            .find(part)
            .unwrap_or_else(|| panic!("missing {part:?} after offset {at} in:\n{got}"));
        at += next + part.len();
    }
}

// go: internal/changelogfrag/fragments_test.go::TestAssemble
#[test]
fn assemble() {
    struct Case {
        name: &'static str,
        files: Vec<(&'static str, &'static str)>,
        want_parts: Vec<&'static str>,
        absent: Vec<&'static str>,
        want_err: bool,
    }
    let case = |name, files, want_parts, absent, want_err| Case {
        name,
        files,
        want_parts,
        absent,
        want_err,
    };
    let cases = vec![
        case(
            "fragments appear newest-first inside [Unreleased]",
            vec![
                ("CHANGELOG.md", RELEASED),
                (".changes/217-policy.md", "### policy fix"),
                (".changes/219-chat.md", "### chat fix"),
            ],
            vec![
                "### chat fix",
                "### policy fix",
                "## [v1.9.9] - 2026-10-01",
                "- initial",
            ],
            vec![],
            false,
        ),
        case(
            "PR numbers order numerically, not lexicographically",
            vec![
                ("CHANGELOG.md", RELEASED),
                (".changes/88-small.md", "### entry 88"),
                (".changes/1000-big.md", "### entry 1000"),
                (".changes/219-mid.md", "### entry 219"),
            ],
            vec!["### entry 1000", "### entry 219", "### entry 88"],
            vec![],
            false,
        ),
        case(
            "a changelog with no fragments is served unchanged",
            vec![("CHANGELOG.md", RELEASED)],
            vec!["## [Unreleased]", "## [v1.9.9] - 2026-10-01", "- initial"],
            vec![],
            false,
        ),
        case(
            "a changelog with no [Unreleased] section still shows fragments",
            vec![
                (
                    "CHANGELOG.md",
                    "# Changelog\n\n## [v1.9.9] - 2026-10-01\n\n- initial\n",
                ),
                (".changes/219-chat.md", "### chat fix"),
            ],
            vec![
                "## [Unreleased]",
                "### chat fix",
                "## [v1.9.9] - 2026-10-01",
            ],
            vec![],
            false,
        ),
        case(
            "fragments alone are enough to serve the dashboard",
            vec![(".changes/219-chat.md", "### chat fix")],
            vec!["## [Unreleased]", "### chat fix"],
            vec![],
            false,
        ),
        case(
            "non-markdown files and empty fragments are ignored",
            vec![
                ("CHANGELOG.md", RELEASED),
                (".changes/219-chat.md", "### chat fix"),
                (".changes/NOTES.txt", "scratch note, not a changelog entry"),
                (".changes/220-blank.md", "\n\n   \n"),
                (".changes/archive/old.md", "### archived draft"),
            ],
            vec!["### chat fix"],
            vec![],
            false,
        ),
        case(
            "the directory README is not rendered as an entry",
            vec![
                ("CHANGELOG.md", RELEASED),
                (
                    ".changes/README.md",
                    "# Changelog fragments\n\nHow to write one.",
                ),
                (".changes/219-chat.md", "### chat fix"),
            ],
            vec!["### chat fix"],
            vec!["How to write one."],
            false,
        ),
        case(
            "nothing at all reports an error so the caller falls back to remote",
            vec![],
            vec![],
            vec![],
            true,
        ),
        case(
            "a missing changelog with unreadable fragments still errors",
            vec![(".changes/", "")],
            vec![],
            vec![],
            true,
        ),
    ];
    for case in cases {
        let root = new_repo(&case.files);
        let got = super::assemble(root.path());
        assert_eq!(got.is_err(), case.want_err, "{}: {got:?}", case.name);
        let Ok(got) = got else { continue };
        // Order is the contract, so assert on position, not on presence.
        assert_order(&got.markdown, &case.want_parts);
        for unwanted in case.absent.iter().copied().chain(["scratch note"]) {
            assert!(
                !got.markdown.contains(unwanted),
                "{}: {unwanted:?} was rendered into the changelog",
                case.name
            );
        }
    }
}

// go: internal/changelogfrag/fragments_test.go::TestAssembleReportsFragmentNames
#[test]
fn assemble_reports_fragment_names() {
    let root = new_repo(&[
        ("CHANGELOG.md", RELEASED),
        (".changes/217-policy.md", "### policy fix"),
        (".changes/219-chat.md", "### chat fix"),
    ]);
    assert_eq!(
        super::assemble(root.path()).unwrap().fragments,
        ["219-chat.md", "217-policy.md"]
    );
}

// go: internal/changelogfrag/fragments_test.go::TestAssembleKeepsReleasedSectionHeadingIntact
#[test]
fn assemble_keeps_released_section_heading_intact() {
    let root = new_repo(&[
        ("CHANGELOG.md", RELEASED),
        (".changes/219-chat.md", "### chat fix"),
    ]);
    let got = super::assemble(root.path()).unwrap().markdown;
    assert_eq!(
        got.matches("## [v1.9.9] - 2026-10-01").count(),
        1,
        "released heading is not intact once:\n{got}"
    );
    assert!(
        got.find("### chat fix") < got.find("## [v1.9.9]"),
        "fragment was placed after the released section:\n{got}"
    );
}

// go: internal/changelogfrag/fragments_test.go::TestAssembleSeparatesFragmentsWithBlankLine
#[test]
fn assemble_separates_fragments_with_blank_line() {
    // marked parses a heading right after a list item as a lazy continuation line.
    let root = new_repo(&[
        ("CHANGELOG.md", RELEASED),
        (".changes/219-chat.md", "### chat fix\n\n- detail\n"),
        (".changes/217-x.md", "### policy fix\n\n- detail\n"),
    ]);
    let got = super::assemble(root.path()).unwrap().markdown;
    assert!(
        !got.contains("- detail\n### "),
        "fragments are not blank-line separated:\n{got}"
    );
    for body in ["### chat fix", "### policy fix"] {
        let at = got
            .find(body)
            .unwrap_or_else(|| panic!("missing {body:?} in:\n{got}"));
        let bytes = got.as_bytes();
        assert!(
            bytes[at - 1] == b'\n' && (at < 2 || bytes[at - 2] == b'\n'),
            "{body:?} is not preceded by a blank line:\n{got}"
        );
    }
}

// go: internal/changelogfrag/fragments_test.go::TestRepoFragmentsAreNotDuplicated
#[test]
fn repo_fragments_are_not_duplicated() {
    // Two fragments with the same body are one entry rendered twice. Reads the repository's own
    // `.changes/` directory when it carries one.
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut seen = std::collections::HashMap::<String, String>::new();
    for fragment in read_fragments(&root) {
        if let Some(first) = seen.insert(fragment.body.clone(), fragment.name.clone()) {
            panic!(
                "duplicate changelog fragment: {first} and {} carry the same entry; the dashboard renders it twice. \
                 Keep the one named after its own PR number and delete the other.",
                fragment.name
            );
        }
    }
}

// go: internal/changelogfrag/merge_test.go::TestMergeRejectsUnusableTag
#[test]
fn merge_rejects_unusable_tag() {
    // release.yml extracts the notes with awk on `## \[<tag>\]`, so a bracket in the tag would
    // silently fall back to raw commit subjects.
    for tag in ["   ", "v1.9.11[1]", "v1.9.11]"] {
        let root = new_repo(&[
            ("CHANGELOG.md", RELEASED),
            (".changes/219-chat.md", "### chat fix"),
        ]);
        assert!(
            super::merge(root.path(), tag, merge_time()).is_err(),
            "merge({tag:?}) succeeded, want error"
        );
    }
}

// go: internal/changelogfrag/merge_test.go::TestMerge
#[test]
fn merge_files_fragments_under_the_tag() {
    let frags = [
        ("CHANGELOG.md", RELEASED),
        (".changes/219-chat.md", "### chat fix"),
        (".changes/217-x.md", "### policy fix"),
    ];

    // files the fragments under the tag, newest first
    let got = super::merge(new_repo(&frags).path(), "v1.9.11", merge_time()).unwrap();
    assert_order(
        &got,
        &[
            "## [v1.9.11] - 2026-10-09",
            "### chat fix",
            "### policy fix",
            "## [v1.9.9] - 2026-10-01",
        ],
    );

    // drops the emptied [Unreleased] section
    assert!(
        !got.contains(UNRELEASED_HEADING),
        "[Unreleased] survived the merge:\n{got}"
    );

    // creates the file when there is no changelog yet
    let first = super::merge(
        new_repo(&[(".changes/219-chat.md", "### chat fix")]).path(),
        "v1.9.11",
        merge_time(),
    )
    .unwrap();
    assert!(
        first.starts_with("# Changelog\n"),
        "a first release must still produce a titled file:\n{first}"
    );
    assert_order(&first, &["## [v1.9.11] - 2026-10-09", "### chat fix"]);

    // refuses to run with nothing pending
    assert!(
        super::merge(
            new_repo(&[("CHANGELOG.md", RELEASED)]).path(),
            "v1.9.11",
            merge_time()
        )
        .is_err()
    );

    // two releases in a row keep the title and stay in order
    let root = new_repo(&frags);
    let first = super::merge(root.path(), "v1.9.11", merge_time()).unwrap();
    fs::write(root.path().join(MAIN_FILE), first).unwrap();
    fs::remove_file(root.path().join(DIR).join("219-chat.md")).unwrap();
    let second = super::merge(root.path(), "v1.9.12", merge_time()).unwrap();
    assert!(
        second.starts_with("# Changelog\n"),
        "the second release dropped the file title:\n{second}"
    );
    assert_order(
        &second,
        &[
            "# Changelog",
            "## [v1.9.12] - 2026-10-09",
            "## [v1.9.11] - 2026-10-09",
            "### policy fix",
            "## [v1.9.9] - 2026-10-01",
        ],
    );

    // entries already under [Unreleased] ship with the release
    let root = new_repo(&[
        (
            "CHANGELOG.md",
            "# Changelog\n\n## [Unreleased]\n\n### pre-split fix\n\n- detail\n\n## [v1.9.9] - 2026-10-01\n\n- initial\n",
        ),
        (".changes/219-chat.md", "### chat fix"),
    ]);
    let got = super::merge(root.path(), "v1.9.11", merge_time()).unwrap();
    assert_order(
        &got,
        &[
            "## [v1.9.11] - 2026-10-09",
            "### chat fix",
            "### pre-split fix",
            "## [v1.9.9] - 2026-10-01",
        ],
    );

    // a quoted [Unreleased] mention is not a section
    let root = new_repo(&[
        (
            "CHANGELOG.md",
            "# Changelog\n\n## [v1.9.9] - 2026-10-01\n\nEvery PR wrote under `## [Unreleased]` back then.\n",
        ),
        (".changes/219-chat.md", "### chat fix"),
    ]);
    let got = super::merge(root.path(), "v1.9.11", merge_time()).unwrap();
    assert_order(
        &got,
        &[
            "# Changelog",
            "## [v1.9.11] - 2026-10-09",
            "### chat fix",
            "## [v1.9.9] - 2026-10-01",
            "Every PR wrote under `## [Unreleased]` back then.",
        ],
    );
}
