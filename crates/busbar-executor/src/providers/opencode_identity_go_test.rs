//! Ports of `internal/proxy/opencode_test.go`, `opencode_internal_test.go` and
//! `opencode_project_test.go`.

use super::identity::*;
use sha1::{Digest, Sha1};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::time::Duration;

fn sha1_of(text: &str) -> String {
    hex::encode(Sha1::digest(text.as_bytes()))
}

fn write_file(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn headers_of(raw: &[(&str, &str)], session: &str, stream: bool) -> HashMap<String, String> {
    let raw = raw
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    build_headers(&raw, session, stream)
}

const MIRRORS: [&str; 4] = [
    "x-opencode-session",
    "x-opencode-session-id",
    "x-session-affinity",
    "x-session-id",
];

// go: internal/proxy/opencode_test.go::TestBuildOpenCodeHeaders
#[test]
fn go_build_open_code_headers() {
    let headers = headers_of(&[], "my-session-123", true);
    assert_eq!(headers["User-Agent"], DEFAULT_UA);
    assert_eq!(headers["x-opencode-client"], "cli");
    assert_eq!(headers["x-opencode-project"], project_id());
    assert!(!headers["x-opencode-project"].is_empty() && headers["x-opencode-project"] != "global");
    let session = &headers["x-opencode-session"];
    assert!(
        is_session_shape(session),
        "expected canonical x-opencode-session, got {session}"
    );
    assert_eq!(session.len(), 30);
    assert!(
        !headers.contains_key("x-opencode-request"),
        "v2 fingerprint must omit x-opencode-request"
    );
    for key in &MIRRORS[1..] {
        assert_eq!(&headers[*key], session, "{key}");
    }
    assert_eq!(headers["Accept"], "text/event-stream");
    assert_eq!(headers_of(&[], "", false)["Accept"], "*/*");
}

// go: internal/proxy/opencode_test.go::TestBuildOpenCodeHeaders_SessionHintMirrorsEverywhere
#[test]
fn go_build_open_code_headers_session_hint_mirrors_everywhere() {
    // A downstream session hint must move every mirror together.
    let hint = "ses_f52b0d414ffeObbCKcHUQYZR2I";
    let headers = headers_of(&[("x-opencode-session", hint)], "", true);
    for key in MIRRORS {
        assert_eq!(headers[key], hint, "canonical hint: {key}");
    }
    // A foreign hint is translated once and mirrored.
    let headers = headers_of(&[("x-opencode-session", "uuid-1234")], "", true);
    let want = translate_session_id("uuid-1234", "");
    for key in MIRRORS {
        assert_eq!(headers[key], want, "foreign hint: {key}");
    }
    // The caller's project wins over the derived default.
    assert_eq!(
        headers_of(&[("x-opencode-project", "proj-1")], "", true)["x-opencode-project"],
        "proj-1"
    );
}

// go: internal/proxy/opencode_test.go::TestOpenCodeCanonicalSession
#[test]
fn go_open_code_canonical_session() {
    for _ in 0..20 {
        let session = generate_session_id();
        assert!(
            is_session_shape(&session) && session.len() == 30,
            "invalid session ID {session}"
        );
        let request = generate_request_id();
        assert!(
            is_request_shape(&request) && request.len() == 30,
            "invalid request ID {request}"
        );
    }
    let valid = "ses_f52b0d414ffeObbCKcHUQYZR2I";
    assert_eq!(translate_session_id(valid, ""), valid);
    let translated = translate_session_id("uuid-1234-5678-abcdef", "claude");
    assert!(
        is_session_shape(&translated) && translated.len() == 30,
        "got {translated}"
    );
}

// go: internal/proxy/opencode_test.go::TestTranslateOpenCodeSessionID_StableAndSalted
#[test]
fn go_translate_open_code_session_id_stable_and_salted() {
    let first = translate_session_id("uuid-stability-check", "");
    assert_eq!(
        first,
        translate_session_id("uuid-stability-check", ""),
        "not stable within a process"
    );
    assert!(
        is_canonical_session(&first),
        "derived id {first} is not canonical (gate would refuse it)"
    );
    let canonical = "ses_f52b0d414ffeObbCKcHUQYZR2I";
    assert_eq!(
        translate_session_id(canonical, ""),
        canonical,
        "canonical id was rewritten"
    );
    assert_ne!(
        translate_session_id("uuid-other-conversation", ""),
        first,
        "distinct downstream sessions collided"
    );
}

// go: internal/proxy/opencode_test.go::TestBuildOpenCodeHeaders_TraceHeaders
#[test]
fn go_build_open_code_headers_trace_headers() {
    let headers = headers_of(&[], "my-session-123", true);
    let (b3, traceparent) = (&headers["b3"], &headers["traceparent"]);
    assert!(
        b3.len() >= 40 && b3.matches('-').count() == 3,
        "invalid b3 {b3:?}"
    );
    assert!(
        traceparent.starts_with("00-") && traceparent.len() == 55,
        "invalid traceparent {traceparent:?}"
    );
}

#[test]
fn downstream_trace_headers_override_the_generated_ones() {
    let overridden = headers_of(
        &[
            ("b3", "custom-b3"),
            ("traceparent", "00-custom-traceparent-01"),
        ],
        "my-session-123",
        true,
    );
    assert_eq!(overridden["b3"], "custom-b3");
    assert_eq!(overridden["traceparent"], "00-custom-traceparent-01");
}

// go: internal/proxy/opencode_test.go::TestHasValidOpenCodeVersion
#[test]
fn go_has_valid_open_code_version() {
    for (ua, valid) in [
        ("opencode", false),
        ("opencode/1.16.5", false),
        ("opencode/1.17.0", false),
        ("opencode/1.18.31", false),
        ("opencode/latest/2.0.0/cli", true),
        ("opencode/latest/2.0.26/cli", true),
        ("opencode/stable/2.0.26/desktop", true),
        ("prefix opencode/latest/2.0.26/cli", false),
        ("Claude-Code/1.0", false),
        ("curl/8.7.1", false),
    ] {
        assert_eq!(has_valid_version(ua), valid, "has_valid_version({ua:?})");
    }
}

// go: internal/proxy/opencode_test.go::TestIsCanonicalOpenCodeSession
#[test]
fn go_is_canonical_open_code_session() {
    for _ in 0..20 {
        let id = generate_session_id();
        assert!(
            is_canonical_session(&id),
            "minted session {id} is not canonical"
        );
    }
    for (name, id, want) in [
        ("canonical hint", "ses_f52b0d414ffeObbCKcHUQYZR2I", true),
        ("ascending timestamp", "ses_000000000001AAAAAAAAAAAA", false),
        ("foreign hex", "ses_0123456789abAAAAAAAAAAAA", false),
        ("wrong prefix", "msg_f52b0d414ffeObbCKcHUQYZR2I", false),
        ("too short", "ses_f52b0d414ff", false),
    ] {
        assert_eq!(is_canonical_session(id), want, "{name}");
    }
}

// go: internal/proxy/opencode_test.go::TestTranslateOpenCodeSessionIDReencodesForeignEncoding
#[test]
fn go_translate_open_code_session_id_reencodes_foreign_encoding() {
    // Right ses_ shape, wrong time encoding: the gate answers it with 403 FreeTierError, so it
    // must be re-encoded instead of forwarded.
    let foreign = "ses_000000000001ObbCKcHUQYZR2I";
    let got = translate_session_id(foreign, "");
    assert_ne!(
        got, foreign,
        "foreign-encoded session was forwarded verbatim"
    );
    assert!(
        is_canonical_session(&got),
        "re-encoded session {got} is not canonical"
    );
    assert_eq!(
        translate_session_id(foreign, ""),
        got,
        "re-encoding is not deterministic"
    );
}

// go: internal/proxy/opencode_test.go::TestStableOpenCodeSessionID
#[test]
fn go_stable_open_code_session_id() {
    let first = stable_session_id("conn-a");
    assert_eq!(
        stable_session_id("conn-a"),
        first,
        "same key minted two sessions"
    );
    assert!(is_canonical_session(&first));
    assert_ne!(
        stable_session_id("conn-b"),
        first,
        "different keys share one session"
    );
}

// go: internal/proxy/opencode_test.go::TestExpireStableOpenCodeSession
#[test]
fn go_expire_stable_open_code_session() {
    let id = stable_session_id("expire-a");
    assert!(
        !expire_stable_session("expire-a", "ses_wrong"),
        "expiry with a mismatched id removed the entry"
    );
    assert_eq!(
        stable_session_id("expire-a"),
        id,
        "failed expiry still rotated"
    );
    assert!(
        expire_stable_session("expire-a", &id),
        "expiry with the matching id failed"
    );
    let fresh = stable_session_id("expire-a");
    assert_ne!(fresh, id, "a retired stable session was reused");
    assert!(is_canonical_session(&fresh));
    assert!(
        !expire_stable_session("expire-unknown", &id),
        "expiry of an unknown key reported success"
    );
}

// go: internal/proxy/opencode_internal_test.go::TestStableOpenCodeSessionIDRecyclesAfterTTL
#[test]
fn go_stable_open_code_session_id_recycles_after_ttl() {
    let sessions = StableSessions::new(Duration::from_millis(1));
    let first = sessions.session_id("ttl-key");
    std::thread::sleep(Duration::from_millis(5));
    let second = sessions.session_id("ttl-key");
    assert_ne!(first, second, "stale session was reused after the TTL");
    assert!(is_canonical_session(&second));
}

// go: internal/proxy/opencode_internal_test.go::TestStableOpenCodeSessionIDBounded
#[test]
fn go_stable_open_code_session_id_bounded() {
    let sessions = StableSessions::new(STABLE_SESSION_TTL);
    for i in 0..=STABLE_SESSION_LIMIT {
        sessions.session_id(&format!("bound-{i}"));
    }
    assert!(
        sessions.len() <= STABLE_SESSION_LIMIT,
        "stable session map grew to {}",
        sessions.len()
    );
}

// go: internal/proxy/opencode_project_test.go::TestNormalizeGitRemoteURL
#[test]
fn go_normalize_git_remote_url() {
    for (name, raw, want) in [
        (
            "https with .git suffix",
            "https://github.com/luqman-v1/9router-go.git",
            "github.com/luqman-v1/9router-go",
        ),
        (
            "https with trailing slash",
            "https://github.com/luqman-v1/9router-go/",
            "github.com/luqman-v1/9router-go",
        ),
        (
            "https .git with trailing slash",
            "https://github.com/owner/repo.git/",
            "github.com/owner/repo",
        ),
        (
            "ssh url",
            "ssh://git@github.com/owner/repo.git",
            "github.com/owner/repo",
        ),
        (
            "scp-like ssh",
            "git@github.com:owner/repo.git",
            "github.com/owner/repo",
        ),
        // URL.parse claims "github.com:" as an opaque scheme with no hostname, so the scp form
        // is never tried.
        ("scp-like without user", "github.com:owner/repo", ""),
        (
            "host lowercased, path kept",
            "https://GitHub.COM/Owner/Repo",
            "github.com/Owner/Repo",
        ),
        ("file url yields nothing", "file:///home/user/repo", ""),
        ("empty yields nothing", "", ""),
        ("garbage yields nothing", "not a remote", ""),
    ] {
        assert_eq!(
            normalize_git_remote_url(raw).unwrap_or_default(),
            want,
            "{name}: {raw:?}"
        );
    }
}

// go: internal/proxy/opencode_project_test.go::TestOpenCodeProjectIDForDir
#[test]
fn go_open_code_project_id_for_dir() {
    // A plain directory hashes the resolved path. `/tmp`, not `$TMPDIR`: the repo's cargo config
    // points TMPDIR inside this git checkout, which would make the directory a git project.
    let dir = if cfg!(windows) { tempfile::tempdir() } else { tempfile::tempdir_in("/tmp") }.unwrap();
    let resolved = busbar_core::platform::canonicalize(dir.path()).unwrap();
    assert!(!resolved.to_string_lossy().starts_with(r"\\?\"), "{resolved:?}");
    assert_eq!(
        project_id_for_dir(dir.path()),
        sha1_of(&format!("directory:{}", resolved.display()))
    );

    // A git remote names the project, from a nested directory too.
    let root = tempfile::tempdir().unwrap();
    write_file(
        &root.path().join(".git/config"),
        "[remote \"origin\"]\n\turl = https://github.com/luqman-v1/9router-go.git\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n",
    );
    let sub = root.path().join("db");
    fs::create_dir_all(&sub).unwrap();
    assert_eq!(
        project_id_for_dir(&sub),
        sha1_of("git-remote:github.com/luqman-v1/9router-go")
    );

    // A git repo without a remote falls back to the root directory hash.
    let bare = tempfile::tempdir().unwrap();
    write_file(
        &bare.path().join(".git/config"),
        "[core]\n\trepositoryformatversion = 0\n",
    );
    let resolved = busbar_core::platform::canonicalize(bare.path()).unwrap();
    assert_eq!(
        project_id_for_dir(bare.path()),
        sha1_of(&format!("directory:{}", resolved.display()))
    );

    // The cached opencode id file wins over the remote.
    let cached = tempfile::tempdir().unwrap();
    write_file(
        &cached.path().join(".git/config"),
        "[remote \"origin\"]\n\turl = https://github.com/luqman-v1/9router-go.git\n",
    );
    write_file(&cached.path().join(".git/opencode"), "cached-project-id\n");
    assert_eq!(project_id_for_dir(cached.path()), "cached-project-id");
}

// go: internal/proxy/opencode_project_test.go::TestOpenCodeProjectIDNeverGlobal
#[test]
fn go_open_code_project_id_never_global() {
    let id = project_id();
    assert!(
        !id.is_empty() && id != "global",
        "project id {id:?} must be a derived id"
    );
}
