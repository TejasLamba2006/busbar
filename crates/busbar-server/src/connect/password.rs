//! Go `connect_password*.go`: the dashboard password never comes from argv. On a
//! terminal it is prompted for with echo off; off a terminal it comes from
//! `NINE_ROUTER_PASSWORD`, with the risk printed. A pipe is never read.

use std::{
    io::{self, IsTerminal, Read, Write},
    sync::Arc,
};

use super::errors::{ConnectError, Kind};

/// The non-interactive fallback. The name matches upstream so CI scripts ported
/// from the Node CLI keep working.
pub const PASSWORD_ENV_VAR: &str = "NINE_ROUTER_PASSWORD";

/// Refused outright: generous, and it still catches a pasted key.
const MAX_PASSWORD_LEN: usize = 256;

/// bcrypt's own limit, in bytes. The dashboard's compare silently authenticates
/// a longer password against its 72-byte prefix, so the user would be logging in
/// with a password that is not the one they typed.
const BCRYPT_MAX_PASSWORD_LEN: usize = 72;

/// Printed when the environment fallback is used: the variable is readable by
/// any process running as the same user.
pub const ENV_PASSWORD_WARNING: &str = "Cảnh báo: đang dùng NINE_ROUTER_PASSWORD từ biến môi trường.\n\
Biến môi trường có thể bị đọc bởi tiến trình khác cùng người dùng\n\
(/proc/<pid>/environ trên Linux, danh sách tiến trình trên các hệ khác).\n\
Ưu tiên: chạy tương tác để được nhắc mật khẩu (không echo).";

const DEFAULT_PROMPT: &str = "Mật khẩu dashboard: ";

/// Reads an environment variable; empty when unset.
pub type EnvFn = Arc<dyn Fn(&str) -> String + Send + Sync>;

pub fn process_env() -> EnvFn {
    Arc::new(|name| std::env::var(name).unwrap_or_default())
}

/// The terminal the prompt reads from.
pub enum StdinSource {
    Process,
    File(std::fs::File),
}

impl StdinSource {
    fn is_terminal(&self) -> bool {
        match self {
            Self::Process => io::stdin().is_terminal(),
            Self::File(file) => file.is_terminal(),
        }
    }
}

/// The seams a test needs; every field is optional.
#[derive(Default)]
pub struct PasswordOptions<'a> {
    /// `None` reads the process environment.
    pub env: Option<EnvFn>,
    /// `None` is the process's stdin.
    pub stdin: Option<&'a StdinSource>,
    /// `None` asks the platform.
    pub is_tty: Option<&'a dyn Fn() -> bool>,
    /// Empty means the default prompt.
    pub prompt: &'a str,
    /// Receives the prompt and the env-fallback warning; `None` is stderr.
    pub warn: Option<&'a mut dyn Write>,
}

/// Returns the dashboard password without ever taking it from argv.
pub fn read_connect_password(opts: PasswordOptions<'_>) -> Result<String, ConnectError> {
    let env = opts.env.unwrap_or_else(process_env);
    let process = StdinSource::Process;
    let stdin = opts.stdin.unwrap_or(&process);
    let tty = opts.is_tty.map_or_else(|| stdin.is_terminal(), |is_tty| is_tty());
    let mut stderr = io::stderr();
    let warn: &mut dyn Write = match opts.warn {
        Some(writer) => writer,
        None => &mut stderr,
    };
    let prompt = if opts.prompt.is_empty() {
        DEFAULT_PROMPT
    } else {
        opts.prompt
    };

    if tty {
        let _ = write!(warn, "{prompt}");
        let line = console::read_password(stdin);
        let _ = writeln!(warn); // the user's Enter was not echoed either
        let line = line.map_err(|error| error.prefixed("read password"))?;
        return validate_password(&String::from_utf8_lossy(&line));
    }

    let value = env(PASSWORD_ENV_VAR);
    if !value.is_empty() {
        let _ = writeln!(warn, "{ENV_PASSWORD_WARNING}");
        return validate_password(&value);
    }
    Err(ConnectError::new(
        Kind::NoTty,
        format!("đặt {PASSWORD_ENV_VAR} nếu chạy không tương tác, hoặc chạy lệnh trong terminal thật"),
    ))
}

/// E11. The length is in bytes: bcrypt's limit is a byte limit, so counting
/// characters would let a multi-byte password through to the truncation. The
/// 256-byte check runs first so a 257-character password reports `PasswordTooLong`.
pub fn validate_password(password: &str) -> Result<String, ConnectError> {
    let len = password.len();
    if len > MAX_PASSWORD_LEN {
        return Err(ConnectError::new(Kind::PasswordTooLong, format!("{len} bytes")));
    }
    if len > BCRYPT_MAX_PASSWORD_LEN {
        return Err(ConnectError::new(
            Kind::PasswordTruncatedByBcrypt,
            format!(
                "{len} bytes (bcrypt chỉ dùng {BCRYPT_MAX_PASSWORD_LEN} byte đầu, phần còn lại bị bỏ qua)"
            ),
        ));
    }
    Ok(password.to_owned())
}

/// Reads up to the newline. Only a CR that terminates the line is dropped: a CR
/// in the middle is a byte the user typed, and dropping it would authenticate a
/// password they never typed. Stops reading past the length limit rather than
/// buffering an unbounded paste; the length check reports it.
pub fn read_line(reader: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        match reader.read(&mut byte) {
            Ok(0) => return Ok(out),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
        if byte[0] == b'\n' {
            if out.last() == Some(&b'\r') {
                out.pop();
            }
            return Ok(out);
        }
        out.push(byte[0]);
        if out.len() > MAX_PASSWORD_LEN {
            return Ok(out);
        }
    }
}

/// The long spellings that are forbidden: matched as a separate argument or as `--name=value`.
const PASSWORD_FLAG_NAMES: [&str; 3] = ["--password", "--pass", "--pw"];

/// A short flag takes its value attached ("-pSECRET"), the one spelling no
/// amount of grepping the shell history finds.
const PASSWORD_SHORT_FLAG: &str = "-p";

/// E12: the command line carries a password flag. The error names the flag
/// and never what came after it: echoing it would put the secret in the
/// terminal and in any log that captured the error.
pub fn reject_password_flag(args: &[String]) -> Result<(), ConnectError> {
    for arg in args {
        if arg == "--" {
            return Ok(());
        }
        if let Some(flag) = banned_password_flag(arg) {
            return Err(ConnectError::new(
                Kind::PasswordFlagRemoved,
                format!(
                    "bỏ {flag} để tránh lộ mật khẩu qua lịch sử shell; hãy chạy tương tác hoặc dùng {PASSWORD_ENV_VAR}"
                ),
            ));
        }
    }
    Ok(())
}

/// The flag name to put in the error ("-p" for "-pSECRET"), never the value.
/// "-proxy" is a different flag; "-proxySECRET" is not one anyone defines.
fn banned_password_flag(arg: &str) -> Option<&'static str> {
    let name = arg.split('=').next().unwrap_or(arg);
    if let Some(banned) = PASSWORD_FLAG_NAMES.iter().find(|banned| **banned == name) {
        return Some(banned);
    }
    if name == "-proxy" {
        return None;
    }
    (name == PASSWORD_SHORT_FLAG
        || (name.starts_with(PASSWORD_SHORT_FLAG) && !name.starts_with("--")))
    .then_some(PASSWORD_SHORT_FLAG)
}

#[cfg(unix)]
mod console {
    use std::{io, os::fd::AsRawFd};

    use super::{ConnectError, Kind, StdinSource, read_line};

    /// ECHO off keeps the password off the screen. ISIG off keeps the terminal
    /// usable if the prompt is interrupted: with ISIG set, Ctrl+C kills the
    /// process before the restore runs and the shell is left with echo off.
    /// ICANON and the control characters are untouched, so backspace works.
    pub(super) fn echo_off(termios: &libc::termios) -> libc::termios {
        let mut next = *termios;
        next.c_lflag &= !libc::ECHO;
        next.c_lflag &= !libc::ISIG;
        next
    }

    struct Restore {
        fd: libc::c_int,
        old: libc::termios,
    }

    impl Drop for Restore {
        fn drop(&mut self) {
            // SAFETY: `fd` is a live descriptor owned by the caller for the whole read.
            unsafe { libc::tcsetattr(self.fd, libc::TCSANOW, &self.old) };
        }
    }

    /// One line with echo off; the original termios is restored on every path.
    pub(super) fn read_password(source: &StdinSource) -> Result<Vec<u8>, ConnectError> {
        let fd = match source {
            StdinSource::Process => libc::STDIN_FILENO,
            StdinSource::File(file) => file.as_raw_fd(),
        };
        // SAFETY: an all-zero termios is a valid out-parameter for tcgetattr.
        let mut old: libc::termios = unsafe { std::mem::zeroed() };
        // SAFETY: `old` is a valid termios and `fd` a live descriptor.
        if unsafe { libc::tcgetattr(fd, &mut old) } != 0 {
            return Err(ConnectError::new(Kind::NoTty, io::Error::last_os_error()));
        }
        let quiet = echo_off(&old);
        // SAFETY: `quiet` is a valid termios.
        if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &quiet) } != 0 {
            return Err(ConnectError::other(format!(
                "disable echo: {}",
                io::Error::last_os_error()
            )));
        }
        let _restore = Restore { fd, old };
        let line = match source {
            StdinSource::Process => read_line(&mut io::stdin().lock()),
            StdinSource::File(file) => read_line(&mut &*file),
        };
        line.map_err(|error| ConnectError::other(error.to_string()))
    }
}

#[cfg(windows)]
mod console {
    use std::{ffi::c_void, io, os::windows::io::AsRawHandle};

    use super::{ConnectError, Kind, StdinSource, read_line};

    const ENABLE_ECHO_INPUT: u32 = 0x0004;
    const STD_INPUT_HANDLE: u32 = -10i32 as u32;

    unsafe extern "system" {
        fn GetStdHandle(id: u32) -> *mut c_void;
        fn GetConsoleMode(handle: *mut c_void, mode: *mut u32) -> i32;
        fn SetConsoleMode(handle: *mut c_void, mode: u32) -> i32;
    }

    /// Clears ENABLE_ECHO_INPUT and leaves every other console mode bit alone, so
    /// line editing and Ctrl+C keep working while the password is typed.
    pub(super) fn echo_off_windows(mode: u32) -> u32 {
        mode & !ENABLE_ECHO_INPUT
    }

    struct Restore {
        handle: *mut c_void,
        old: u32,
    }

    impl Drop for Restore {
        fn drop(&mut self) {
            // SAFETY: the handle is the console input handle that was read from.
            unsafe { SetConsoleMode(self.handle, self.old) };
        }
    }

    /// One line from the console with echo disabled; the previous mode is
    /// restored on every path.
    pub(super) fn read_password(source: &StdinSource) -> Result<Vec<u8>, ConnectError> {
        let handle = match source {
            // SAFETY: GetStdHandle has no preconditions.
            StdinSource::Process => unsafe { GetStdHandle(STD_INPUT_HANDLE) },
            StdinSource::File(file) => file.as_raw_handle(),
        };
        let mut old = 0u32;
        // SAFETY: `old` is a valid out-parameter; a non-console handle just fails.
        if unsafe { GetConsoleMode(handle, &mut old) } == 0 {
            return Err(ConnectError::new(Kind::NoTty, io::Error::last_os_error()));
        }
        // SAFETY: the mode was read from this handle a line above.
        if unsafe { SetConsoleMode(handle, echo_off_windows(old)) } == 0 {
            return Err(ConnectError::other(format!(
                "disable echo: {}",
                io::Error::last_os_error()
            )));
        }
        let _restore = Restore { handle, old };
        let line = match source {
            StdinSource::Process => read_line(&mut io::stdin().lock()),
            StdinSource::File(file) => read_line(&mut &*file),
        };
        line.map_err(|error| ConnectError::other(error.to_string()))
    }
}

/// Platforms without a termios implementation report "no terminal" rather than
/// guessing: the user is told to set the variable instead of typing into a
/// prompt that would echo.
#[cfg(not(any(unix, windows)))]
mod console {
    use super::{ConnectError, Kind, StdinSource};

    pub(super) fn read_password(_: &StdinSource) -> Result<Vec<u8>, ConnectError> {
        Err(ConnectError::bare(Kind::NoTty))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_with(value: &'static str) -> EnvFn {
        Arc::new(move |name| {
            if name == PASSWORD_ENV_VAR { value.to_owned() } else { String::new() }
        })
    }

    // A non-ASCII password must not trip the length rule: E11 counts bytes
    // because bcrypt counts bytes.
    // go: internal/clientconfig/connect_password_test.go::TestValidatePassword
    #[test]
    fn validate_password_limits() {
        let cases: [(&str, String, Option<Kind>); 9] = [
            ("empty", String::new(), None),
            ("short", "s3cr3t".into(), None),
            ("at the bcrypt limit", "a".repeat(72), None),
            ("one past the bcrypt limit", "a".repeat(73), Some(Kind::PasswordTruncatedByBcrypt)),
            ("past the bcrypt limit", "a".repeat(100), Some(Kind::PasswordTruncatedByBcrypt)),
            ("at the overall limit", "a".repeat(256), Some(Kind::PasswordTruncatedByBcrypt)),
            ("one past the overall limit", "a".repeat(257), Some(Kind::PasswordTooLong)),
            ("multibyte over the overall limit", "ậ".repeat(100), Some(Kind::PasswordTooLong)),
            ("multibyte over the bcrypt limit", "ậ".repeat(40), Some(Kind::PasswordTruncatedByBcrypt)),
        ];
        for (name, password, want) in cases {
            match (validate_password(&password), want) {
                (Ok(_), None) => {}
                (Err(error), Some(kind)) => assert!(error.is(kind), "{name}: {error}"),
                (got, want) => panic!("{name}: got {got:?}, want {want:?}"),
            }
        }
    }

    // The byte limit, not the rune limit.
    // go: internal/clientconfig/connect_password_test.go::TestValidatePassword_CountsBytesNotRunes
    #[test]
    fn validate_password_counts_bytes_not_runes() {
        let long = "ậ".repeat(100);
        assert_eq!(long.len(), 300);
        assert!(validate_password(&long).unwrap_err().is(Kind::PasswordTooLong));
        // 24 runes of "ậ" is exactly bcrypt's 72 bytes and must pass.
        let at_limit = "ậ".repeat(24);
        assert_eq!(at_limit.len(), 72);
        validate_password(&at_limit).expect("72-byte multibyte password refused");
    }

    // Off a terminal with the variable set, the fallback is used and the risk is
    // printed: silence here would be the failure.
    // go: internal/clientconfig/connect_password_test.go::TestReadConnectPassword_EnvFallbackWarns
    #[test]
    fn read_connect_password_env_fallback_warns() {
        let mut warn = Vec::new();
        let not_tty = || false;
        let got = read_connect_password(PasswordOptions {
            env: Some(env_with("s3cr3t")),
            is_tty: Some(&not_tty),
            warn: Some(&mut warn),
            ..Default::default()
        })
        .expect("env fallback refused");
        assert_eq!(got, "s3cr3t");
        let warn = String::from_utf8(warn).unwrap();
        assert!(warn.contains(PASSWORD_ENV_VAR), "warning = {warn:?}");
        assert!(warn.contains("/proc/"), "warning does not say who can read the variable: {warn:?}");
    }

    fn pipe_file() -> (std::fs::File, std::fs::File) {
        let (reader, writer) = io::pipe().unwrap();
        #[cfg(unix)]
        let into_file = |fd: std::os::fd::OwnedFd| std::fs::File::from(fd);
        #[cfg(windows)]
        let into_file = |handle: std::os::windows::io::OwnedHandle| std::fs::File::from(handle);
        (into_file(reader.into()), into_file(writer.into()))
    }

    // No terminal and no env is E10, never a read from the pipe: a pipe can hold
    // anything, and consuming it silently is the hidden behaviour that is ruled out.
    // go: internal/clientconfig/connect_password_test.go::TestReadConnectPassword_NoTTYNoEnv
    #[test]
    fn read_connect_password_no_tty_no_env() {
        let (mut reader, mut writer) = pipe_file();
        writer.write_all(b"piped-secret\n").unwrap();
        drop(writer);
        let stdin = StdinSource::File(reader.try_clone().unwrap());
        let mut warn = Vec::new();
        let not_tty = || false;
        let error = read_connect_password(PasswordOptions {
            env: Some(env_with("")),
            stdin: Some(&stdin),
            is_tty: Some(&not_tty),
            warn: Some(&mut warn),
            ..Default::default()
        })
        .unwrap_err();
        assert!(error.is(Kind::NoTty), "{error}");
        assert!(error.to_string().contains(PASSWORD_ENV_VAR), "{error}");
        // Nothing was consumed: the bytes are still there for whoever owns the pipe.
        let mut buffer = [0u8; 64];
        assert!(reader.read(&mut buffer).unwrap() > 0, "the pipe was drained");
    }

    // The removed flag is refused with a reason, and the value after it is not
    // echoed back; the attached short form is the one a "="-only split misses.
    // go: internal/clientconfig/connect_password_test.go::TestRejectPasswordFlag
    #[test]
    fn reject_password_flag_cases() {
        let cases: [(&str, &[&str], bool); 11] = [
            ("--password=value", &["--password=secret"], true),
            ("--password alone", &["--password", "secret"], true),
            ("short form", &["-p", "secret"], true),
            ("short form with attached value", &["-pSECRET"], true),
            ("--pass", &["--pass=hunter2"], true),
            ("--pw", &["--pw=xyz"], true),
            ("flag after --", &["--", "--password=secret"], false),
            ("unrelated flags", &["--dry-run", "--allow-insecure"], false),
            ("prefix lookalike", &["--passwordless=x"], false),
            ("short flag that is not a password", &["-proxy"], false),
            ("short flag with value that is not a password", &["-proxy=http://x"], false),
        ];
        for (name, args, rejected) in cases {
            let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
            let result = reject_password_flag(&args);
            assert_eq!(result.is_err(), rejected, "{name}: {result:?}");
            let Err(error) = result else { continue };
            assert!(error.is(Kind::PasswordFlagRemoved), "{name}: {error}");
            for secret in ["secret", "hunter2", "xyz", "SECRET"] {
                assert!(!error.to_string().contains(secret), "{name}: error echoes {secret}");
            }
        }
    }

    // go: internal/clientconfig/connect_password_test.go::TestRejectPasswordFlag_NamesTheFlagNotTheValue
    #[test]
    fn reject_password_flag_names_the_flag_not_the_value() {
        let error = reject_password_flag(&["-pSECRET".to_owned()]).unwrap_err();
        assert!(error.to_string().contains("-p"), "{error}");
        assert!(!error.to_string().contains("SECRET"), "error echoes the value: {error}");
    }

    // A CR that ends the line is dropped (CRLF); a CR inside the password is content.
    // go: internal/clientconfig/connect_password_test.go::TestReadLine
    #[test]
    fn read_line_cases() {
        for (input, want) in [
            ("abc\n", "abc"),
            ("abc\r\n", "abc"),
            ("abc", "abc"),
            ("\n", ""),
            ("pa\rss\n", "pa\rss"),
            ("pa\rss", "pa\rss"),
            ("a\rb\r\n", "a\rb"),
            ("\r\n", ""),
        ] {
            let got = read_line(&mut input.as_bytes()).unwrap();
            assert_eq!(got, want.as_bytes(), "{input:?}");
        }
    }

    // The prompt goes to the warning channel, never to stdout.
    // go: internal/clientconfig/connect_password_test.go::TestReadConnectPassword_PromptGoesToWarnWriter
    #[test]
    fn read_connect_password_prompt_goes_to_warn_writer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stdin");
        std::fs::write(&path, "typed\n").unwrap();
        let stdin = StdinSource::File(std::fs::File::open(&path).unwrap());
        let mut warn = Vec::new();
        // is_tty lies on purpose: reading a regular file as a console fails, and
        // the failure is what is reported.
        let lying_tty = || true;
        let result = read_connect_password(PasswordOptions {
            env: Some(env_with("")),
            stdin: Some(&stdin),
            is_tty: Some(&lying_tty),
            warn: Some(&mut warn),
            ..Default::default()
        });
        if result.is_ok() {
            return; // the platform accepted a regular file as a console
        }
        let warn = String::from_utf8(warn).unwrap();
        assert!(warn.contains("Mật khẩu"), "warn = {warn:?}");
    }

    #[cfg(unix)]
    mod posix {
        use super::super::console::echo_off;

        fn termios(lflag: libc::tcflag_t) -> libc::termios {
            // SAFETY: an all-zero termios is a valid value.
            let mut value: libc::termios = unsafe { std::mem::zeroed() };
            value.c_lflag = lflag;
            value
        }

        // The bits the prompt clears are ECHO and ISIG, and nothing else.
        // go: internal/clientconfig/connect_password_posix_test.go::TestEchoOff_ClearsEchoAndIsig
        #[test]
        fn echo_off_clears_echo_and_isig() {
            let other = libc::ICANON;
            let cases = [
                ("echo plus signal bits", termios(libc::ECHO | libc::ISIG | other)),
                ("echo already off", termios(libc::ISIG | other)),
                ("signal already off", termios(libc::ECHO | other)),
                ("everything on", termios(!0)),
                ("nothing on", termios(0)),
            ];
            for (name, input) in cases {
                let want = input.c_lflag & !libc::ECHO & !libc::ISIG;
                let got = echo_off(&input);
                assert_eq!(got.c_lflag & libc::ECHO, 0, "{name}: ECHO left set");
                assert_eq!(got.c_lflag & libc::ISIG, 0, "{name}: ISIG left set");
                assert_eq!(got.c_lflag, want, "{name}: only ECHO and ISIG may be cleared");
            }
        }

        // go: internal/clientconfig/connect_password_posix_test.go::TestEchoOff_KeepsCanonicalMode
        #[test]
        fn echo_off_keeps_canonical_mode() {
            let got = echo_off(&termios(libc::ECHO | libc::ISIG | libc::ICANON));
            assert_ne!(got.c_lflag & libc::ICANON, 0, "backspace would stop working");
        }

        // The restore path writes the original termios back, so echo_off must
        // not touch the caller's value.
        // go: internal/clientconfig/connect_password_posix_test.go::TestEchoOff_DoesNotMutateInput
        #[test]
        fn echo_off_does_not_mutate_input() {
            let mut input = termios(libc::ECHO | libc::ISIG | libc::ICANON);
            input.c_iflag = libc::ICRNL;
            let before = input.c_lflag;
            let out = echo_off(&input);
            assert_eq!(input.c_lflag, before, "input termios mutated");
            assert_eq!(out.c_iflag, libc::ICRNL, "an unrelated flag was dropped");
        }
    }

    #[cfg(windows)]
    mod windows {
        use super::super::console::echo_off_windows;

        const ENABLE_ECHO_INPUT: u32 = 0x0004;
        const ENABLE_LINE_INPUT: u32 = 0x0002;
        const ENABLE_PROCESSED_INPUT: u32 = 0x0001;

        #[test]
        fn echo_off_windows_clears_only_echo_input() {
            let other = ENABLE_LINE_INPUT | ENABLE_PROCESSED_INPUT;
            for (name, mode) in [
                ("echo plus editing bits", ENABLE_ECHO_INPUT | other),
                ("echo already off", other),
                ("everything on", u32::MAX),
                ("nothing on", 0),
            ] {
                let got = echo_off_windows(mode);
                assert_eq!(got & ENABLE_ECHO_INPUT, 0, "{name}: still has ENABLE_ECHO_INPUT");
                assert_eq!(got, mode & !ENABLE_ECHO_INPUT, "{name}: only the echo bit may be cleared");
            }
        }

        #[test]
        fn echo_off_windows_does_not_mutate_input() {
            let mode = ENABLE_ECHO_INPUT | ENABLE_LINE_INPUT;
            let before = mode;
            let _ = echo_off_windows(mode);
            assert_eq!(mode, before);
        }
    }
}
