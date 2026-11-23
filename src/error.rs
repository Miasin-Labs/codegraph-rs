//! CodeGraph Error Types
//!
//! A single `CodeGraphError` enum, and the stderr log lines.

/// Convenient result alias used across the crate.
pub type Result<T, E = CodeGraphError> = std::result::Result<T, E>;

/// All CodeGraph-specific errors.
#[derive(Debug, thiserror::Error)]
pub enum CodeGraphError {
    /// Error with database operations
    #[error("{message} (operation: {operation})")]
    Database { message: String, operation: String },

    /// Underlying I/O error
    #[error(transparent)]
    Io(#[from] std::io::Error),

    /// Underlying SQLite error
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),

    /// Underlying JSON error
    #[error(transparent)]
    Json(#[from] serde_json::Error),

    /// Generic error with message (catch-all)
    #[error("{0}")]
    Other(String),
}

impl CodeGraphError {
    pub fn database(message: impl Into<String>, operation: impl Into<String>) -> Self {
        CodeGraphError::Database {
            message: message.into(),
            operation: operation.into(),
        }
    }

    pub fn other(message: impl Into<String>) -> Self {
        CodeGraphError::Other(message.into())
    }
}

impl From<String> for CodeGraphError {
    fn from(s: String) -> Self {
        CodeGraphError::Other(s)
    }
}

impl From<&str> for CodeGraphError {
    fn from(s: &str) -> Self {
        CodeGraphError::Other(s.to_string())
    }
}

// =============================================================================
// Logging
// =============================================================================

/// `message` and its JSON `context` on stderr.
fn log(message: &str, context: Option<&serde_json::Value>) {
    match context {
        Some(c) => eprintln!("[CodeGraph] {message} {c}"),
        None => eprintln!("[CodeGraph] {message}"),
    }
}

/// Log a debug message (only with `CODEGRAPH_DEBUG` set).
pub fn log_debug(message: &str, context: Option<&serde_json::Value>) {
    if std::env::var_os("CODEGRAPH_DEBUG").is_some() {
        log(message, context);
    }
}

/// Log a warning message.
pub fn log_warn(message: &str, context: Option<&serde_json::Value>) {
    log(message, context);
}

/// Log an error message.
pub fn log_error(message: &str, context: Option<&serde_json::Value>) {
    log(message, context);
}
