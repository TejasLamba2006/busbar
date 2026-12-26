//! Go `connect_errors.go`: the sentinels the CLI maps to messages. Rust has no
//! `errors.Is`, so each error carries the sentinel it wraps as a `Kind`; the
//! message is the same `sentinel: detail` text Go builds with `%w`.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// E1: a string that does not parse, or parses to nothing usable.
    InvalidUrl,
    /// E2: a scheme other than http or https.
    UnsupportedScheme,
    /// E3: a `user:pass@` component, refused with no exception.
    UserinfoNotAllowed,
    /// E4: a query string or fragment.
    QueryFragmentNotAllowed,
    /// E5: a path other than "" or "/".
    PathNotAllowed,
    /// E6: port 0, a leading zero, or outside 1-65535.
    InvalidPort,
    /// E7: a hostname holding any rune above 127.
    NonAsciiHostname,
    /// E8: plaintext HTTP where it would leave the machine.
    InsecureConnection,
    /// E9: a host the SSRF guard refused.
    BlockedHost,
    /// E10: no terminal for the prompt and no `NINE_ROUTER_PASSWORD`.
    NoTty,
    /// E11: a password above 256 bytes.
    PasswordTooLong,
    /// E11b: a password above bcrypt's 72-byte limit.
    PasswordTruncatedByBcrypt,
    /// E12: the removed `--password` flag.
    PasswordFlagRemoved,
    /// An https hop tried to become http.
    RedirectDowngrade,
    /// The origin changed while a credential was attached.
    RedirectCrossOrigin,
    /// More than five redirect hops.
    TooManyRedirects,
}

impl Kind {
    pub const fn sentinel(self) -> &'static str {
        match self {
            Self::InvalidUrl => "connect: invalid URL",
            Self::UnsupportedScheme => "connect: unsupported URL scheme",
            Self::UserinfoNotAllowed => "connect: URL must not contain user:password@",
            Self::QueryFragmentNotAllowed => "connect: URL must not contain a query or fragment",
            Self::PathNotAllowed => "connect: URL must not contain a path",
            Self::InvalidPort => "connect: invalid port",
            Self::NonAsciiHostname => "connect: hostname must be ASCII",
            Self::InsecureConnection => "connect: plaintext HTTP is not allowed here",
            Self::BlockedHost => "connect: host is blocked",
            Self::NoTty => "connect: a terminal is required to enter the password",
            Self::PasswordTooLong => "connect: password is longer than 256 characters",
            Self::PasswordTruncatedByBcrypt => {
                "connect: password is longer than bcrypt's 72-byte limit"
            }
            Self::PasswordFlagRemoved => "connect: --password has been removed",
            Self::RedirectDowngrade => "connect: server redirected from HTTPS to HTTP",
            Self::RedirectCrossOrigin => "connect: server redirected to a different origin",
            Self::TooManyRedirects => "connect: too many redirects",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectError {
    kind: Option<Kind>,
    message: String,
}

impl ConnectError {
    /// `fmt.Errorf("%w: %s", sentinel, detail)`.
    pub fn new(kind: Kind, detail: impl fmt::Display) -> Self {
        Self {
            kind: Some(kind),
            message: format!("{}: {detail}", kind.sentinel()),
        }
    }

    /// The bare sentinel, `fmt.Errorf("%w", sentinel)`.
    pub fn bare(kind: Kind) -> Self {
        Self {
            kind: Some(kind),
            message: kind.sentinel().to_owned(),
        }
    }

    /// A message that already carries its sentinel text.
    pub fn with_kind(kind: Option<Kind>, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    /// An error that wraps no sentinel.
    pub fn other(message: impl Into<String>) -> Self {
        Self {
            kind: None,
            message: message.into(),
        }
    }

    pub fn kind(&self) -> Option<Kind> {
        self.kind
    }

    /// Go `errors.Is(err, sentinel)`.
    pub fn is(&self, kind: Kind) -> bool {
        self.kind == Some(kind)
    }

    /// Same sentinel, message put behind `prefix` (`fmt.Errorf("prefix: %w", err)`).
    pub fn prefixed(mut self, prefix: &str) -> Self {
        self.message = format!("{prefix}: {}", self.message);
        self
    }

    /// Same sentinel, text appended (`fmt.Errorf("%w (note)", err)`).
    pub fn suffixed(mut self, suffix: &str) -> Self {
        self.message.push_str(suffix);
        self
    }
}

impl fmt::Display for ConnectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ConnectError {}
