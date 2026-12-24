//! What Oracle says about PL/SQL apart from an error: the compilation errors of a program
//! it created all the same, and the lines of `DBMS_OUTPUT`.

use oracle_rs::{BindParam, Connection, OracleType, Value as OracleValue};
use sqlr_core::{DriverError, ErrorKind};

use crate::browse;

/// Keeps `DBMS_OUTPUT` lines for the session, without a limit on their size.
pub(crate) const ENABLE_OUTPUT: &str = "BEGIN DBMS_OUTPUT.ENABLE(NULL); END;";

/// Reads lines until about 8000 characters: an OUT value holds 32767 bytes at most.
const READ_OUTPUT: &str = "\
DECLARE l VARCHAR2(32767); s INTEGER := 0; t VARCHAR2(32767); n INTEGER := 0; \
BEGIN LOOP DBMS_OUTPUT.GET_LINE(l, s); EXIT WHEN s <> 0; n := n + 1; \
t := t || SUBSTR(l, 1, 6000) || CHR(10); EXIT WHEN LENGTH(t) > 8000; \
END LOOP; :1 := t; :2 := n; END;";

/// The `DBMS_OUTPUT` lines written since the last call. What cannot be read is left out:
/// the statement that wrote it has done its work.
pub(crate) async fn output_lines(conn: &Connection) -> Vec<String> {
    let mut lines = Vec::new();
    loop {
        let out = [
            BindParam::output(OracleType::Varchar, 32767),
            BindParam::output(OracleType::Number, 22),
        ];
        let result = match conn.execute_plsql(READ_OUTPUT, &out).await {
            Ok(result) => result,
            Err(error) => {
                tracing::warn!(error = %error, "cannot read DBMS_OUTPUT");
                return lines;
            }
        };
        let Some(OracleValue::String(text)) = result.out_values.first() else {
            return lines;
        };
        let text = text.strip_suffix('\n').unwrap_or(text);
        lines.extend(text.split('\n').map(String::from));
    }
}

/// The program a `CREATE` names: where its text starts for the server (at `PROCEDURE`,
/// `PACKAGE`…), its type, schema and name as the catalog has them.
#[derive(Debug, PartialEq, Eq)]
struct Program {
    start: usize,
    kind: String,
    schema: Option<String>,
    name: String,
}

fn created_program(sql: &str) -> Option<Program> {
    let mut at = 0;
    let word = |at: &mut usize| -> Option<(usize, String, bool)> {
        loop {
            let rest = &sql[*at..];
            let skipped = rest.len() - rest.trim_start().len();
            *at += skipped;
            let rest = &sql[*at..];
            if let Some(comment) = rest.strip_prefix("--") {
                *at += 2 + comment.find('\n')?;
            } else if let Some(comment) = rest.strip_prefix("/*") {
                *at += 4 + comment.find("*/")?;
            } else {
                break;
            }
        }
        let start = *at;
        let rest = &sql[start..];
        if let Some(quoted) = rest.strip_prefix('"') {
            let end = quoted.find('"')?;
            *at += end + 2;
            return Some((start, quoted[..end].to_string(), true));
        }
        let end = rest
            .find(|c: char| !(c.is_alphanumeric() || "_$#".contains(c)))
            .unwrap_or(rest.len());
        *at += end;
        (end > 0).then(|| (start, rest[..end].to_uppercase(), false))
    };
    let (_, first, _) = word(&mut at)?;
    if first != "CREATE" {
        return None;
    }
    let (mut start, mut kind, _) = word(&mut at)?;
    while matches!(
        kind.as_str(),
        "OR" | "REPLACE" | "EDITIONABLE" | "NONEDITIONABLE"
    ) {
        (start, kind, _) = word(&mut at)?;
    }
    if !matches!(
        kind.as_str(),
        "PROCEDURE" | "FUNCTION" | "PACKAGE" | "TRIGGER" | "TYPE"
    ) {
        return None;
    }
    let (_, mut name, quoted) = word(&mut at)?;
    if name == "BODY" && !quoted && matches!(kind.as_str(), "PACKAGE" | "TYPE") {
        kind.push_str(" BODY");
        name = word(&mut at)?.1;
    }
    let mut schema = None;
    if sql[at..].trim_start().starts_with('.') {
        at += sql[at..].find('.')? + 1;
        schema = Some(std::mem::replace(&mut name, word(&mut at)?.1));
    }
    Some(Program {
        start,
        kind,
        schema,
        name,
    })
}

/// The error for a program that was created and does not compile, with the first reason.
pub(crate) async fn compile_error(conn: &Connection, sql: &str) -> DriverError {
    let Some(program) = created_program(sql) else {
        return DriverError::new(
            ErrorKind::Syntax,
            "The program does not compile: its errors are in USER_ERRORS",
        );
    };
    let mut message = format!(
        "The {} was created, but it does not compile",
        program.kind.to_lowercase()
    );
    let found = browse::query(
        conn,
        "SELECT line, position, text FROM all_errors \
         WHERE owner = NVL(:1, SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA')) \
         AND name = :2 AND type = :3 AND attribute = 'ERROR' ORDER BY sequence",
        // No schema is an empty string, which is NULL to Oracle.
        &[
            program.schema.as_deref().unwrap_or_default(),
            &program.name,
            &program.kind,
        ],
    )
    .await;
    let rows = found.map(|r| r.rows).unwrap_or_default();
    let mut place = None;
    if let Some(row) = rows.first() {
        let number = |at| browse::text(row, at).and_then(|n| n.parse::<usize>().ok());
        if let Some(reason) = browse::text(row, 2) {
            message.push_str(&format!(": {}", reason.trim()));
        }
        // The lines of a trigger count from its body, not from its text.
        if program.kind != "TRIGGER"
            && let (Some(line), Some(column)) = (number(0), number(1))
        {
            place = position(sql, program.start, line, column);
        }
    }
    let error = DriverError::new(ErrorKind::Syntax, message);
    match place {
        Some(place) => error.with_position(place),
        None => error,
    }
}

/// The char offset in `sql` of a 1-based line and column counted from the byte `start`.
fn position(sql: &str, start: usize, line: usize, column: usize) -> Option<usize> {
    let line_start = match line.checked_sub(1)? {
        0 => start,
        skip => {
            let (at, _) = sql[start..].match_indices('\n').nth(skip - 1)?;
            start + at + 1
        }
    };
    Some(sql[..line_start].chars().count() + column.checked_sub(1)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_program_a_statement_creates_is_named_as_the_catalog_has_it() {
        let program = |sql: &str| {
            created_program(sql).map(|p| (sql[p.start..].to_string(), p.kind, p.schema, p.name))
        };
        let (from, kind, schema, name) =
            program("-- note\ncreate or replace /* x */ procedure Add_Order is begin null; end;")
                .unwrap();
        assert!(from.starts_with("procedure Add"));
        assert_eq!(
            (kind.as_str(), schema, name.as_str()),
            ("PROCEDURE", None, "ADD_ORDER")
        );
        let (_, kind, schema, name) =
            program("CREATE EDITIONABLE PACKAGE BODY \"Shop\" . api AS END;").unwrap();
        assert_eq!(
            (kind.as_str(), schema.as_deref(), name.as_str()),
            ("PACKAGE BODY", Some("Shop"), "API")
        );
        assert_eq!(program("CREATE TABLE t(a NUMBER)"), None);
        assert_eq!(program("ALTER PROCEDURE p COMPILE"), None);
    }

    #[test]
    fn a_place_is_counted_from_the_program() {
        let sql = "CREATE\nPROCEDURE p IS\n  è;";
        let start = sql.find("PROCEDURE").unwrap();
        let at = |line, column| position(sql, start, line, column);
        assert_eq!(at(1, 1), Some(7));
        assert_eq!(at(2, 3), sql.chars().position(|c| c == 'è'));
        assert_eq!(at(0, 0), None);
        assert_eq!(at(9, 1), None);
    }
}
