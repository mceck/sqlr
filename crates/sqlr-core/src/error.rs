//! Driver error type shared across crates.

/// The category of a driver error.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ErrorKind {
    /// The server could not be reached or the connection dropped.
    Connection,
    /// Authentication or login failed.
    Auth,
    /// The statement could not be parsed.
    Syntax,
    /// The operation took too long.
    Timeout,
    /// The user or the app cancelled the operation.
    Cancelled,
    /// The server or the session refused the operation (privileges, read-only).
    Permission,
    /// The driver or database does not support the operation.
    Unsupported,
    /// The sidecar protocol or wire protocol was violated.
    Protocol,
    /// Any other failure.
    Other,
}

/// An error reported by a driver, with the category and where it happened.
#[derive(Clone, Debug, PartialEq, thiserror::Error, serde::Serialize, serde::Deserialize)]
#[error("{message}")]
pub struct DriverError {
    /// The category of the failure.
    pub kind: ErrorKind,
    /// The message from the server or driver.
    pub message: String,
    /// 0-based char offset into the query.
    pub position: Option<usize>,
    /// A suggestion to fix the failure, when the driver has one.
    pub hint: Option<String>,
    /// What the server adds to the message, such as the key a constraint refused. It can
    /// quote values of the data: it is shown, never logged or kept in the history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl DriverError {
    /// Creates an error of `kind` with `message`, no position and no hint.
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            position: None,
            hint: None,
            detail: None,
        }
    }

    /// The server went away in the middle of the work. Libraries word this in their own
    /// terms, some with a link to their documentation.
    pub fn server_closed() -> Self {
        Self::new(ErrorKind::Connection, "The server closed the connection")
    }

    /// The system gave none of the certificates it trusts, as macOS does at times when it is
    /// busy: nothing is wrong with the server, nor with the secrets.
    pub fn no_system_certificates() -> Self {
        Self::new(
            ErrorKind::Connection,
            "The system did not provide the certificates it trusts. Try again, or set the CA \
             certificate of the server in the TLS tab",
        )
    }

    /// Whether an I/O error means that the other side closed the connection.
    pub fn is_server_closed(kind: std::io::ErrorKind) -> bool {
        use std::io::ErrorKind as Io;
        matches!(
            kind,
            Io::UnexpectedEof
                | Io::ConnectionReset
                | Io::ConnectionAborted
                | Io::BrokenPipe
                | Io::NotConnected
        )
    }

    /// Sets the position of the error in the query.
    pub fn with_position(mut self, pos: usize) -> Self {
        self.position = Some(pos);
        self
    }

    /// Sets the hint of the error.
    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    /// The message, with the hint on a line of its own when there is one.
    pub fn message_and_hint(&self) -> String {
        match &self.hint {
            Some(hint) => format!("{}\n{hint}", self.message),
            None => self.message.clone(),
        }
    }

    /// Sets the detail the server gave.
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }
}
