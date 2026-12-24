//! Scripts whose statements end at a line of their own, besides `;`: `GO` for SQL Server
//! and `/` for Oracle. Their programs hold `;` and blank lines, and a T-SQL variable lives
//! as long as its batch, so those are not split.

use std::ops::Range;

use crate::syntax::{LexState, SqlSyntax, Token, TokenKind};

/// The line that ends a batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BatchLine {
    /// `GO`, or `GO 5` to run the batch five times (SQL Server).
    Go,
    /// `/`, which ends a PL/SQL program (Oracle).
    Slash,
}

/// More runs of a batch than this are not a batch line: the server refuses the text.
const MAX_RUNS: usize = 9_999;

impl BatchLine {
    /// How many times `line` runs the batch it ends; `None` when it is no batch line.
    pub fn runs(self, line: &str) -> Option<usize> {
        let line = line.split("--").next().unwrap_or_default().trim();
        match self {
            BatchLine::Slash => (line == "/").then_some(1),
            BatchLine::Go => {
                let mut words = line.trim_end_matches(';').split_whitespace();
                if !words.next()?.eq_ignore_ascii_case("GO") {
                    return None;
                }
                let runs = words.next().map_or(Some(1), |n| n.parse().ok())?;
                (words.next().is_none() && runs <= MAX_RUNS).then_some(runs)
            }
        }
    }
}

/// The batch line that starts at byte `at` of `text`: where it ends, its comment included.
pub(crate) fn batch_line_at(kind: BatchLine, text: &str, at: usize) -> Option<usize> {
    let mut before = text.as_bytes()[..at].iter().rev();
    // Only spaces stand between it and the start of the line.
    if !before
        .find(|b| **b == b'\n' || !b.is_ascii_whitespace())
        .is_none_or(|b| *b == b'\n')
    {
        return None;
    }
    let line = text[at..].lines().next().unwrap_or_default();
    kind.runs(line).map(|_| at + line.trim_end().len())
}

/// A statement found so far.
struct Piece {
    range: Range<usize>,
    /// Its first word is `ELSE`: it goes on with the statement before.
    goes_on: bool,
    /// It declares T-SQL variables.
    declares: bool,
    /// The `@variables` it names, in lowercase.
    names: Vec<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum Edge {
    Begin,
    End,
}

/// Follows the tokens of one statement and tells whether a `;` still belongs to it.
struct Block {
    kind: BatchLine,
    words: usize,
    definition: bool,
    first: String,
    /// A routine, trigger, package or anonymous block.
    program: bool,
    package: bool,
    /// Its declarations hold programs of their own: only a batch line ends it.
    nested: bool,
    /// `IS`, `AS` or `DECLARE` was seen.
    header_done: bool,
    /// Its `BEGIN` was seen.
    begun: bool,
    after_as: bool,
    open: u32,
    /// A `BEGIN` or an `END` whose meaning depends on the word after it.
    pending: Option<Edge>,
    declares: bool,
    names: Vec<String>,
}

impl Block {
    fn new(kind: BatchLine) -> Self {
        Self {
            kind,
            words: 0,
            definition: false,
            first: String::new(),
            program: false,
            package: false,
            nested: false,
            header_done: false,
            begun: false,
            after_as: false,
            open: 0,
            pending: None,
            declares: false,
            names: Vec::new(),
        }
    }

    /// Whether a `;` or a blank line is inside the statement.
    fn holds(&self) -> bool {
        self.open > 0 || (self.program && !self.package && (!self.begun || self.nested))
    }

    /// What a `BEGIN` or an `END` means, now that `word` follows it.
    fn settle(&mut self, word: &str) {
        let is = |list: &[&str]| list.contains(&word);
        match self.pending.take() {
            Some(Edge::Begin)
                if self.kind == BatchLine::Go && is(&["TRAN", "TRANSACTION", "DISTRIBUTED"]) => {}
            Some(Edge::Begin) => self.open += 1,
            // `END IF` and `END LOOP` close what was not counted.
            Some(Edge::End) if self.kind == BatchLine::Slash && is(&["IF", "LOOP"]) => {}
            Some(Edge::End) => self.open = self.open.saturating_sub(1),
            None => {}
        }
    }

    fn word(&mut self, word: &str, after_end: bool) {
        let is = |list: &[&str]| list.contains(&word);
        let slash = self.kind == BatchLine::Slash;
        self.words += 1;
        if self.words == 1 {
            self.first = word.to_string();
            self.definition = word == "CREATE" || (!slash && word == "ALTER");
            if slash && is(&["BEGIN", "DECLARE"]) {
                self.program = true;
            }
        } else if self.definition
            && !is(&["OR", "REPLACE", "ALTER", "EDITIONABLE", "NONEDITIONABLE"])
        {
            // The kind of object; Oracle's `TYPE` is a program only with a `BODY`.
            self.definition = slash && word == "TYPE";
            self.package = slash && is(&["PACKAGE", "BODY"]);
            self.program = self.package || is(&["PROCEDURE", "PROC", "FUNCTION", "TRIGGER"]);
        } else if self.program
            && slash
            && !self.package
            && !self.begun
            && ((self.header_done && is(&["PROCEDURE", "FUNCTION"])) || word == "COMPOUND")
        {
            self.nested = true;
        }
        if self.package && !self.header_done && is(&["IS", "AS"]) {
            self.open += 1;
        }
        self.header_done |= is(&["IS", "AS", "DECLARE"]);
        self.declares |= word == "DECLARE";
        match word {
            "BEGIN" => {
                self.pending = Some(Edge::Begin);
                self.begun |= slash || self.after_as;
            }
            "CASE" if !after_end => self.open += 1,
            "END" => self.pending = Some(Edge::End),
            _ => {}
        }
        self.after_as = word == "AS";
    }
}

impl SqlSyntax {
    /// [`SqlSyntax::split`] for a dialect whose batches end at a line of their own.
    pub(crate) fn split_batches(
        &self,
        kind: BatchLine,
        text: &str,
        start: LexState,
    ) -> Vec<Range<usize>> {
        let mut tokens: Vec<Token> = Vec::new();
        self.lex(text, start, &mut tokens);
        let mut ranges = Vec::new();
        let mut batch: Vec<Piece> = Vec::new();
        // The current statement: its start, its end, and whether it is more than comments.
        let mut cur: Option<(usize, usize, bool)> = None;
        let mut block = Block::new(kind);
        let flush =
            |cur: &mut Option<(usize, usize, bool)>, block: &mut Block, batch: &mut Vec<Piece>| {
                let done = std::mem::replace(block, Block::new(kind));
                if let Some((s, e, true)) = cur.take() {
                    batch.push(Piece {
                        range: s..e,
                        goes_on: done.first == "ELSE",
                        declares: done.declares && !done.program,
                        names: done.names,
                    });
                }
            };
        let mut parens = 0u32;
        let mut prev_end = 0;
        for t in &tokens {
            let part = &text[t.start..t.end];
            if t.kind == TokenKind::Semicolon && part != ";" {
                flush(&mut cur, &mut block, &mut batch);
                let from = ranges.len();
                ranges.extend(joined(kind, &std::mem::take(&mut batch)));
                let once: Vec<Range<usize>> = ranges[from..].to_vec();
                match kind.runs(part).unwrap_or(1) {
                    0 => ranges.truncate(from),
                    runs => (1..runs).for_each(|_| ranges.extend(once.iter().cloned())),
                }
                parens = 0;
                prev_end = t.end;
                continue;
            }
            let is_word = matches!(
                t.kind,
                TokenKind::Keyword | TokenKind::Ident | TokenKind::Function
            );
            let variable = is_word && t.start > 0 && text.as_bytes()[t.start - 1] == b'@';
            let word = if is_word && !variable {
                part.to_ascii_uppercase()
            } else {
                String::new()
            };
            let after_end = block.pending == Some(Edge::End);
            if t.kind != TokenKind::Comment {
                block.settle(&word);
            }
            let blank = text[prev_end..t.start].matches('\n').count() > 1;
            if blank && cur.is_some() && parens == 0 && !block.holds() {
                flush(&mut cur, &mut block, &mut batch);
            }
            if t.kind == TokenKind::Semicolon && !block.holds() {
                // The `;` after `END` is a part of the PL/SQL program.
                if let Some(cur) = &mut cur
                    && kind == BatchLine::Slash
                    && block.program
                {
                    cur.1 = t.end;
                }
                flush(&mut cur, &mut block, &mut batch);
                parens = 0;
            } else {
                let code = t.kind != TokenKind::Comment;
                cur = Some(match cur {
                    Some((s, _, c)) => (s, t.end, c || code),
                    None => (t.start, t.end, code),
                });
                match part {
                    "(" | "[" => parens += 1,
                    ")" | "]" => parens = parens.saturating_sub(1),
                    _ => {}
                }
                if variable {
                    block.names.push(part.to_lowercase());
                } else if !word.is_empty() {
                    block.word(&word, after_end);
                }
            }
            prev_end = t.end;
        }
        flush(&mut cur, &mut block, &mut batch);
        ranges.extend(joined(kind, &batch));
        ranges
    }
}

/// The statements of one batch: an `ELSE` goes with what it follows, and the declaration of
/// T-SQL variables goes with everything up to the last statement that uses them.
fn joined(kind: BatchLine, pieces: &[Piece]) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < pieces.len() {
        let mut last = at;
        if kind == BatchLine::Go {
            let mut names: Vec<&String> = Vec::new();
            let mut next = at;
            while next <= last {
                let piece = &pieces[next];
                if piece.declares {
                    names.extend(&piece.names);
                }
                while pieces.get(last + 1).is_some_and(|p| p.goes_on) {
                    last += 1;
                }
                let user = |p: &Piece| p.names.iter().any(|n| names.contains(&n));
                if let Some(i) = pieces.iter().rposition(user) {
                    last = last.max(i);
                }
                next += 1;
            }
        }
        out.push(pieces[at].range.start..pieces[last].range.end);
        at = last + 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(kind: BatchLine, text: &str) -> Vec<&str> {
        let syntax = SqlSyntax {
            batch_line: Some(kind),
            ..(*SqlSyntax::ansi()).clone()
        };
        syntax
            .split(text, LexState::Normal)
            .into_iter()
            .map(|r| &text[r])
            .collect()
    }

    fn go(text: &str) -> Vec<&str> {
        split(BatchLine::Go, text)
    }

    fn slash(text: &str) -> Vec<&str> {
        split(BatchLine::Slash, text)
    }

    #[test]
    fn go_ends_a_batch_and_repeats_it() {
        assert_eq!(
            go("SELECT 1\nGO\nSELECT 2;\n  go -- end\nEXEC p\nGO 3\nSELECT go FROM t"),
            [
                "SELECT 1",
                "SELECT 2",
                "EXEC p",
                "EXEC p",
                "EXEC p",
                "SELECT go FROM t"
            ]
        );
        assert_eq!(go("GO\nGO\n"), [""; 0]);
        assert_eq!(go("SELECT 'a\nGO\nb'").len(), 1);
        assert_eq!(go("SELECT 1; SELECT 2\n\nSELECT 3").len(), 3);
    }

    #[test]
    fn a_t_sql_routine_runs_to_its_end() {
        let body = "CREATE OR ALTER PROC p @a int AS\nBEGIN\n  SET NOCOUNT ON;\n\n  \
                    BEGIN TRAN; COMMIT;\n  SELECT CASE WHEN 1=1 THEN 2 END;\nEND";
        assert_eq!(go(&format!("{body};\nSELECT 1")), [body, "SELECT 1"]);
        assert_eq!(go(&format!("{body}\n\nSELECT 1")), [body, "SELECT 1"]);
        // Without a BEGIN of its own the body goes on to the end of the batch.
        let open = "CREATE TRIGGER t ON o AFTER UPDATE AS\nSET NOCOUNT ON;\nSELECT 1;";
        assert_eq!(go(&format!("{open}\nGO\nSELECT 2")), [open, "SELECT 2"]);
        assert_eq!(go("BEGIN TRAN; UPDATE t SET a=1; COMMIT").len(), 3);
        assert_eq!(go("DROP PROCEDURE p; SELECT 1").len(), 2);
    }

    #[test]
    fn t_sql_blocks_are_not_split() {
        let text = "IF 1=1\nBEGIN\n  SELECT 1;\n  SELECT 2;\nEND\nELSE\nBEGIN\n  SELECT 3;\nEND";
        assert_eq!(go(&format!("{text};\nSELECT 4")), [text, "SELECT 4"]);
        assert_eq!(go("IF 1=1 SELECT 1; ELSE SELECT 2; SELECT 3").len(), 2);
        let guarded = "BEGIN TRY SELECT 1; END TRY BEGIN CATCH SELECT 2; END CATCH";
        assert_eq!(go(&format!("{guarded}; SELECT 3")), [guarded, "SELECT 3"]);
    }

    #[test]
    fn a_variable_keeps_its_statements_together() {
        let used = "DECLARE @id int = 1;\nSELECT 0;\n\nSELECT * FROM t WHERE id=@ID";
        assert_eq!(go(&format!("{used};\nSELECT 2;")), [used, "SELECT 2"]);
        let chain = "DECLARE @a int = 1; DECLARE @b int = @a; SELECT @b";
        assert_eq!(go(&format!("SELECT 1; {chain}")), ["SELECT 1", chain]);
        // Its batch is as far as it goes.
        assert_eq!(go("DECLARE @a int; SELECT @a\nGO\nSELECT @a").len(), 2);
    }

    #[test]
    fn a_pl_sql_program_keeps_its_semicolons() {
        let block = "DECLARE\n  n NUMBER;\nBEGIN\n  IF 1=1 THEN n := 1; END IF;\n\n  \
                     FOR i IN 1..2 LOOP n := CASE i WHEN 1 THEN 2 END; END LOOP;\nEND;";
        assert_eq!(
            slash(&format!("{block}\n/\nSELECT 1 FROM dual;\n")),
            [block, "SELECT 1 FROM dual"]
        );
        // A missing `/` is not missed.
        assert_eq!(
            slash(&format!("{block}\n\nSELECT 1 FROM dual")),
            [block, "SELECT 1 FROM dual"]
        );
        let function = "CREATE OR REPLACE FUNCTION f RETURN NUMBER IS\n  n NUMBER;\nBEGIN\n  \
                        RETURN n;\nEND f;";
        assert_eq!(slash(&format!("{function}\nBEGIN f; END;")).len(), 2);
        let package = "CREATE PACKAGE BODY k AS\n  PROCEDURE a IS BEGIN NULL; END;\n\n  \
                       PROCEDURE b IS BEGIN NULL; END b;\nEND k;";
        assert_eq!(slash(&format!("{package}\n/\nSELECT 1 FROM dual")).len(), 2);
        assert_eq!(slash(&format!("{package}\nSELECT 1 FROM dual")).len(), 2);
        // A program inside another one: only the `/` tells where it ends.
        let nested = "DECLARE\n  PROCEDURE p IS BEGIN NULL; END;\nBEGIN\n  p;\nEND;";
        assert_eq!(slash(&format!("{nested}\n/\nCOMMIT")), [nested, "COMMIT"]);
        assert_eq!(
            slash("CREATE TYPE t AS OBJECT (a NUMBER);\n/\nCOMMIT;").len(),
            2
        );
        assert_eq!(slash("SELECT 4 / 2 FROM dual; COMMIT").len(), 2);
    }
}
