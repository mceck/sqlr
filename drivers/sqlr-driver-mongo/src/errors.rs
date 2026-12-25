//! Mapping from `mongodb` errors and server error codes to the shared `DriverError`.

use mongodb::error::{Error, ErrorKind as MongoKind, WriteFailure};
use sqlr_core::{DriverError, ErrorKind};

/// The kind for a server error code (`src/mongo/base/error_codes.yml`).
pub(crate) fn kind_for_code(code: i32) -> ErrorKind {
    match code {
        18 => ErrorKind::Auth,
        13 | 31 => ErrorKind::Permission,
        // Interrupted (killOp), cursor killed.
        11601 | 237 => ErrorKind::Cancelled,
        50 | 202 | 262 => ErrorKind::Timeout,
        6 | 7 | 89 | 91 | 189 | 11600 | 11602 => ErrorKind::Connection,
        2 | 9 | 14 | 59 | 168 | 40324 | 40323 | 17276 | 15983 => ErrorKind::Syntax,
        _ => ErrorKind::Other,
    }
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "used as a `map_err` function pointer, which receives the error by value"
)]
pub(crate) fn map_error(e: Error) -> DriverError {
    match &*e.kind {
        MongoKind::Authentication { message, .. } => {
            DriverError::new(ErrorKind::Auth, auth_message(message))
        }
        MongoKind::Command(c) => {
            let kind = kind_for_code(c.code);
            let message = if kind == ErrorKind::Cancelled {
                format!("The operation was cancelled ({})", c.message)
            } else {
                c.message.clone()
            };
            DriverError::new(kind, message)
        }
        MongoKind::Write(WriteFailure::WriteError(w)) => {
            DriverError::new(kind_for_code(w.code), w.message.clone())
        }
        MongoKind::Write(WriteFailure::WriteConcernError(w)) => DriverError::new(
            ErrorKind::Other,
            format!("write concern error: {}", w.message),
        ),
        MongoKind::ServerSelection { message, .. } => DriverError::new(
            ErrorKind::Connection,
            format!(
                "Could not reach the MongoDB server: {}",
                selection_message(message)
            ),
        ),
        MongoKind::Io(io) => DriverError::new(ErrorKind::Connection, io.to_string()),
        MongoKind::DnsResolve { message, .. } | MongoKind::InvalidTlsConfig { message, .. } => {
            DriverError::new(ErrorKind::Connection, message.clone())
        }
        MongoKind::ConnectionPoolCleared { message, .. } => {
            DriverError::new(ErrorKind::Connection, message.clone())
        }
        MongoKind::InvalidArgument { message, .. } => {
            DriverError::new(ErrorKind::Syntax, message.clone())
        }
        MongoKind::InvalidResponse { message, .. } => {
            DriverError::new(ErrorKind::Protocol, message.clone())
        }
        MongoKind::BsonDeserialization(_)
        | MongoKind::BsonSerialization(_)
        | MongoKind::Bson(_) => DriverError::new(ErrorKind::Protocol, e.to_string()),
        _ => DriverError::new(ErrorKind::Other, e.to_string()),
    }
}

/// Why no server answered, out of the client's dump of all it knows about them.
fn selection_message(message: &str) -> &str {
    let reason = message
        .split_once("Error: Kind: ")
        .and_then(|(_, error)| error.split_once(", labels: "))
        .map(|(reason, _)| reason.trim_start_matches("I/O error: "));
    reason.unwrap_or(message)
}

/// The server only says that the login failed: which fields to look at is ours to say.
fn auth_message(message: &str) -> String {
    if message.contains("Authentication failed") {
        "Authentication failed: check the user, the password and the authentication database".into()
    } else {
        let reason = message.trim_start_matches("SCRAM failure: ");
        format!("Authentication failed: {reason}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_login_names_the_fields_to_check() {
        assert_eq!(
            auth_message("SCRAM failure: Authentication failed."),
            "Authentication failed: check the user, the password and the authentication database"
        );
        assert_eq!(
            auth_message("SCRAM failure: no password supplied"),
            "Authentication failed: no password supplied"
        );
    }

    #[test]
    fn an_unreachable_server_is_told_by_its_reason() {
        let dump = "Server selection timeout: No available servers. Topology: { Type: Single, \
                    Servers: [ { Address: 127.0.0.1:1, Type: Unknown, Error: Kind: I/O error: \
                    Connection refused (os error 61), labels: {\"RetryableError\"}, source: None, \
                    server response: None } ] }";
        assert_eq!(selection_message(dump), "Connection refused (os error 61)");
        let short = "Server selection timeout: No available servers.";
        assert_eq!(selection_message(short), short);
    }

    #[test]
    fn codes_map_to_kinds() {
        assert_eq!(kind_for_code(18), ErrorKind::Auth);
        assert_eq!(kind_for_code(13), ErrorKind::Permission);
        assert_eq!(kind_for_code(11601), ErrorKind::Cancelled);
        assert_eq!(kind_for_code(50), ErrorKind::Timeout);
        assert_eq!(kind_for_code(59), ErrorKind::Syntax);
        assert_eq!(kind_for_code(11000), ErrorKind::Other);
    }
}
