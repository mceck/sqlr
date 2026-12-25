//! Mapping from `mysql_async` errors to the shared `DriverError`.

use mysql_async::{DriverError as MyDriverError, Error, IoError};
use sqlr_core::{DriverError, ErrorKind, LexState, TokenKind};

use crate::syntax::mysql_syntax;

/// Message for a server that refuses TLS when the connection requires it.
pub(crate) const NO_TLS: &str = "The server does not support TLS, but the SSL mode requires it. Set the SSL mode to \
     Preferred or Disabled, or enable TLS on the server.";

pub(crate) fn map_error(e: Error) -> DriverError {
    match e {
        Error::Server(s) => DriverError::new(kind_for_server(s.code, &s.state), s.message),
        Error::Driver(MyDriverError::NoClientSslFlagFromServer) => {
            DriverError::new(ErrorKind::Connection, NO_TLS)
        }
        Error::Driver(MyDriverError::UnknownAuthPlugin { name }) => DriverError::new(
            ErrorKind::Auth,
            format!(
                "The server asks for the login method {name}, which sqlr does not have. \
                 It also does so for a user that does not exist: check the user name."
            ),
        ),
        Error::Driver(MyDriverError::ConnectionClosed) => DriverError::server_closed(),
        Error::Io(IoError::Io(io)) if DriverError::is_server_closed(io.kind()) => {
            DriverError::server_closed()
        }
        Error::Io(IoError::Tls(tls)) => {
            DriverError::new(ErrorKind::Connection, format!("TLS error: {}", chain(&tls)))
        }
        Error::Io(io) => DriverError::new(ErrorKind::Connection, chain(&io)),
        Error::Driver(d) => DriverError::new(ErrorKind::Protocol, d.to_string()),
        other => DriverError::new(ErrorKind::Other, chain(&other)),
    }
}

/// [`map_error`] for a statement: the server names the place of an error only in its
/// message, which is turned into a position in `sql`.
pub(crate) fn statement_error(e: Error, sql: &str) -> DriverError {
    let code = match &e {
        Error::Server(s) => s.code,
        _ => 0,
    };
    let error = map_error(e);
    let at = match code {
        1064 => syntax_error_at(&error.message, sql),
        1054 | 1146 | 1305 | 1109 | 1049 => name_at(&error.message, sql),
        _ => None,
    };
    match at {
        Some(at) => error.with_position(sql[..at].chars().count()),
        None => error,
    }
}

/// The byte offset of `… near 'TEXT' at line N` in `sql`. TEXT is the statement from the
/// error on, cut by the server; it is empty when the statement ends too early.
fn syntax_error_at(message: &str, sql: &str) -> Option<usize> {
    let (rest, line) = message.rsplit_once("' at line ")?;
    let (_, near) = rest.split_once(" near '")?;
    let line: usize = line.trim().parse().ok()?;
    let end = sql.trim_end().len();
    if near.is_empty() {
        return Some(end);
    }
    let from = match line.checked_sub(2) {
        Some(n) => sql.match_indices('\n').nth(n)?.0 + 1,
        None => 0,
    };
    let at = from + sql[from..].find(near)?;
    // A short text can come twice on the line: the one that runs to the end is meant.
    match sql[..end].strip_suffix(near) {
        Some(before) if before.len() >= from => Some(before.len()),
        _ => Some(at),
    }
}

/// The byte offset of the name that `message` quotes first, when `sql` has it only once.
fn name_at(message: &str, sql: &str) -> Option<usize> {
    let quoted = message.split('\'').nth(1)?;
    let name = quoted.rsplit('.').next().filter(|n| !n.is_empty())?;
    let mut tokens = Vec::new();
    mysql_syntax().lex(sql, LexState::Normal, &mut tokens);
    let mut found = tokens
        .iter()
        .filter(|t| !matches!(t.kind, TokenKind::Comment | TokenKind::String))
        .filter(|t| {
            sql[t.start..t.end]
                .trim_matches('`')
                .eq_ignore_ascii_case(name)
        });
    let at = found.next()?.start;
    found.next().is_none().then_some(at)
}

/// `e` and its sources, joined by `: `.
fn chain(e: &dyn std::error::Error) -> String {
    let mut message = e.to_string();
    let mut source = e.source();
    while let Some(s) = source {
        let text = s.to_string();
        if !message.contains(&text) {
            message.push_str(": ");
            message.push_str(&text);
        }
        source = s.source();
    }
    message
}

/// Server error codes and SQLSTATEs to kinds. 1317 is "query execution was interrupted"
/// (`KILL QUERY`); 1053, 1927 (MariaDB's killed connection) and 4031 (MySQL's idle
/// disconnect) end the session like a lost connection.
fn kind_for_server(code: u16, state: &str) -> ErrorKind {
    match code {
        1045 | 1698 => ErrorKind::Auth,
        1044 | 1142 | 1143 | 1227 | 1370 => ErrorKind::Permission,
        1317 => ErrorKind::Cancelled,
        3024 | 1969 => ErrorKind::Timeout,
        1053 | 1927 | 4031 => ErrorKind::Connection,
        1064 | 1146 | 1054 | 1049 | 1305 | 1109 => ErrorKind::Syntax,
        _ if state.starts_with("28") => ErrorKind::Auth,
        _ if state.starts_with("08") => ErrorKind::Connection,
        _ if state.starts_with("42") => ErrorKind::Syntax,
        _ => ErrorKind::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mysql_async::ServerError;

    fn server(code: u16, state: &str) -> ErrorKind {
        map_error(Error::Server(ServerError {
            code,
            message: "m".into(),
            state: state.into(),
        }))
        .kind
    }

    #[test]
    fn a_statement_error_has_a_position() {
        let at = |code: u16, message: &str, sql: &str| {
            let error = Error::Server(ServerError {
                code,
                message: message.into(),
                state: "42000".into(),
            });
            let position = statement_error(error, sql).position;
            position.map(|p| sql.chars().skip(p).collect::<String>())
        };
        let near = |text: &str, line: u32| {
            format!(
                "You have an error in your SQL syntax; check the manual that corresponds to \
                 your MySQL server version for the right syntax to use near '{text}' at line {line}"
            )
        };
        let found = |s: &str| Some(s.to_string());
        let sql = "select 'è',\n  a frm t\nwhere a = 1";
        assert_eq!(
            at(1064, &near("t\nwhere a = 1", 2), sql),
            found("t\nwhere a = 1")
        );
        // The rest of a long statement is cut.
        assert_eq!(
            at(1064, &near("frm t", 2), sql),
            found("frm t\nwhere a = 1")
        );
        assert_eq!(at(1064, &near("", 1), "select 1 +\n"), found("\n"));
        assert_eq!(at(1064, &near(")", 1), "select (1) + )"), found(")"));
        assert_eq!(at(1064, &near("gone", 9), sql), None);
        assert_eq!(at(1064, "a message of another kind", sql), None);

        let sql = "select `Nope`, 'nope' from t";
        let unknown = "Unknown column 'nope' in 'field list'";
        assert_eq!(at(1054, unknown, sql), found("`Nope`, 'nope' from t"));
        assert_eq!(at(1054, unknown, "select nope from t where nope = 1"), None);
        let missing = "Table 'uxmy.gone' doesn't exist";
        assert_eq!(at(1146, missing, "select * from gone"), found("gone"));
        assert_eq!(at(1062, "Duplicate entry 't' for key 'x'", sql), None);
    }

    #[test]
    fn server_errors_by_code_and_state() {
        assert_eq!(server(1045, "28000"), ErrorKind::Auth);
        assert_eq!(server(1142, "42000"), ErrorKind::Permission);
        assert_eq!(server(1064, "42000"), ErrorKind::Syntax);
        assert_eq!(server(1146, "42S02"), ErrorKind::Syntax);
        assert_eq!(server(1317, "70100"), ErrorKind::Cancelled);
        assert_eq!(server(3024, "HY000"), ErrorKind::Timeout);
        for code in [1053, 1927, 4031] {
            assert_eq!(server(code, "HY000"), ErrorKind::Connection, "{code}");
        }
        assert_eq!(server(1062, "23000"), ErrorKind::Other);
    }

    #[test]
    fn a_server_that_goes_away_is_said_plainly() {
        use std::io::{Error as Io, ErrorKind as Kind};
        let eof = "peer closed connection without sending TLS close_notify: https://docs.rs";
        for e in [
            Error::Io(IoError::Io(Io::new(Kind::UnexpectedEof, eof))),
            Error::Io(IoError::Io(Io::from(Kind::ConnectionReset))),
            Error::Driver(MyDriverError::ConnectionClosed),
        ] {
            assert_eq!(map_error(e), DriverError::server_closed());
        }
        // The words of a refused connection are read by the engine.
        let refused = map_error(Error::Io(IoError::Io(Io::new(
            Kind::ConnectionRefused,
            "Connection refused (os error 61)",
        ))));
        assert!(
            refused.message.contains("Connection refused"),
            "{refused:?}"
        );
    }

    /// MySQL gives a user that does not exist one of its login methods, not to tell.
    #[test]
    fn a_login_method_sqlr_does_not_know_points_at_the_user_name() {
        let e = map_error(Error::Driver(MyDriverError::UnknownAuthPlugin {
            name: "sha256_password".into(),
        }));
        assert_eq!(e.kind, ErrorKind::Auth);
        assert_eq!(
            e.message,
            "The server asks for the login method sha256_password, which sqlr does not have. \
             It also does so for a user that does not exist: check the user name."
        );
    }

    #[test]
    fn missing_tls_is_a_clear_connection_error() {
        let e = map_error(Error::Driver(MyDriverError::NoClientSslFlagFromServer));
        assert_eq!(e.kind, ErrorKind::Connection);
        assert!(e.message.contains("does not support TLS"), "{}", e.message);
    }
}
