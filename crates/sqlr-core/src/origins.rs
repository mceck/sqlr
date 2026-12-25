//! The table a result was read from, worked out from its statement, for the drivers whose
//! protocol does not report it (SQL Server, Oracle, DuckDB).
//!
//! It only answers for a statement that reads one table and nothing else: an answer that is
//! wrong would send an edit to the wrong place, so any doubt means no origin.

use std::sync::Arc;

use crate::{
    ColumnMeta, ColumnOrigin, Dialect, DriverError, LexState, ResultChunk, RowStream, TableRef,
    TokenKind,
};

/// `columns` with the origins that `sql` proves, or `None` when it proves none.
pub fn infer_origins(
    sql: &str,
    dialect: &dyn Dialect,
    columns: &[ColumnMeta],
) -> Option<Vec<ColumnMeta>> {
    let syntax = dialect.syntax();
    let mut lexed = Vec::new();
    syntax.lex(sql, LexState::Normal, &mut lexed);
    let mut tokens: Vec<(TokenKind, &str)> = lexed
        .iter()
        .filter(|t| t.kind != TokenKind::Comment)
        .map(|t| (t.kind, &sql[t.start..t.end]))
        .collect();
    while tokens.last().is_some_and(|t| t.0 == TokenKind::Semicolon) {
        tokens.pop();
    }
    let (table, items) = single_table(&tokens, dialect)?;
    let known: Vec<bool> = match items {
        // Every column is one of the table's, under its own name.
        Items::Plain => vec![true; columns.len()],
        Items::Mixed(plain) if plain.len() == columns.len() => plain,
        Items::Mixed(_) => return None,
    };
    if !known.contains(&true) {
        return None;
    }
    let with_origin = |(column, known): (&ColumnMeta, bool)| {
        column.clone().with_origin(known.then(|| ColumnOrigin {
            table: table.clone(),
            column: column.name.clone(),
        }))
    };
    Some(columns.iter().zip(known).map(with_origin).collect())
}

/// What a select list holds.
enum Items {
    /// Only `*` and plain columns.
    Plain,
    /// Columns and expressions, without a `*`: whether each one is a plain column.
    Mixed(Vec<bool>),
}

type Tokens<'a> = [(TokenKind, &'a str)];

fn is(token: Option<&(TokenKind, &str)>, word: &str) -> bool {
    token.is_some_and(|(kind, text)| {
        !matches!(kind, TokenKind::QuotedIdent | TokenKind::String)
            && text.eq_ignore_ascii_case(word)
    })
}

fn is_name(token: &(TokenKind, &str)) -> bool {
    matches!(
        token.0,
        TokenKind::Ident | TokenKind::QuotedIdent | TokenKind::Function
    )
}

/// The name a token stands for: a quoted one as written, another one as the server folds it.
fn name(token: &(TokenKind, &str), dialect: &dyn Dialect) -> Option<String> {
    let (kind, text) = *token;
    if kind != TokenKind::QuotedIdent {
        // A temporary table or a table variable has no description to edit it by.
        return (!text.starts_with(['#', '@'])).then(|| dialect.unquoted_ident(text));
    }
    let close = text.chars().next_back()?;
    let inner = text.get(1..text.len().checked_sub(close.len_utf8())?)?;
    Some(inner.replace(&format!("{close}{close}"), &close.to_string()))
}

/// Index of the first `word` outside parentheses.
fn position(tokens: &Tokens<'_>, word: &str) -> Option<usize> {
    let mut depth = 0usize;
    tokens.iter().position(|token| {
        match token.1 {
            "(" => depth += 1,
            ")" => depth = depth.saturating_sub(1),
            _ => return depth == 0 && is(Some(token), word),
        }
        false
    })
}

/// The one table a `SELECT` reads and what it selects.
fn single_table(tokens: &Tokens<'_>, dialect: &dyn Dialect) -> Option<(TableRef, Items)> {
    if !is(tokens.first(), "SELECT") {
        return None;
    }
    let from = position(tokens, "FROM")?;
    let items = select_items(&tokens[1..from])?;
    let mut rest = &tokens[from + 1..];
    // The app's own sort and filter: `SELECT * FROM (<statement>) sqlr_q …`.
    let (table, items) = if is(rest.first(), "(") {
        let end = matching(rest)?;
        let star = from == 2 && is(tokens.get(1), "*");
        let inner = single_table(&rest[1..end], dialect)?;
        rest = &rest[end + 1..];
        star.then_some(inner)?
    } else {
        let (table, length) = table_name(rest, dialect)?;
        rest = &rest[length..];
        (table, items)
    };
    if is(rest.first(), "AS") {
        rest = &rest[1..];
    }
    if rest.first().is_some_and(is_name) {
        rest = &rest[1..];
    }
    const AFTER: [&str; 7] = [
        "WHERE", "ORDER", "OFFSET", "FETCH", "LIMIT", "OPTION", "WITH",
    ];
    if !rest.is_empty() && !AFTER.iter().any(|word| is(rest.first(), word)) {
        return None;
    }
    const OTHER_ROWS: [&str; 13] = [
        "SELECT",
        "JOIN",
        "GROUP",
        "HAVING",
        "UNION",
        "INTERSECT",
        "EXCEPT",
        "MINUS",
        "CONNECT",
        "UPDATE",
        "INSERT",
        "DELETE",
        ";",
    ];
    if OTHER_ROWS.iter().any(|w| position(rest, w).is_some()) {
        return None;
    }
    Some((table, items))
}

/// Index of the `)` that closes the `(` the tokens start with.
fn matching(tokens: &Tokens<'_>) -> Option<usize> {
    let mut depth = 0usize;
    tokens.iter().position(|(_, text)| {
        match *text {
            "(" => depth += 1,
            ")" => depth -= 1,
            _ => {}
        }
        depth == 0
    })
}

/// `[schema.]table` at the start of `tokens`, and how many tokens it takes.
fn table_name(tokens: &Tokens<'_>, dialect: &dyn Dialect) -> Option<(TableRef, usize)> {
    let mut parts = Vec::new();
    let mut at = 0;
    loop {
        parts.push(name(tokens.get(at).filter(|t| is_name(t))?, dialect)?);
        at += 1;
        if !is(tokens.get(at), ".") {
            break;
        }
        at += 1;
    }
    // `f(…)` is a function, and a third part names another database.
    if is(tokens.get(at), "(") || parts.len() > 2 {
        return None;
    }
    let table = TableRef {
        name: parts.pop()?,
        schema: parts.pop(),
        database: None,
    };
    Some((table, at))
}

fn select_items(tokens: &Tokens<'_>) -> Option<Items> {
    let mut tokens = tokens;
    if is(tokens.first(), "DISTINCT") {
        return None;
    }
    if is(tokens.first(), "ALL") {
        tokens = &tokens[1..];
    }
    if is(tokens.first(), "TOP") {
        let length = if is(tokens.get(1), "(") {
            matching(&tokens[1..])? + 1
        } else {
            1
        };
        tokens = &tokens[1 + length..];
    }
    let mut depth = 0usize;
    let items: Vec<&Tokens<'_>> = tokens
        .split(|(_, text)| {
            match *text {
                "(" => depth += 1,
                ")" => depth = depth.saturating_sub(1),
                _ => {}
            }
            depth == 0 && *text == ","
        })
        .collect();
    // `a`, `t.a`, `s.t.a`, `*` or `t.*`.
    let plain = |item: &&Tokens<'_>| {
        item.len() % 2 == 1
            && item.iter().enumerate().all(|(i, token)| {
                if i % 2 == 1 {
                    token.1 == "."
                } else {
                    is_name(token) || i + 1 == item.len() && token.1 == "*"
                }
            })
    };
    let known: Vec<bool> = items.iter().map(plain).collect();
    if known.iter().all(|k| *k) {
        return Some(Items::Plain);
    }
    // After a `*` the place of an expression among the columns is not known.
    let star = |item: &&Tokens<'_>| item.last().is_some_and(|t| t.1 == "*");
    (!items.iter().any(star)).then_some(Items::Mixed(known))
}

/// `stream` with the origins its statement proves; unchanged when the driver reports them.
pub fn stream_with_origins(
    stream: Box<dyn RowStream>,
    sql: &str,
    dialect: &dyn Dialect,
) -> Box<dyn RowStream> {
    let columns = stream.columns();
    if columns.iter().any(|c| c.origin.is_some()) {
        return stream;
    }
    match infer_origins(sql, dialect, &columns) {
        Some(columns) => Box::new(WithOrigins {
            stream,
            columns: columns.into(),
        }),
        None => stream,
    }
}

struct WithOrigins {
    stream: Box<dyn RowStream>,
    columns: Arc<[ColumnMeta]>,
}

#[async_trait::async_trait]
impl RowStream for WithOrigins {
    fn columns(&self) -> Arc<[ColumnMeta]> {
        self.columns.clone()
    }
    async fn next_chunk(&mut self, max_rows: usize) -> Result<Option<ResultChunk>, DriverError> {
        let chunk = self.stream.next_chunk(max_rows).await?;
        Ok(chunk.map(|c| c.with_columns(self.columns.clone())))
    }
    async fn next_result(&mut self) -> Result<bool, DriverError> {
        let more = self.stream.next_result().await?;
        // The statement says nothing about where the columns of a later result come from.
        if more {
            self.columns = self.stream.columns();
        }
        Ok(more)
    }
    async fn close(&mut self) -> Result<(), DriverError> {
        self.stream.close().await
    }
    fn take_notices(&mut self) -> Vec<String> {
        self.stream.take_notices()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ColumnKind, DisplayHint, Node, SqlSyntax};

    /// Brackets and upper-case folding, to see both at once.
    struct Folding;
    impl Dialect for Folding {
        fn quote_ident(&self, ident: &str) -> String {
            format!("[{ident}]")
        }
        fn select_all(&self, _: &Node, _: Option<usize>) -> Option<String> {
            None
        }
        fn unquoted_ident(&self, ident: &str) -> String {
            ident.to_uppercase()
        }
        fn syntax(&self) -> Arc<SqlSyntax> {
            let mut syntax = (*SqlSyntax::ansi()).clone();
            syntax.ident_quotes = &[(b'[', b']'), (b'"', b'"')];
            Arc::new(syntax)
        }
    }

    fn origins(sql: &str, columns: &[&str]) -> Option<Vec<Option<String>>> {
        let meta = |n: &&str| ColumnMeta::new(*n, "int", ColumnKind::Int, DisplayHint::Number);
        let columns: Vec<_> = columns.iter().map(meta).collect();
        let found = infer_origins(sql, &Folding, &columns)?;
        let text = |c: &ColumnMeta| {
            c.origin.as_ref().map(|o| {
                let schema = o.table.schema.as_deref().unwrap_or("-");
                format!("{schema}/{}/{}", o.table.name, o.column)
            })
        };
        Some(found.iter().map(text).collect())
    }

    #[test]
    fn a_statement_on_one_table_gives_its_columns_an_origin() {
        let all = |table: &str| Some(vec![Some(format!("{table}/a")), Some(format!("{table}/b"))]);
        for (sql, table) in [
            ("SELECT * FROM [dbo].[My ]]t]", "dbo/My ]t"),
            ("select * from s.t;", "S/T"),
            (
                "select a, x.b from \"s\".\"t\" as x where a in (select 1 from u, v)",
                "s/t",
            ),
            ("select x.* from t x order by a offset 5 rows", "-/T"),
            ("select top 10 a, b from t", "-/T"),
            ("select top (10) * from t with (nolock) -- note", "-/T"),
            (
                "SELECT * FROM (\nselect * from t\n) sqlr_q WHERE a > 1 ORDER BY b",
                "-/T",
            ),
        ] {
            assert_eq!(origins(sql, &["a", "b"]), all(table), "{sql}");
        }
    }

    #[test]
    fn an_expression_or_an_alias_has_no_origin() {
        assert_eq!(
            origins(
                "select a, b as a2, f(a, b), a + 1 from t",
                &["a", "a2", "f", "x"]
            ),
            Some(vec![Some("-/T/a".into()), None, None, None])
        );
        assert_eq!(origins("select t.*, 1 as b from t", &["a", "b"]), None);
        assert_eq!(origins("select count(*) from t", &["count"]), None);
    }

    #[test]
    fn any_doubt_about_the_table_means_no_origin() {
        for sql in [
            "select a, b from t, u",
            "select a, b from t join u on t.id = u.id",
            "select a, b from t x left join u on 1 = 1",
            "select distinct a, b from t",
            "select a, b from t group by a, b",
            "select a, b from t where a = 1 group by a, b",
            "select a, b from t union all select a, b from u",
            "select a, b from t where a = 1 union select a, b from u",
            "with t as (select 1) select a, b from t",
            "select a, b from f(1)",
            "select a, b from other.dbo.t",
            "select a, b from #t",
            "select a, b from (select a, b from t, u) q",
            "select b, a from (select a, b from t) q",
            "select a, b from t; select a, b from u",
            "select 1",
            "exec p",
            "",
        ] {
            assert_eq!(origins(sql, &["a", "b"]), None, "{sql}");
        }
    }
}
