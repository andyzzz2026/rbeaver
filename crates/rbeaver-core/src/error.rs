use thiserror::Error;

/// Unified error type for core domain, driver operations, and SQL utilities.
#[derive(Debug, Error)]
pub enum CoreError {
    #[error("connection failed: {0}")]
    ConnectionFailed(String),

    #[error("authentication failed: {0}")]
    AuthenticationFailed(String),

    #[error("query failed: {message}")]
    QueryFailed {
        message: String,
        code: Option<String>,
        sql_state: Option<String>,
    },

    #[error("operation cancelled")]
    Cancelled,

    #[error("read-only connection violation: {0}")]
    ReadOnlyViolation(String),

    #[error("unsupported operation: {0}")]
    UnsupportedOperation(String),

    #[error("invalid configuration: {0}")]
    InvalidConfig(String),

    #[error("SSH tunnel error: {0}")]
    TunnelError(String),

    #[error("SQL parse error: {0}")]
    SqlParseError(String),

    #[error("column buffer mismatch: {0}")]
    BufferMismatch(String),

    #[error("I/O error: {0}")]
    Io(String),

    #[error("{0}")]
    Other(String),
}

pub type CoreResult<T> = Result<T, CoreError>;
