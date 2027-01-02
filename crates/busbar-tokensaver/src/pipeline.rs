//! RTK text pipeline: port of Go `compressTextDetailed` and its stage helpers.

use super::*;

/// Resolved `(max_lines, max_chars)` limits for the configured intensity.
pub(super) fn resolve_limits(cfg: &RTKConfig) -> (usize, usize) {
    let mut max_lines = if cfg.max_lines == 0 {
        SMART_TRUNC_MIN
    } else {
        cfg.max_lines
    };
    let mut max_chars = if cfg.max_chars == 0 {
        RAW_CAP
    } else {
        cfg.max_chars
    };
    match cfg.intensity {
        Intensity::Minimal => {
            max_lines *= 2;
            max_chars = max_chars.saturating_mul(2);
        }
        Intensity::Aggressive => {
            max_lines = (max_lines / 2).max(SMART_TRUNC_HEAD + SMART_TRUNC_TAIL);
            max_chars = (max_chars / 2).max(100_000);
        }
        Intensity::Standard => {}
    }
    (max_lines, max_chars)
}

pub(super) fn is_cat_enabled(cfg: &RTKConfig, cat: &str) -> bool {
    super::category_enabled(cfg, cat)
}

/// Per-filter toggle for stages that have no catalog entry of their own.
pub(super) fn filter_enabled_by_id(cfg: &RTKConfig, id: &str) -> bool {
    cfg.filters.get(id).copied().unwrap_or(true)
}

static OSC: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)").expect("constant regex"));
static ANSI: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\x1b\[[0-9;]*[a-zA-Z]").expect("constant regex"));
const NORMALIZE_MIN_CHARS: usize = 400;

/// Strips BOM, escape sequences and carriage-return redraws; only when strictly shorter.
pub(super) fn normalize_tool_result(s: &str) -> String {
    let s = s.strip_prefix('\u{feff}').unwrap_or(s);
    if s.len() < NORMALIZE_MIN_CHARS || (!s.contains('\x1b') && !s.contains('\r')) {
        return s.to_owned();
    }
    let stripped = ANSI.replace_all(&OSC.replace_all(s, ""), "").into_owned();
    let lines: Vec<String> = stripped
        .split('\n')
        .map(|l| {
            let mut l = l;
            if l.contains('\r') {
                l = l.strip_suffix('\r').unwrap_or(l);
                if let Some((_, last)) = l.rsplit_once('\r') {
                    l = last;
                }
            }
            l.trim_end_matches([' ', '\t']).to_owned()
        })
        .collect();
    let out = lines.join("\n");
    let out = out.trim_end_matches('\n');
    if out == s || out.len() >= s.len() {
        s.to_owned()
    } else {
        out.to_owned()
    }
}

/// Command-known gate for a Go-side stage: the JSON filter of that id must be enabled and name the command.
fn command_gated_filter(id: &str, command: &str, cfg: &RTKConfig) -> bool {
    if command.trim().is_empty() {
        return false;
    }
    let cmd = norm_cmd(command.trim());
    filters()
        .iter()
        .find(|f| f.id == id)
        .is_some_and(|f| enabled(cfg, f) && f.commands.iter().any(|r| r.is_match(&cmd)))
}

fn coverage_stage(s: &str, command: &str, cfg: &RTKConfig) -> Option<String> {
    if !command_gated_filter("test-coverage", command, cfg) {
        return None;
    }
    coverage::compress(s).filter(|c| c.len() < s.len())
}

fn hexdump_stage(s: &str, command: &str, cfg: &RTKConfig) -> Option<String> {
    if !command_gated_filter("hexdump", command, cfg) {
        return None;
    }
    build_lanes::hexdump(s).filter(|c| c.len() < s.len())
}

static GIT_LOG_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^([a-f0-9]{7,40}\s|commit\s[a-f0-9]{7,})").expect("constant regex")
});
static TS_ERROR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"error TS\d+:").expect("constant regex"));
static ESLINT_ERROR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\d+:\d+\s+error\s+").expect("constant regex"));
static GO_BUILD_ERROR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^.*\.go:\d+:\d+: ").expect("constant regex"));
static DOCKER_PS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^CONTAINER ID\s+IMAGE").expect("constant regex"));
static KUBECTL_GET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^NAME\s+(?:READY\s+STATUS|TYPE\s+CLUSTER-IP)").expect("constant regex")
});
static PS_AUX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^USER\s+PID\s+%(?:CPU|MEM)").expect("constant regex"));
static LS_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[dcbsp-][rwx-]{9}\s+").expect("constant regex"));

pub(crate) fn is_grep_output(s: &str) -> bool {
    let mut parts = s.splitn(4, '\n');
    let first3: Vec<&str> = parts.by_ref().take(3).collect();
    if first3.len() + parts.next().map_or(0, |_| 1) < 2 {
        return false;
    }
    first3.iter().filter(|l| l.contains(':')).count() >= 2
}

pub(super) fn detect_category_inner(s: &str) -> &'static str {
    let t = s.trim();
    if t.starts_with("diff --git")
        || t.starts_with("--- a/")
        || GIT_LOG_LINE.is_match(t)
        || t.contains("On branch ")
        || t.contains("Changes to be committed:")
        || t.contains("Changes not staged for commit:")
        || t.contains("Untracked files:")
    {
        return "git";
    }
    if TS_ERROR.is_match(t)
        || (t.contains("Found ") && t.contains(" error"))
        || ESLINT_ERROR.is_match(t)
        || t.contains("[vite]")
        || t.contains("[webpack]")
        || t.contains("Module build failed")
        || t.contains("Failed to compile")
        || GO_BUILD_ERROR.is_match(t)
    {
        return "build";
    }
    if ((t.contains("PASS ") || t.contains("FAIL "))
        && (t.contains("Test Suites:") || t.contains("Tests:")))
        || t.contains("expect(received).to")
        || t.contains("=== FAILURES ===")
        || t.contains("=== test session starts ===")
        || t.contains("=== RUN ")
        || t.contains("--- FAIL: ")
        || t.contains("--- PASS: ")
        || (t.contains("running ") && t.contains(" tests\ntest "))
    {
        return "test";
    }
    if t.contains("npm WARN")
        || t.contains("npm ERR!")
        || t.contains("packages are looking for funding")
        || (t.contains("added ") && t.contains("packages in"))
        || t.contains("Requirement already satisfied:")
        || (t.contains("Compiling ") && t.contains("crates"))
        || t.contains("[bun]")
        || t.contains("bun install")
    {
        return "package";
    }
    if DOCKER_PS.is_match(t)
        || KUBECTL_GET.is_match(t)
        || t.contains("├──")
        || t.contains("└──")
        || is_grep_output(t)
        || LS_LINE.is_match(t)
        || t.starts_with("total ")
        || PS_AUX.is_match(t)
        || t.contains("* Connected to ")
        || (t.contains("> GET ") && t.contains("< HTTP/"))
    {
        return "docker";
    }
    "general"
}

const DISABLED_CONTENT_FILTERS: &[&str] = &[
    "git-diff",
    "git-log",
    "shell-grep",
    "shell-ls",
    "generic-output",
    "docker-logs",
    "error-stacktrace",
];

struct Stage {
    text: String,
    category: &'static str,
    matched: Option<String>,
    techniques: Vec<String>,
}

/// Compress one result. A non-empty `command` selects command-scoped filters; a non-empty
/// `tool` (or command) enables the normalize and base64 stages.
pub fn compress_text(text: &str, command: &str, tool: &str, cfg: &RTKConfig) -> CompressionResult {
    let normalize_known = !command.is_empty() || !tool.is_empty();
    let orig = estimate_tokens(text.as_bytes());
    if text.is_empty() {
        return CompressionResult {
            original_tokens: 0,
            compressed_tokens: 0,
            saved_tokens: 0,
            saved_pct: 0.0,
            text: String::new(),
            detected_category: "general".into(),
            matched_filter: None,
            techniques_used: vec!["none".into()],
        };
    }
    let (max_lines, max_chars) = resolve_limits(cfg);
    let mut st = Stage {
        text: text.to_owned(),
        category: "general",
        matched: None,
        techniques: Vec::new(),
    };
    // A JSON document, bare or as an HTTP body, is not line output: no stage may drop its lines.
    let structured = is_structured_output(text) || is_http_exchange_json(text.trim());
    if cfg.deduplicate && !structured {
        let (deduped, did) = super::deduplicate_lines(&st.text);
        if did {
            st.text = deduped;
            st.techniques.push("line-deduplication".into());
        }
    }
    let base = st.text.clone();
    let trimmed = base.trim().to_owned();
    let normalized = if normalize_known {
        normalize_tool_result(&trimmed)
    } else {
        trimmed.clone()
    };
    st.category = super::detect_category(&trimmed);

    if structured {
        // Left as it came.
    } else if let Some(c) = test_failures::compress(&trimmed) {
        st.text = c;
        st.category = "test";
        st.matched = Some("test".into());
        st.techniques.push("test-failures-verbatim".into());
        if st.text == base
            && let Some(c2) = coverage_stage(&st.text, command, cfg)
        {
            st.text = c2;
            st.matched = Some("test-coverage".into());
            st.techniques.push("test-coverage".into());
        }
    } else if let Some((out, id)) = build_lanes::compress(&trimmed, command, cfg) {
        if let Some(out) = out {
            st.text = out;
            st.category = "build";
            st.matched = Some(id.into());
            st.techniques.push(id.into());
        }
    } else if let Some(c) = coverage_stage(&trimmed, command, cfg) {
        st.text = c;
        st.category = "test";
        st.matched = Some("test-coverage".into());
        st.techniques.push("test-coverage".into());
    } else if let Some(c) = hexdump_stage(&trimmed, command, cfg) {
        st.text = c;
        st.matched = Some("hexdump".into());
        st.techniques.push("hexdump".into());
    } else {
        filter_stage(&mut st, text, &trimmed, command, cfg, max_lines);
    }

    if st.text == base && normalized != trimmed {
        st.text = normalized;
        st.techniques.push("normalize".into());
    }
    if normalize_known
        && filter_enabled_by_id(cfg, "base64-blob")
        && let Some(c) = base64_blob::collapse(&st.text)
    {
        st.text = c;
        if st.matched.is_none() {
            st.matched = Some("base64-blob".into());
        }
        st.techniques.push("base64-blob".into());
    }
    finish_compression(
        st.text,
        orig,
        st.category,
        st.matched,
        st.techniques,
        max_chars,
    )
}

fn filter_stage(
    st: &mut Stage,
    original: &str,
    trimmed: &str,
    command: &str,
    cfg: &RTKConfig,
    max_lines: usize,
) {
    let mut matched_filter = match_filter(trimmed, command, cfg);
    if command.is_empty()
        && matched_filter.is_some_and(|f| DISABLED_CONTENT_FILTERS.contains(&f.id.as_str()))
    {
        matched_filter = None;
    }
    if let Some(f) = matched_filter
        && f.rules.min_lines > 0
        && original.matches('\n').count() + 1 < f.rules.min_lines
    {
        matched_filter = None;
    }
    if let Some(f) = matched_filter {
        st.category = category_static(&f.category);
        let mut body = trimmed.to_owned();
        let cross = match f.id.as_str() {
            "git-diff" if filter_enabled_by_id(cfg, "git-diff-lockfile") => {
                cross_line::git_lockfiles(&body).map(|c| (c, "git-diff-lockfile"))
            }
            "devserver-requests" => cross_line::devserver(&body).map(|c| (c, "devserver-requests")),
            "npm-ls" => cross_line::npm_ls(&body).map(|c| (c, "npm-ls")),
            _ => None,
        };
        if let Some((c, name)) = cross {
            body = c;
            st.techniques.push(name.into());
        }
        let (filtered, techs) = apply_filter(f, &body, max_lines);
        if filtered != body && filtered.len() < body.len() {
            st.matched = Some(f.id.clone());
            st.text = filtered;
            st.techniques.extend(techs);
        } else if body != trimmed && body.len() < trimmed.len() {
            st.matched = Some(f.id.clone());
            st.text = body;
        }
    } else if is_cat_enabled(cfg, st.category) {
        match st.category {
            "git" => {
                if trimmed.contains("On branch ") || trimmed.contains("Changes to be committed:") {
                    let c = category::git_status(trimmed);
                    if c != trimmed {
                        st.text = c;
                        st.matched = Some("git-status".into());
                        st.techniques.push("git-status-filter".into());
                    }
                }
            }
            "build" => {
                let c = category::build(trimmed);
                if c != trimmed {
                    st.text = c;
                    st.matched = Some("build".into());
                    st.techniques.push("build-filter".into());
                }
            }
            "test" => {
                let c = category::tests(trimmed, max_lines);
                if c != trimmed {
                    st.text = c;
                    st.matched = Some("test".into());
                    st.techniques.push("test-filter".into());
                }
            }
            "package" => {
                let c = category::package(trimmed, max_lines);
                if c != trimmed {
                    st.text = c;
                    st.matched = Some("package".into());
                    st.techniques.push("package-filter".into());
                }
            }
            "docker" | "system"
                if DOCKER_PS.is_match(trimmed)
                    || KUBECTL_GET.is_match(trimmed)
                    || PS_AUX.is_match(trimmed)
                    || LS_LINE.is_match(trimmed) =>
            {
                let c = category::container(trimmed, max_lines);
                if c != trimmed {
                    st.text = c;
                    st.matched = Some("system-table".into());
                    st.techniques.push("system-table-filter".into());
                }
            }
            _ => {}
        }
    }
}

fn category_static(c: &str) -> &'static str {
    match c {
        "git" => "git",
        "build" => "build",
        "test" => "test",
        "package" => "package",
        "docker" => "docker",
        _ => "system",
    }
}

fn finish_compression(
    current: String,
    orig: usize,
    category: &str,
    matched: Option<String>,
    mut techniques: Vec<String>,
    max_chars: usize,
) -> CompressionResult {
    let mut current = current;
    if current.len() > max_chars {
        let mut boundary = max_chars;
        while !current.is_char_boundary(boundary) {
            boundary -= 1;
        }
        let cut = current[..boundary]
            .rfind('\n')
            .filter(|i| *i > max_chars / 2)
            .unwrap_or(boundary);
        current = format!(
            "{}\n... (output truncated at {} chars)",
            &current[..cut],
            max_chars
        );
        techniques.push("char-truncation".into());
    }
    if techniques.is_empty() {
        techniques.push("none".into());
    }
    let comp = estimate_tokens(current.as_bytes());
    let saved = orig.saturating_sub(comp);
    let pct = if orig > 0 && saved > 0 {
        (saved as f64 / orig as f64 * 1000.0).round() / 10.0
    } else {
        0.0
    };
    CompressionResult {
        original_tokens: orig,
        compressed_tokens: comp,
        saved_tokens: saved,
        saved_pct: pct,
        text: current,
        detected_category: category.into(),
        matched_filter: matched,
        techniques_used: techniques,
    }
}
