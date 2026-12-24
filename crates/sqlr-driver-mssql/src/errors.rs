//! SQL Server failures mapped to the error kinds the engine and UI understand.

use sqlr_core::{DriverError, ErrorKind};
use tiberius::error::Error;

/// What an error of the server says.
struct ServerError<'a> {
    code: u32,
    message: &'a str,
    procedure: &'a str,
    line: u32,
}

impl<'a> ServerError<'a> {
    fn of(error: &'a Error) -> Option<Self> {
        let Error::Server(e) = error else { return None };
        Some(Self {
            code: e.code(),
            message: e.message(),
            procedure: e.procedure(),
            line: e.line(),
        })
    }
}

pub(crate) fn map_error(error: impl Into<Error>) -> DriverError {
    let error = error.into();
    if let Some(e) = ServerError::of(&error) {
        return server_error(&e);
    }
    match error {
        Error::Tls(message) => tls_error(&message),
        // I/O and protocol errors (a reset, a broken pipe, the end of the stream after
        // `KILL`) leave the client unusable: the session must reconnect.
        // The library says of a server that just went away how TLS should have ended.
        Error::Io { message, .. } if message.contains("close_notify") => {
            DriverError::new(ErrorKind::Connection, "The server closed the connection")
        }
        Error::Io { message, .. } => DriverError::new(ErrorKind::Connection, message),
        e @ Error::Protocol(_) => DriverError::new(ErrorKind::Connection, e.to_string()),
        e => DriverError::new(ErrorKind::Other, e.to_string()),
    }
}

/// Where the values of a row start in a message: they are shown, never logged.
const VALUES: [&str; 2] = ["The duplicate key value is ", "Truncated value: "];

/// A message of the server, with its number and place as SQL Server's own tools write them.
fn server_error(e: &ServerError<'_>) -> DriverError {
    let kind = match e.code {
        18456 | 18452 | 18470 => ErrorKind::Auth,
        229 | 230 | 262 | 300 => ErrorKind::Permission,
        1222 | 8645 => ErrorKind::Timeout,
        // The session is being killed, or the server shuts down: nothing runs on it again.
        596 | 6005 => ErrorKind::Connection,
        102 | 103 | 105 | 106 | 107 | 108 | 109 | 110 | 111 | 112 | 113 | 155 | 156 | 170 | 174
        | 319 | 1038 | 4104 | 8114 | 8156 => ErrorKind::Syntax,
        _ => ErrorKind::Other,
    };
    let (message, values) = VALUES
        .iter()
        .find_map(|start| e.message.find(start))
        .map_or((e.message, ""), |at| e.message.split_at(at));
    let place = match (e.procedure, e.line) {
        // A login has no lines.
        _ if matches!(e.code, 4060 | 18452 | 18456 | 18470) => String::new(),
        ("", 0) => String::new(),
        ("", line) => format!(", line {line}"),
        (procedure, line) => format!(", {procedure} line {line}"),
    };
    let error = DriverError::new(kind, format!("{} (Msg {}{place})", message.trim(), e.code));
    if values.is_empty() {
        error
    } else {
        error.with_detail(values.trim())
    }
}

/// The library explains a refused certificate to programmers, by the names of its functions.
fn tls_error(message: &str) -> DriverError {
    if message.contains("certificate") {
        return DriverError::new(
            ErrorKind::Connection,
            "The server's certificate is not trusted",
        )
        .with_hint(
            "SQL Server makes its own certificate when it has none. If you trust this server, \
             turn on \"Trust certificate\" in the TLS tab of the connection.",
        );
    }
    DriverError::new(
        ErrorKind::Connection,
        format!("The TLS connection failed: {message}"),
    )
}

/// `error` with the place in `sql` that its line and the name it quotes point to. `sql` is
/// the statement as given: the server counts the lines from its first word.
pub(crate) fn locate(error: Error, sql: &str) -> DriverError {
    match ServerError::of(&error) {
        Some(e) => locate_server(&e, sql),
        None => map_error(error),
    }
}

fn locate_server(e: &ServerError<'_>, sql: &str) -> DriverError {
    let error = server_error(e);
    if !e.procedure.is_empty() || e.line == 0 {
        return error;
    }
    let line = e.line as usize;
    let start = sql.len() - sql.trim_start().len();
    let Some(text) = sql[start..].split_inclusive('\n').nth(line - 1) else {
        return error;
    };
    let line_start = start
        + sql[start..]
            .split_inclusive('\n')
            .take(line - 1)
            .map(str::len)
            .sum::<usize>();
    let named = error.message.split('\'').nth(1).filter(|n| !n.is_empty());
    let within = named.and_then(|name| {
        // `Invalid object name 'dbo.nope'` can stand for `[dbo].[nope]`.
        let last = name.rsplit('.').next().unwrap_or(name);
        // For a missing object the line is the one its statement starts on.
        [text, &sql[line_start..]]
            .iter()
            .find_map(|part| find_word(part, name).or_else(|| find_word(part, last)))
    });
    let within = within.unwrap_or(text.len() - text.trim_start().len());
    error.with_position(sql[..line_start + within].chars().count())
}

/// Byte offset of `word` in `text`, whatever its case, where it is not part of a longer word.
fn find_word(text: &str, word: &str) -> Option<usize> {
    let (text, word) = (text.to_ascii_lowercase(), word.to_ascii_lowercase());
    let part = |c: char| c.is_alphanumeric() || matches!(c, '_' | '@' | '#' | '$');
    let bounded = |at: usize| {
        let end = at + word.len();
        let inside_before = word.starts_with(part) && text[..at].ends_with(part);
        let inside_after = word.ends_with(part) && text[end..].starts_with(part);
        !inside_before && !inside_after
    };
    text.match_indices(&word)
        .map(|(at, _)| at)
        .find(|at| bounded(*at))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server<'a>(code: u32, message: &'a str, procedure: &'a str, line: u32) -> ServerError<'a> {
        ServerError {
            code,
            message,
            procedure,
            line,
        }
    }

    #[test]
    fn server_codes_map_to_kinds() {
        let kind = |code| server_error(&server(code, "m", "", 1)).kind;
        assert_eq!(kind(102), ErrorKind::Syntax);
        assert_eq!(kind(18456), ErrorKind::Auth);
        assert_eq!(kind(229), ErrorKind::Permission);
        assert_eq!(kind(596), ErrorKind::Connection);
        assert_eq!(kind(50000), ErrorKind::Other);
    }

    #[test]
    fn a_server_message_reads_like_in_its_own_tools() {
        let text = |e: ServerError<'_>| server_error(&e).message;
        assert_eq!(
            text(server(208, "Invalid object name 'nope'.", "", 3)),
            "Invalid object name 'nope'. (Msg 208, line 3)"
        );
        assert_eq!(
            text(server(50000, "no stock", "sales.add_order", 5)),
            "no stock (Msg 50000, sales.add_order line 5)"
        );
        assert_eq!(
            text(server(18456, "Login failed for user 'sa'.", "", 1)),
            "Login failed for user 'sa'. (Msg 18456)"
        );
    }

    /// The message goes to the logs, the detail does not.
    #[test]
    fn the_values_of_a_row_are_a_detail() {
        let e = server_error(&server(
            2627,
            "Violation of UNIQUE KEY constraint 'uq'. The duplicate key value is (ada@example.com).",
            "",
            1,
        ));
        assert_eq!(
            e.message,
            "Violation of UNIQUE KEY constraint 'uq'. (Msg 2627, line 1)"
        );
        assert_eq!(
            e.detail.as_deref(),
            Some("The duplicate key value is (ada@example.com).")
        );
    }

    #[test]
    fn an_untrusted_certificate_says_what_to_do() {
        let e = map_error(Error::Tls(
            "the server's certificate was rejected: use `Config::trust_cert()`".into(),
        ));
        assert_eq!(e.kind, ErrorKind::Connection);
        assert_eq!(e.message, "The server's certificate is not trusted");
        assert!(e.hint.is_some_and(|h| h.contains("Trust certificate")));
    }

    #[test]
    fn an_error_points_to_the_name_on_its_line() {
        let at = |sql: &str, message: &str, line| {
            let position = locate_server(&server(208, message, "", line), sql).position;
            position.map(|p| sql.chars().skip(p).collect::<String>())
        };
        let sql = "\n  -- à note\nSELECT *\nFROM [dbo].[nope] n";
        assert_eq!(
            at(sql, "Invalid object name 'dbo.nope'.", 3).as_deref(),
            Some("nope] n")
        );
        assert_eq!(
            at("SELECT xs, x FROM t", "Invalid column name 'x'.", 1).as_deref(),
            Some("x FROM t")
        );
        assert_eq!(
            at("SELECT 1\n  FROM t WHERE", "Incorrect syntax.", 2).as_deref(),
            Some("FROM t WHERE")
        );
        assert_eq!(
            at("SELECT *\nFROM nope", "Invalid object name 'nope'.", 1).as_deref(),
            Some("nope")
        );
        assert_eq!(at("SELECT 1", "Incorrect syntax.", 9), None);
        // A line of a procedure is not a line of the statement.
        let inside = locate_server(&server(547, "refused", "dbo.p", 1), "EXEC dbo.p");
        assert_eq!(inside.position, None);
    }

    #[test]
    fn a_broken_client_is_a_lost_connection() {
        let io = |kind| Error::Io {
            kind,
            message: "gone".into(),
        };
        for error in [
            io(std::io::ErrorKind::BrokenPipe),
            io(std::io::ErrorKind::UnexpectedEof),
            io(std::io::ErrorKind::TimedOut),
            Error::Protocol("invalid token".into()),
        ] {
            assert_eq!(map_error(error).kind, ErrorKind::Connection);
        }
        let gone = map_error(Error::Io {
            kind: std::io::ErrorKind::UnexpectedEof,
            message: "peer closed connection without sending TLS close_notify: https://docs.rs"
                .into(),
        });
        assert_eq!(gone.kind, ErrorKind::Connection);
        assert_eq!(gone.message, "The server closed the connection");
        let refused = std::io::Error::from(std::io::ErrorKind::ConnectionRefused);
        assert_eq!(map_error(refused).message, "connection refused");
    }
}
