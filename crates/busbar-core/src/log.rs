//! App log file sink with size rotation, retention and a bounded tail reader
//! (Go `internal/log/file.go`).
//!
//! `LOG_FILE` is an append-only file; this keeps it bounded: size-triggered rotation,
//! retention by age, a cap on rotated files, a periodic re-check, and a reopened
//! writer after each rotation.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex,
        mpsc::{self, Sender},
    },
    thread,
    time::{Duration, SystemTime},
};

use chrono::{DateTime, Local};

pub const DEFAULT_MAX_FILE_SIZE: i64 = 50 << 20;
pub const DEFAULT_RETENTION_DAYS: i64 = 7;
pub const DEFAULT_MAX_FILES: i64 = 20;
pub const DEFAULT_CHECK_MILLIS: i64 = 60_000;

/// Mask a secret while preserving four characters at each end for identification.
pub fn mask_secret(secret: &str) -> String {
    let chars = secret.chars().collect::<Vec<_>>();
    if chars.len() <= 8 {
        "***".to_owned()
    } else {
        format!(
            "{}...{}",
            chars[..4].iter().collect::<String>(),
            chars[chars.len() - 4..].iter().collect::<String>()
        )
    }
}
const TAIL_INITIAL_WINDOW_BYTES: u64 = 256 << 10;
const TAIL_MAX_SCAN_BYTES: u64 = 8 << 20;
const ROTATED_STAMP_FORMAT: &str = "%Y-%m-%d_%H%M%S";

/// `APP_LOG_MAX_FILE_SIZE`: a unit suffix (k/m/g, with or without the b) scales the
/// number, a bare number is bytes; anything unparseable falls back to 50 MB.
pub fn parse_app_log_file_size(raw: &str) -> i64 {
    let lower = raw.trim().to_lowercase();
    if lower.is_empty() {
        return DEFAULT_MAX_FILE_SIZE;
    }
    let (digits, mult) = [
        ("kb", 1i64 << 10),
        ("mb", 1 << 20),
        ("gb", 1 << 30),
        ("k", 1 << 10),
        ("m", 1 << 20),
        ("g", 1 << 30),
    ]
    .iter()
    .find_map(|(suffix, m)| lower.strip_suffix(suffix).map(|d| (d, *m)))
    .unwrap_or((lower.as_str(), 1));
    match digits.trim().parse::<i64>() {
        Ok(n) if n > 0 => n.saturating_mul(mult),
        _ => DEFAULT_MAX_FILE_SIZE,
    }
}

fn positive_int(raw: &str, fallback: i64) -> i64 {
    raw.trim()
        .parse::<i64>()
        .ok()
        .filter(|n| *n > 0)
        .unwrap_or(fallback)
}

/// Rotation settings.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub max_size: i64,
    pub retention_days: i64,
    pub max_files: i64,
    pub check_interval: Duration,
}

impl Options {
    /// From `APP_LOG_MAX_FILE_SIZE`, `APP_LOG_RETENTION_DAYS`, `APP_LOG_MAX_FILES`
    /// and `APP_LOG_ROTATION_CHECK_INTERVAL_MS` read through `get`.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Options {
        let val = |k: &str| get(k).unwrap_or_default();
        Options {
            max_size: parse_app_log_file_size(&val("APP_LOG_MAX_FILE_SIZE")),
            retention_days: positive_int(&val("APP_LOG_RETENTION_DAYS"), DEFAULT_RETENTION_DAYS),
            max_files: positive_int(&val("APP_LOG_MAX_FILES"), DEFAULT_MAX_FILES),
            check_interval: Duration::from_millis(positive_int(
                &val("APP_LOG_ROTATION_CHECK_INTERVAL_MS"),
                DEFAULT_CHECK_MILLIS,
            ) as u64),
        }
    }

    pub fn from_env() -> Options {
        Options::from_lookup(|k| std::env::var(k).ok())
    }
}

/// `<base>.<stamp><ext>` next to `path`.
pub fn rotated_path(path: &Path, now: DateTime<Local>) -> PathBuf {
    let ext = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let base = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    path.with_file_name(format!("{base}.{}{ext}", now.format(ROTATED_STAMP_FORMAT)))
}

/// The rotated files of `path` (`<base>.*<ext>`, never the active file itself),
/// filtered by `keep(name, mtime)`.
fn rotated_names(path: &Path, keep: impl Fn(&str, SystemTime) -> bool) -> Vec<PathBuf> {
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let base = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let prefix = format!(
        "{}.",
        path.file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default()
    );
    entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let meta = e.metadata().ok()?;
            if meta.is_dir() || name == base || !name.starts_with(&prefix) || !name.ends_with(&ext)
            {
                return None;
            }
            keep(&name, meta.modified().ok()?).then(|| dir.join(name))
        })
        .collect()
}

/// Renames `path` to its rotated name when it reached `max_size`; `None` when
/// nothing happened (missing file, under the limit, archive name taken or a failed
/// rename: the policy then keeps writing to the same file).
pub fn rotate_if_needed(path: &Path, max_size: i64, now: DateTime<Local>) -> Option<PathBuf> {
    let meta = fs::metadata(path).ok()?;
    if (meta.len() as i64) < max_size {
        return None;
    }
    let rotated = rotated_path(path, now);
    // Sub-second checks can reuse the same stamp: leave the active file for the next check.
    let free =
        matches!(fs::symlink_metadata(&rotated), Err(e) if e.kind() == io::ErrorKind::NotFound);
    (free && fs::rename(path, &rotated).is_ok()).then_some(rotated)
}

/// Deletes rotated files whose mtime is past the retention window.
pub fn cleanup_old_rotated_files(path: &Path, retention_days: i64, now: DateTime<Local>) {
    if retention_days <= 0 {
        return;
    }
    let cutoff: SystemTime = (now - chrono::Duration::days(retention_days)).into();
    for name in rotated_names(path, |_, mtime| mtime < cutoff) {
        let _ = fs::remove_file(name);
    }
}

/// Keeps only the `max_files` newest rotated files.
pub fn cleanup_overflow_rotated_files(path: &Path, max_files: i64) {
    if max_files <= 0 {
        return;
    }
    let mut files: Vec<(PathBuf, SystemTime)> = rotated_names(path, |_, _| true)
        .into_iter()
        .filter_map(|p| {
            fs::metadata(&p)
                .and_then(|m| m.modified())
                .ok()
                .map(|t| (p, t))
        })
        .collect();
    files.sort_by_key(|file| std::cmp::Reverse(file.1));
    for (name, _) in files.into_iter().skip(max_files as usize) {
        let _ = fs::remove_file(name);
    }
}

pub fn open_app_log_writer(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o644);
    }
    options.open(path)
}

struct WriterState {
    file: File,
    reopen: bool,
}

/// The process-wide file sink; writes are serialised so none fall into the gap
/// between a rename and the new file opening.
pub struct AppLogWriter {
    state: Mutex<WriterState>,
    pub path: PathBuf,
}

impl AppLogWriter {
    /// `reopen` marks a writer whose active path is still being re-acquired.
    pub fn new(file: File, path: PathBuf, reopen: bool) -> AppLogWriter {
        AppLogWriter {
            state: Mutex::new(WriterState { file, reopen }),
            path,
        }
    }

    pub fn write(&self, buf: &[u8]) -> io::Result<usize> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.file.write(buf)
    }

    /// Rotates when oversize and reopens the writer. When reopening fails the
    /// archive keeps receiving lines, and pruning is skipped (returns `false`)
    /// until a later tick reopens the active path.
    pub fn rotate(&self, max_size: i64, now: DateTime<Local>) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !state.reopen && rotate_if_needed(&self.path, max_size, now).is_none() {
            return true;
        }
        match open_app_log_writer(&self.path) {
            Ok(file) => {
                state.reopen = false;
                state.file = file;
                true
            }
            Err(_) => {
                state.reopen = true;
                false
            }
        }
    }

    /// One periodic pass: rotate when oversize, then bound the directory by age
    /// and by count. A delayed tick from a closed sink never touches a newer one.
    pub fn rotate_once(self: &Arc<Self>, opts: &Options, now: DateTime<Local>) {
        let sink = SINK.lock().unwrap_or_else(|e| e.into_inner());
        if !sink.as_ref().is_some_and(|s| Arc::ptr_eq(&s.writer, self))
            || !self.rotate(opts.max_size, now)
        {
            return;
        }
        cleanup_old_rotated_files(&self.path, opts.retention_days, now);
        cleanup_overflow_rotated_files(&self.path, opts.max_files);
    }
}

struct Sink {
    writer: Arc<AppLogWriter>,
    /// Dropping the sender stops the rotation thread.
    _stop: Sender<()>,
}

static SINK: LazyLock<Mutex<Option<Sink>>> = LazyLock::new(|| Mutex::new(None));

/// Opens `path` as the log sink, runs one rotation pass (an oversize file left by
/// the previous process rotates now) and starts the periodic re-check. Fails only
/// when the file cannot be opened.
pub fn open_app_log_file(path: &Path) -> io::Result<()> {
    open_app_log_file_with(path, Options::from_env())
}

pub fn open_app_log_file_with(path: &Path, opts: Options) -> io::Result<()> {
    let mut sink = SINK.lock().unwrap_or_else(|e| e.into_inner());
    if sink.is_some() {
        return Ok(());
    }
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(dir)?;
    }
    let now = Local::now();
    let _ = rotate_if_needed(path, opts.max_size, now);
    cleanup_old_rotated_files(path, opts.retention_days, now);
    cleanup_overflow_rotated_files(path, opts.max_files);
    let writer = Arc::new(AppLogWriter::new(
        open_app_log_writer(path)?,
        path.to_owned(),
        false,
    ));
    let (stop, stopped) = mpsc::channel::<()>();
    let ticking = writer.clone();
    thread::spawn(move || {
        // `recv_timeout` errors with Disconnected once the sink is closed.
        while let Err(mpsc::RecvTimeoutError::Timeout) = stopped.recv_timeout(opts.check_interval) {
            ticking.rotate_once(&opts, Local::now());
        }
    });
    *sink = Some(Sink {
        writer,
        _stop: stop,
    });
    Ok(())
}

/// Stops the rotation loop and sends output back to stderr. Idempotent.
pub fn close_app_log_file() {
    *SINK.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// The active sink's writer, if one is open.
pub fn app_log_writer() -> Option<Arc<AppLogWriter>> {
    SINK.lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|s| s.writer.clone())
}

/// The sink's path, or `LOG_FILE` when no sink was opened.
pub fn app_log_file_path() -> String {
    app_log_file_path_with(|k| std::env::var(k).ok())
}

pub fn app_log_file_path_with(env: impl Fn(&str) -> Option<String>) -> String {
    match app_log_writer() {
        Some(w) => w.path.to_string_lossy().into_owned(),
        None => env("LOG_FILE").unwrap_or_default(),
    }
}

/// `io::Write` that logs go through: the file sink when open, else stderr.
#[derive(Clone, Copy, Default)]
pub struct LogOutput;

impl Write for LogOutput {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match app_log_writer() {
            Some(w) => w.write(buf),
            None => io::stderr().write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Up to `limit` complete lines from the end of `path`, reading doubling windows
/// from the end; a leading partial line cut by the window is dropped.
pub fn tail_file_lines(path: &Path, limit: usize) -> io::Result<Vec<String>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    if size == 0 {
        return Ok(Vec::new());
    }
    let mut window = TAIL_INITIAL_WINDOW_BYTES.min(size);
    loop {
        let start = size - window;
        let mut lines = read_window_lines(&mut file, start, size - start)?;
        if lines.len() >= limit || start == 0 || size - start >= TAIL_MAX_SCAN_BYTES {
            if lines.len() > limit {
                lines.drain(..lines.len() - limit);
            }
            return Ok(lines);
        }
        window = (window * 2).min(size);
    }
}

fn read_window_lines(file: &mut File, start: u64, length: u64) -> io::Result<Vec<String>> {
    if length == 0 {
        return Ok(Vec::new());
    }
    file.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::with_capacity(length as usize);
    Read::by_ref(file).take(length).read_to_end(&mut buf)?;
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if start > 0 {
        match text.find('\n') {
            Some(i) => text.drain(..=i),
            None => return Ok(Vec::new()),
        };
    }
    Ok(text
        .split('\n')
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect())
}
