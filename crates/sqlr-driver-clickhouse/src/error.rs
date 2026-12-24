//! ClickHouse errors as a person reads them.
//!
//! The server writes `Code: 62. DB::Exception: <reason>. (SYNTAX_ERROR) (version …)`, and
//! the client adds what it was doing.

use clickhouse::error::Error;
use sqlr_core::{DriverError, ErrorKind};

pub(crate) fn map_error(error: &Error, password: &str) -> DriverError {
    let mapped = match error {
        Error::Network(source) => DriverError::new(ErrorKind::Connection, root_cause(&**source)),
        Error::TimedOut => {
            DriverError::new(ErrorKind::Timeout, "The server did not answer in time")
        }
        _ => server_error(&error.to_string()),
    };
    if password.is_empty() {
        return mapped;
    }
    let hide = |text: String| text.replace(password, "[redacted]");
    DriverError {
        message: hide(mapped.message),
        detail: mapped.detail.map(hide),
        ..mapped
    }
}

/// The innermost reason (`Connection refused`), without the layers that only pass it on.
fn root_cause(error: &(dyn std::error::Error + 'static)) -> String {
    let mut cause = error;
    while let Some(source) = cause.source() {
        cause = source;
    }
    cause.to_string()
}

fn server_error(text: &str) -> DriverError {
    let Some((_, rest)) = text.split_once("DB::Exception: ") else {
        return DriverError::new(ErrorKind::Other, text);
    };
    let rest = rest.split(" (version ").next().unwrap_or(rest).trim_end();
    // `<reason>. (NAME)`
    let (reason, name) = match rest.rsplit_once(" (") {
        Some((reason, name)) if name.ends_with(')') => (reason, &name[..name.len() - 1]),
        _ => (rest, ""),
    };
    let kind = match name {
        "AUTHENTICATION_FAILED" | "REQUIRED_PASSWORD" => ErrorKind::Auth,
        "QUERY_WAS_CANCELLED" => ErrorKind::Cancelled,
        "SYNTAX_ERROR" => ErrorKind::Syntax,
        "ACCESS_DENIED" | "READONLY" => ErrorKind::Permission,
        "UNKNOWN_DATABASE" => ErrorKind::Connection,
        _ => ErrorKind::Other,
    };
    let reason = reason.trim_end_matches('.');
    if let Some(rest) = reason.strip_prefix("Syntax error: failed at position ") {
        return syntax_error(rest);
    }
    let mut message = without_statement(reason);
    // `… `idd`. Maybe you meant: ['id']`
    let hint = message.find(". Maybe you meant").map(|at| {
        let hint = message[at + 2..].to_string();
        message.truncate(at);
        hint
    });
    // `boom: while executing 'FUNCTION …'`
    let detail = [": while executing ", ": While executing "]
        .iter()
        .filter_map(|s| message.find(s))
        .min()
        .map(|at| {
            let detail = message[at + 2..].to_string();
            message.truncate(at);
            detail
        });
    let mut error = DriverError::new(kind, message);
    error.hint = hint;
    error.detail = detail;
    error
}

/// `27 (id) (line 2, col 18): id=1. Expected one of: FINAL, SAMPLE, …`
fn syntax_error(text: &str) -> DriverError {
    let word = text.split_once('(').and_then(|(_, rest)| {
        // The word itself can be a parenthesis.
        let end = rest.find(") (line ").or_else(|| rest.find("): "))?;
        Some(&rest[..end])
    });
    let message = match word {
        Some("end of query") => "Syntax error at the end of the query".to_string(),
        Some(word) => format!("Syntax error near `{word}`"),
        None => "Syntax error".to_string(),
    };
    let error = DriverError::new(ErrorKind::Syntax, message);
    match text.find("Expected one of: ") {
        Some(at) => error.with_detail(&text[at..]),
        None => error,
    }
}

/// `reason` without ` in scope SELECT …`, which repeats the whole statement.
fn without_statement(reason: &str) -> String {
    let scope = [" in scope ", ": In scope ", ". In scope "];
    let Some(from) = scope.iter().filter_map(|s| reason.find(s)).min() else {
        return reason.to_string();
    };
    let rest = &reason[from..];
    let to = rest.find(". Maybe you meant").unwrap_or(rest.len());
    format!("{}{}", &reason[..from], &rest[to..])
}

/// Adds the place of an error to it, as a char offset into the user's text. The server
/// counts the bytes of `sent`, which starts `skipped` characters into that text; a name the
/// server does not know is looked up.
pub(crate) fn locate(error: DriverError, text: &str, skipped: usize, sent: &str) -> DriverError {
    let position = text
        .split_once("failed at position ")
        .and_then(|(_, rest)| rest.split(' ').next()?.parse::<usize>().ok())
        .and_then(|n| n.checked_sub(1));
    let name = || {
        let (_, rest) = text.split_once(" identifier ")?;
        let quote = rest.chars().next().filter(|c| matches!(c, '`' | '\''))?;
        let name = rest[1..].split(quote).next()?;
        word_at(sent, name)
    };
    let Some(before) = position.or_else(name).and_then(|at| sent.get(..at)) else {
        return error;
    };
    error.with_position(skipped + before.chars().count())
}

/// Where `name` stands in `sql` as a whole word.
fn word_at(sql: &str, name: &str) -> Option<usize> {
    let part_of_word = |c: char| c.is_alphanumeric() || c == '_';
    sql.match_indices(name).map(|(at, _)| at).find(|at| {
        !name.is_empty()
            && !sql[..*at].ends_with(part_of_word)
            && !sql[at + name.len()..].starts_with(part_of_word)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_error_is_told_without_its_wrapping() {
        let error = server_error(
            "bad response: Code: 47. DB::Exception: Unknown expression identifier `idd` in \
             scope SELECT idd FROM orders. Maybe you meant: ['id']. (UNKNOWN_IDENTIFIER) \
             (version 25.8.33.6 (official build))",
        );
        assert_eq!(error.message, "Unknown expression identifier `idd`");
        assert_eq!(error.hint.as_deref(), Some("Maybe you meant: ['id']"));
        let error = server_error(
            "Code: 62. DB::Exception: Syntax error: failed at position 9 ()) (line 1, col 9): \
             ) x. Expected one of: token, Comma. (SYNTAX_ERROR) (version 25.8)",
        );
        assert_eq!(error.message, "Syntax error near `)`");
        assert_eq!(
            error.detail.as_deref(),
            Some("Expected one of: token, Comma")
        );
        // Where the server's plan was is a detail.
        let error = server_error(
            "Code: 395. DB::Exception: boom: while executing 'FUNCTION throwIf(a :: 0) -> b \
             UInt8 : 3'. (FUNCTION_THROW_IF_VALUE_IS_NON_ZERO) (version 25.8)",
        );
        assert_eq!(error.message, "boom");
        assert_eq!(
            error.detail.as_deref(),
            Some("while executing 'FUNCTION throwIf(a :: 0) -> b UInt8 : 3'")
        );
        assert_eq!(server_error("something else").message, "something else");
    }

    #[test]
    fn a_name_is_found_as_a_whole_word() {
        assert_eq!(word_at("SELECT id, idd FROM t", "idd"), Some(11));
        assert_eq!(word_at("SELECT idd1", "idd"), None);
        assert_eq!(word_at("SELECT 1", ""), None);
    }
}
