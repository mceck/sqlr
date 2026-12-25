//! Conservative token formatter: only keyword case and inter-token whitespace change.
use crate::{LexState, SqlSyntax, Token, TokenKind};
/// How the case of keywords changes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Case {
    /// Upper case.
    #[default]
    Upper,
    /// Lower case.
    Lower,
    /// As typed.
    Preserve,
}
/// The indentation unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Indent {
    /// That many spaces.
    Spaces(usize),
    /// One tab.
    Tabs,
}
/// The options of [`format_sql`].
#[derive(Clone, Debug)]
pub struct FormatOptions {
    /// Case of keywords.
    pub keyword_case: Case,
    /// Indentation unit for continuation lines.
    pub indent: Indent,
    /// Column past which a comma starts a new line.
    pub max_line: usize,
    /// Puts commas at the start of a line instead of the end.
    pub comma_first: bool,
    /// Starts a new line before `AND` and `OR`.
    pub break_before_and_or: bool,
    /// Whether statements are separated by an empty line.
    pub blank_line_between_statements: bool,
}
impl Default for FormatOptions {
    fn default() -> Self {
        Self {
            keyword_case: Case::Upper,
            indent: Indent::Spaces(4),
            max_line: 100,
            comma_first: false,
            break_before_and_or: true,
            blank_line_between_statements: true,
        }
    }
}
/// Formats `text` for the SQL dialect of `syntax`; only keyword case and whitespace between
/// tokens change. An unfinished text comes back as it is.
pub fn format_sql(syntax: &SqlSyntax, text: &str, opts: &FormatOptions) -> String {
    try_format_sql(syntax, text, opts).unwrap_or_else(|| text.to_string())
}

/// [`format_sql`]; `None` when a string, a quoted name or a comment of `text` is not closed.
pub fn try_format_sql(syntax: &SqlSyntax, text: &str, opts: &FormatOptions) -> Option<String> {
    let mut tokens = Vec::new();
    let end = syntax.lex(text, LexState::Normal, &mut tokens);
    if end.state != LexState::Normal {
        return None;
    }
    let mut out = String::with_capacity(text.len() + text.len() / 8);
    // One entry per open parenthesis: whether a query is inside it.
    let mut parens: Vec<bool> = Vec::new();
    // Open `BETWEEN`s, by the parenthesis they are in: their `AND` is no condition's.
    let mut between: Vec<usize> = Vec::new();
    let mut line_len = 0usize;
    let mut previous: Option<(TokenKind, &str)> = None;
    // The last token that is no comment ended a statement.
    let mut after_semi = false;
    for (index, token) in tokens.iter().enumerate() {
        let raw = &text[token.start..token.end];
        let upper = if token.kind == TokenKind::Keyword {
            raw.to_ascii_uppercase()
        } else {
            String::new()
        };
        let named = token.kind == TokenKind::Keyword && is_name(syntax, text, &tokens, index);
        let word = if named { "" } else { upper.as_str() };
        let prev = previous.map_or("", |(_, s)| s);
        let prev_upper = previous
            .filter(|(k, _)| *k == TokenKind::Keyword)
            .map_or(String::new(), |(_, s)| s.to_ascii_uppercase());
        let gap = if index > 0 {
            &text[tokens[index - 1].end..token.start]
        } else {
            ""
        };
        let in_query = parens.last().copied().unwrap_or(true);
        let is_clause = in_query && starts_clause(word, &prev_upper);
        let ends_between = word == "AND" && between.last() == Some(&parens.len());
        if ends_between {
            between.pop();
        } else if word == "BETWEEN" {
            between.push(parens.len());
        }
        // `CREATE OR REPLACE`, `INSERT OR UPDATE ON t`: words of a statement, no condition.
        let joins_words = word == "OR"
            && matches!(
                prev_upper.as_str(),
                "CREATE" | "INSERT" | "UPDATE" | "DELETE" | "TRUNCATE"
            );
        let is_bool = opts.break_before_and_or
            && matches!(word, "AND" | "OR")
            && !ends_between
            && !joins_words;
        let is_comment = token.kind == TokenKind::Comment;
        // A comment on its own line stays there, one after a statement stays after it.
        let own_line = is_comment && gap.contains(['\n', '\r']);
        let prev_line_comment =
            previous.is_some_and(|(k, s)| k == TokenKind::Comment && !s.starts_with("/*"));
        let prev_comment = previous.is_some_and(|(k, _)| k == TokenKind::Comment);
        let starts_statement = after_semi && (!is_comment || own_line);
        let comma_break = (prev == "," && !opts.comma_first || raw == "," && opts.comma_first)
            && line_len >= opts.max_line;
        // Adjacent string literals concatenate only when a newline separates them, even
        // with a block comment in between.
        let previous_string = tokens[..index]
            .iter()
            .rev()
            .find(|t| t.kind != TokenKind::Comment);
        let string_newline = token.kind == TokenKind::String
            && previous_string.is_some_and(|t| t.kind == TokenKind::String)
            && text[previous_string.map_or(0, |t| t.end)..token.start].contains(['\n', '\r']);
        let newline = index > 0
            && (is_clause
                || is_bool
                || prev_line_comment
                || prev_comment && gap.contains(['\n', '\r'])
                || own_line
                || starts_statement
                || comma_break
                || string_newline);
        if newline {
            out.push('\n');
            if starts_statement && opts.blank_line_between_statements {
                out.push('\n');
            }
            let depth = parens.len().min(50);
            let indent = match opts.indent {
                Indent::Spaces(n) => " ".repeat(n.min(16) * depth),
                Indent::Tabs => "\t".repeat(depth),
            };
            out.push_str(&indent);
            line_len = indent.len();
        } else if index > 0 {
            let spaced_operator = |kind: TokenKind, value: &str| {
                kind == TokenKind::Operator
                    && matches!(
                        value,
                        "=" | "!=" | "<>" | "<" | ">" | "<=" | ">=" | "+" | "-" | "*" | "/" | "%"
                    )
            };
            // Tokens that touch may be one lexeme of the dialect: `E'…'`, `U&"…"`, `@name`.
            let ambiguous = gap.is_empty()
                && !matches!(prev, "," | ";")
                && !spaced_operator(token.kind, raw)
                && !previous.is_some_and(|(kind, value)| spaced_operator(kind, value));
            // A sign belongs to its operand when nothing before it can be subtracted from.
            let signed = gap.is_empty()
                && matches!(previous, Some((TokenKind::Operator, "-" | "+")))
                && (index < 2 || {
                    let before = &tokens[index - 2];
                    matches!(before.kind, TokenKind::Keyword | TokenKind::Operator)
                        || matches!(&text[before.start..before.end], "(" | "," | ";")
                });
            let tight = ambiguous
                || signed
                || matches!(raw, "," | ";" | ")" | ".")
                || matches!(prev, "(" | ".")
                || (raw == "("
                    && !prev.eq_ignore_ascii_case("over")
                    && previous.is_some_and(|(k, _)| {
                        matches!(
                            k,
                            TokenKind::Function | TokenKind::Ident | TokenKind::QuotedIdent
                        )
                    }))
                || (prev == ":" && raw == ":");
            if !tight {
                out.push(' ');
                line_len += 1;
            }
        }
        let value = match opts.keyword_case {
            Case::Upper if !word.is_empty() => word.to_string(),
            Case::Lower if !word.is_empty() => raw.to_ascii_lowercase(),
            _ => raw.to_string(),
        };
        out.push_str(&value);
        line_len += value.len();
        if raw == "(" {
            let next = tokens[index + 1..]
                .iter()
                .find(|t| t.kind != TokenKind::Comment)
                .map_or("", |t| &text[t.start..t.end]);
            parens.push(
                ["select", "with", "values", "("]
                    .iter()
                    .any(|w| next.eq_ignore_ascii_case(w)),
            );
        } else if raw == ")" {
            between.retain(|at| *at < parens.len());
            parens.pop();
        }
        if !is_comment {
            after_semi = token.kind == TokenKind::Semicolon;
        } else if own_line {
            // The comment is the head of the next statement.
            after_semi = false;
        }
        previous = Some((token.kind, raw));
    }
    Some(out)
}

/// Whether the keyword `word`, after the keyword `prev`, starts a line of a query.
fn starts_clause(word: &str, prev: &str) -> bool {
    match word {
        "JOIN" | "LEFT" | "RIGHT" | "FULL" | "INNER" | "OUTER" | "CROSS" | "NATURAL" => !matches!(
            prev,
            "LEFT" | "RIGHT" | "FULL" | "INNER" | "OUTER" | "CROSS" | "NATURAL"
        ),
        "FROM" => !matches!(prev, "DELETE" | "DISTINCT"),
        "SET" => !matches!(prev, "DELETE" | "UPDATE"),
        "GROUP" => prev != "WITHIN",
        "SELECT" | "WHERE" | "ORDER" | "HAVING" | "LIMIT" | "OFFSET" | "UNION" | "VALUES"
        | "RETURNING" => true,
        _ => false,
    }
}

/// Whether the keyword at `index` is the name of a column, a table or an alias there. Many
/// keywords are not reserved (`name`, `type`, `key`), and a server may tell the case of a
/// name apart.
fn is_name(syntax: &SqlSyntax, text: &str, tokens: &[Token], index: usize) -> bool {
    let at = |i: usize| tokens.get(i).map(|t| (t.kind, &text[t.start..t.end]));
    let previous = index.checked_sub(1).and_then(at);
    let next = at(index + 1);
    if previous.is_some_and(|(_, s)| s == ".") || next.is_some_and(|(_, s)| s == ".") {
        return true;
    }
    let word = &text[tokens[index].start..tokens[index].end];
    if syntax.is_reserved(word)
        || next.is_some_and(|(kind, s)| kind == TokenKind::String || s == "(")
        || ["PARTITION", "ROWS", "RANGE", "GROUPS"]
            .iter()
            .any(|w| word.eq_ignore_ascii_case(w))
    {
        return false;
    }
    match previous {
        Some((TokenKind::Operator, _)) => true,
        Some((_, "," | "(")) => true,
        Some((TokenKind::Keyword, before)) => {
            [
            "SELECT", "DISTINCT", "SET", "WHERE", "AND", "OR", "NOT", "ON", "BY", "AS", "HAVING",
            "WHEN", "THEN", "ELSE", "FROM", "JOIN", "UPDATE", "INTO", "TABLE", "COLUMN",
        ]
        .iter()
        .any(|w| before.eq_ignore_ascii_case(w))
            // `ON CONFLICT`, `ON DELETE`: a condition goes on with an operator.
            && (!before.eq_ignore_ascii_case("ON")
                || next.is_some_and(|(kind, _)| kind == TokenKind::Operator))
        }
        _ => false,
    }
}

impl FormatOptions {
    /// Reads the options from settings, falling back to the defaults for unknown values.
    pub fn from_values(mut get: impl FnMut(&str) -> crate::SettingValue) -> Self {
        Self {
            keyword_case: match get("formatter.keyword_case").as_str() {
                "lower" => Case::Lower,
                "preserve" => Case::Preserve,
                _ => Case::Upper,
            },
            indent: match get("formatter.indent").as_str() {
                "2" => Indent::Spaces(2),
                "tabs" => Indent::Tabs,
                _ => Indent::Spaces(4),
            },
            max_line: get("formatter.max_line").as_i64().max(20) as usize,
            comma_first: get("formatter.comma_first").as_bool(),
            break_before_and_or: get("formatter.break_before_and_or").as_bool(),
            blank_line_between_statements: get("formatter.blank_line_between_statements").as_bool(),
        }
    }
}
