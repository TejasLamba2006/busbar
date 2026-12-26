use http::StatusCode;

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Gateway-wide error. Every variant maps to an HTTP status via [`Error::status`].
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("bad request: {0}")]
    BadRequest(String),
    #[error("unauthorized: {0}")]
    Unauthorized(String),
    #[error("forbidden: {0}")]
    Forbidden(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("rate limited: {0}")]
    RateLimited(String),
    /// The upstream provider answered with a non-success status.
    #[error("upstream {status}: {body}")]
    Upstream { status: u16, body: String },
    /// Transport-level failure talking to an upstream (connect, TLS, timeout, stall).
    #[error("upstream transport: {0}")]
    Transport(String),
    #[error("database: {0}")]
    Db(String),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("internal: {0}")]
    Internal(String),
}

impl Error {
    pub fn status(&self) -> StatusCode {
        match self {
            Error::BadRequest(_) | Error::Json(_) => StatusCode::BAD_REQUEST,
            Error::Unauthorized(_) => StatusCode::UNAUTHORIZED,
            Error::Forbidden(_) => StatusCode::FORBIDDEN,
            Error::NotFound(_) => StatusCode::NOT_FOUND,
            Error::Conflict(_) => StatusCode::CONFLICT,
            Error::RateLimited(_) => StatusCode::TOO_MANY_REQUESTS,
            Error::Upstream { status, .. } => {
                StatusCode::from_u16(*status).unwrap_or(StatusCode::BAD_GATEWAY)
            }
            Error::Transport(_) => StatusCode::BAD_GATEWAY,
            Error::Db(_) | Error::Io(_) | Error::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    /// A copy for callers that share one failed attempt; `Error` is not `Clone` because of its
    /// wrapped `json`/`io` sources, which come back as `Internal` with the same message.
    pub fn replicate(&self) -> Self {
        match self {
            Error::BadRequest(message) => Error::BadRequest(message.clone()),
            Error::Unauthorized(message) => Error::Unauthorized(message.clone()),
            Error::Forbidden(message) => Error::Forbidden(message.clone()),
            Error::NotFound(message) => Error::NotFound(message.clone()),
            Error::Conflict(message) => Error::Conflict(message.clone()),
            Error::RateLimited(message) => Error::RateLimited(message.clone()),
            Error::Upstream { status, body } => Error::Upstream {
                status: *status,
                body: body.clone(),
            },
            Error::Transport(message) => Error::Transport(message.clone()),
            Error::Db(message) => Error::Db(message.clone()),
            Error::Internal(message) => Error::Internal(message.clone()),
            Error::Json(_) | Error::Io(_) => Error::Internal(self.to_string()),
        }
    }

    pub fn bad_request(msg: impl Into<String>) -> Self {
        Error::BadRequest(msg.into())
    }
    pub fn internal(msg: impl Into<String>) -> Self {
        Error::Internal(msg.into())
    }
}
