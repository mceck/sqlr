//! What a script needs beyond `;`: the `DELIMITER` command of the MySQL client, and the
//! `BEGIN … END` body of a routine, whose own `;` do not end the statement.

use std::ops::Range;

use crate::syntax::{LexState, SqlSyntax, Token, TokenKind};

/// The delimiter that a `DELIMITER x` line sets, or `None` for any other line. No SQL
/// statement starts with that word.
pub fn delimiter_command(line: &str) -> Option<&str> {
    let line = line.trim();
    let (word, rest) = line.split_at_checked("DELIMITER".len())?;
    if !word.eq_ignore_ascii_case("DELIMITER") || !rest.starts_with(char::is_whitespace) {
        return None;
    }
    rest.split_whitespace().next()
}

/// Whether `line` starts the definition of a routine, trigger or event.
pub fn starts_routine(line: &str) -> bool {
    let mut words = line
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty());
    words.next().is_some_and(is_definition) && words.any(is_routine)
}

/// The most chars [`statement_line`] returns; every list cuts it further to its width.
const STATEMENT_LINE_CHARS: usize = 500;

/// The line that names a statement in a list: its start on one line, without comments. A
/// text of comments alone is named by its first line.
pub fn statement_line(sql: &str) -> String {
    let mut line = OneLine::default();
    let mut from = 0;
    SqlSyntax::ansi().lex_with(sql, LexState::Normal, &mut |token| {
        if token.kind == TokenKind::Comment {
            line.push(&sql[from..token.start]);
            line.gap = true;
            from = token.end;
        } else {
            line.push(&sql[from..token.end]);
            from = token.end;
        }
        line.chars < STATEMENT_LINE_CHARS
    });
    line.push(&sql[from..]);
    if line.text.is_empty() {
        line.push(sql.trim_start().lines().next().unwrap_or_default());
    }
    line.text
}

/// Text with every run of whitespace as one space, up to [`STATEMENT_LINE_CHARS`].
#[derive(Default)]
struct OneLine {
    text: String,
    chars: usize,
    gap: bool,
}

impl OneLine {
    fn push(&mut self, text: &str) {
        for c in text.chars() {
            if self.chars >= STATEMENT_LINE_CHARS {
                return;
            }
            if c.is_whitespace() {
                self.gap = true;
                continue;
            }
            if std::mem::take(&mut self.gap) && !self.text.is_empty() {
                self.text.push(' ');
                self.chars += 1;
            }
            self.text.push(c);
            self.chars += 1;
        }
    }
}

fn is_definition(word: &str) -> bool {
    ["CREATE", "ALTER"]
        .iter()
        .any(|w| word.eq_ignore_ascii_case(w))
}

fn is_routine(word: &str) -> bool {
    ["PROCEDURE", "FUNCTION", "TRIGGER", "EVENT"]
        .iter()
        .any(|w| word.eq_ignore_ascii_case(w))
}

/// Follows the tokens of one statement and tells whether a routine's body is open.
#[derive(Default)]
pub(crate) struct Body {
    /// The statement's first word is `CREATE` or `ALTER`; `None` before it.
    definition: Option<bool>,
    routine: bool,
    open: u32,
    /// A `BEGIN` or an `END` whose meaning depends on the word after it.
    pending: Option<Edge>,
}

enum Edge {
    Begin,
    End,
}

impl Body {
    /// Takes the next token and returns whether it lies inside the body.
    pub(crate) fn inside(&mut self, text: &str, token: &Token) -> bool {
        use TokenKind::{Comment, Function, Ident, Keyword};
        if token.kind == Comment {
            return self.open > 0;
        }
        let word = match token.kind {
            Keyword | Ident | Function => &text[token.start..token.end],
            _ => "",
        };
        let is = |list: &[&str]| list.iter().any(|w| word.eq_ignore_ascii_case(w));
        match self.pending.take() {
            Some(Edge::Begin) if !is(&["TRAN", "TRANSACTION", "DISTRIBUTED"]) => self.open += 1,
            // `END IF` and the like close what was not counted.
            Some(Edge::End) if is(&["IF", "LOOP", "WHILE", "REPEAT", "FOR"]) => return true,
            Some(Edge::End) => {
                self.open = self.open.saturating_sub(1);
                if is(&["CASE"]) {
                    return self.open > 0;
                }
            }
            _ => {}
        }
        if self.definition.is_none() {
            self.definition = Some(is_definition(word));
        }
        self.routine |= self.definition == Some(true) && is_routine(word);
        if self.routine {
            if is(&["BEGIN"]) {
                self.pending = Some(Edge::Begin);
            } else if self.open > 0 && is(&["CASE"]) {
                self.open += 1;
            } else if self.open > 0 && is(&["END"]) {
                self.pending = Some(Edge::End);
            }
        }
        self.open > 0
    }
}

impl SqlSyntax {
    /// [`SqlSyntax::split`] for a text with `DELIMITER` lines; `None` when it has none.
    pub(crate) fn split_delimited(&self, text: &str, start: LexState) -> Option<Vec<Range<usize>>> {
        // Each part: its delimiter and its range, without the `DELIMITER` lines.
        let mut parts: Vec<(&str, Range<usize>)> = Vec::new();
        let (mut delimiter, mut from, mut at) = (";", 0, 0);
        for line in text.split_inclusive('\n') {
            if let Some(next) = delimiter_command(line) {
                parts.push((delimiter, from..at));
                (delimiter, from) = (next, at + line.len());
            }
            at += line.len();
        }
        if parts.is_empty() {
            return None;
        }
        parts.push((delimiter, from..text.len()));
        let mut ranges = Vec::new();
        let mut state = start;
        for (delimiter, part) in parts {
            let found = match delimiter {
                ";" => self.split(&text[part.clone()], state),
                _ => self.split_at(&text[part.clone()], state, delimiter),
            };
            ranges.extend(
                found
                    .into_iter()
                    .map(|r| part.start + r.start..part.start + r.end),
            );
            state = LexState::Normal;
        }
        Some(ranges)
    }

    /// The statements of `text` that end at `delimiter` outside strings, comments and quoted
    /// names. A `;` or a blank line does not end them.
    fn split_at(&self, text: &str, start: LexState, delimiter: &str) -> Vec<Range<usize>> {
        let mut tokens = Vec::new();
        self.lex(text, start, &mut tokens);
        let mut ranges = Vec::new();
        // The current statement: its start, its end and whether it is more than comments.
        let mut current: Option<(usize, usize, bool)> = None;
        // A delimiter may be a part of a token (`END$$`) or several of them.
        let mut at = 0;
        for token in &tokens {
            use TokenKind::{Comment, QuotedIdent, String};
            let mut from = token.start.max(at);
            let opaque = matches!(token.kind, Comment | QuotedIdent | String);
            while from < token.end {
                let end = if opaque {
                    None
                } else {
                    text[from..]
                        .find(delimiter)
                        .map(|p| from + p)
                        .filter(|p| *p < token.end)
                };
                let piece = from..end.unwrap_or(token.end);
                if !piece.is_empty() {
                    let (s, _, code) = current.unwrap_or((piece.start, piece.end, false));
                    current = Some((s, piece.end, code || token.kind != Comment));
                }
                let Some(end) = end else { break };
                if let Some((s, e, true)) = current.take() {
                    ranges.push(s..e);
                }
                at = end + delimiter.len();
                from = at;
            }
        }
        if let Some((s, e, true)) = current {
            ranges.push(s..e);
        }
        ranges
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(text: &str) -> Vec<&str> {
        SqlSyntax::ansi()
            .split(text, LexState::Normal)
            .into_iter()
            .map(|r| &text[r])
            .collect()
    }

    #[test]
    fn a_delimiter_line_changes_what_ends_a_statement() {
        let text = "SELECT 1;\n\
                    DELIMITER //\n\
                    CREATE PROCEDURE p()\nBEGIN\n  SELECT '//';\n\n  SELECT 2;\nEND//\n\
                    -- only a comment\n//\n\
                    SELECT 3 //\n\
                    delimiter ;\n\
                    CALL p();\nSELECT 4";
        assert_eq!(
            split(text),
            [
                "SELECT 1",
                "CREATE PROCEDURE p()\nBEGIN\n  SELECT '//';\n\n  SELECT 2;\nEND",
                "SELECT 3",
                "CALL p()",
                "SELECT 4"
            ]
        );
        assert_eq!(
            split("DELIMITER $$\nCREATE FUNCTION f() RETURN 1; END$$\nSELECT 2$$"),
            ["CREATE FUNCTION f() RETURN 1; END", "SELECT 2"]
        );
        assert_eq!(split("DELIMITER ;;\nSELECT 1;\n;;"), ["SELECT 1;"]);
        assert_eq!(split("SELECT delimiter FROM t; SELECT 2").len(), 2);
    }

    #[test]
    fn the_body_of_a_routine_is_one_statement() {
        let body = "CREATE TRIGGER t BEFORE INSERT ON o FOR EACH ROW\nBEGIN\n  \
                    IF NEW.a IS NULL THEN SET NEW.a = 0; END IF;\n\n  \
                    CASE NEW.b WHEN 1 THEN SET NEW.c = 2; ELSE BEGIN END; END CASE;\n  \
                    SET NEW.d = CASE WHEN 1 THEN 2 END;\n  \
                    WHILE 0 DO SET @x = 1; END WHILE;\nEND";
        assert_eq!(split(&format!("{body};\nSELECT 1;")), [body, "SELECT 1"]);
        assert_eq!(split(&format!("{body}\n\nSELECT 1")), [body, "SELECT 1"]);
        let tsql = "CREATE PROCEDURE p AS BEGIN BEGIN TRANSACTION; COMMIT; \
                    BEGIN TRY SELECT 1; END TRY BEGIN CATCH SELECT 2; END CATCH; END";
        assert_eq!(split(&format!("{tsql}; SELECT 1")), [tsql, "SELECT 1"]);
    }

    #[test]
    fn a_begin_outside_a_routine_starts_a_transaction() {
        assert_eq!(
            split("BEGIN; UPDATE t SET a = 1; COMMIT"),
            ["BEGIN", "UPDATE t SET a = 1", "COMMIT"]
        );
        assert_eq!(split("CREATE TABLE t (a int); BEGIN; SELECT 1").len(), 3);
        assert_eq!(split("DROP PROCEDURE p; BEGIN; SELECT 1").len(), 3);
    }

    #[test]
    fn a_statement_is_named_on_one_line_without_its_comments() {
        assert_eq!(statement_line("\n  select 1  \nfrom t"), "select 1 from t");
        assert_eq!(
            statement_line("select\n    a, -- the key\n\tb\nfrom t;\n"),
            "select a, b from t;"
        );
        assert_eq!(statement_line("select a/* x */from t"), "select a from t");
        assert_eq!(statement_line("select 'a\n b'"), "select 'a b'");
        let long = format!("select {}", "é, ".repeat(5000));
        assert!(statement_line(&long).len() < 2000);
        assert_eq!(
            statement_line("-- why\n/* a\n b */ drop table t"),
            "drop table t"
        );
        assert_eq!(statement_line("-- only this"), "-- only this");
        assert_eq!(statement_line(""), "");
    }

    #[test]
    fn lines_that_matter_to_the_statement_at_the_caret() {
        assert_eq!(delimiter_command("  Delimiter $$ \n"), Some("$$"));
        assert_eq!(delimiter_command("DELIMITER"), None);
        assert_eq!(delimiter_command("DELIMITERS //"), None);
        assert!(starts_routine("create definer=`a`@`b` procedure p()"));
        assert!(starts_routine("CREATE OR REPLACE FUNCTION f"));
        assert!(!starts_routine("CREATE TEMPORARY TABLE t"));
        assert!(!starts_routine("DROP PROCEDURE p"));
    }
}
