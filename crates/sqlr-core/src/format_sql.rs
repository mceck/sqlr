//! Conservative token formatter: only keyword case and inter-token whitespace change.
use crate::batch::batch_line_at;
use crate::{LexState, SqlSyntax, Token, TokenKind, delimiter_command};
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
    /// The columns a line may have before it is broken at a comma.
    pub max_line: usize,
    /// Puts commas at the start of a line instead of the end.
    pub comma_first: bool,
    /// Starts a new line before `AND` and `OR`.
    pub break_before_and_or: bool,
    /// Whether an empty line follows the `;` of a statement. Statements that only an empty
    /// line separates keep it: it is what ends the first one.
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
    let mut from = 0;
    // The delimiter a `DELIMITER` line set: what it ends is a program, left as it is.
    let mut delimiter = ";";
    let chunk = |range: std::ops::Range<usize>, delimiter: &str, out: &mut String| {
        let chunk = text[range].trim();
        if !chunk.is_empty() {
            if !out.is_empty() {
                out.push('\n');
            }
            if delimiter == ";" {
                out.push_str(&format_statements(syntax, chunk, opts));
            } else {
                out.push_str(chunk);
            }
        }
    };
    for token in &tokens {
        if token.start < from {
            continue;
        }
        let Some(end) = command_line_at(syntax, text, token.start) else {
            continue;
        };
        chunk(from..token.start, delimiter, &mut out);
        if !out.is_empty() {
            out.push('\n');
        }
        let line = &text[token.start..end];
        out.push_str(line);
        delimiter = delimiter_command(line).unwrap_or(delimiter);
        from = end;
    }
    chunk(from..text.len(), delimiter, &mut out);
    Some(out)
}

/// The end of the line that starts at `at`, when the line is no SQL but ends or delimits
/// statements: `GO`, `/`, `DELIMITER //`.
fn command_line_at(syntax: &SqlSyntax, text: &str, at: usize) -> Option<usize> {
    if let Some(end) = syntax
        .batch_line
        .and_then(|kind| batch_line_at(kind, text, at))
    {
        return Some(end);
    }
    let before = text[..at].trim_end_matches([' ', '\t']);
    let line = text[at..].lines().next().unwrap_or_default().trim_end();
    ((before.is_empty() || before.ends_with('\n')) && delimiter_command(line).is_some())
        .then_some(at + line.len())
}

/// The characters from the token at `from` to the end of its item of a list: to the next
/// comma outside parentheses, included, or to where the line breaks anyway. Counts no
/// further than `limit`.
fn item_len(text: &str, tokens: &[Token], from: usize, limit: usize) -> usize {
    let mut len = 0;
    let mut depth = 0usize;
    for (i, token) in tokens.iter().enumerate().skip(from) {
        let raw = &text[token.start..token.end];
        let word = if token.kind == TokenKind::Keyword {
            raw.to_ascii_uppercase()
        } else {
            String::new()
        };
        if depth == 0 && starts_clause(&word, "") {
            break;
        }
        let spaced = i > from && text[..token.start].ends_with(char::is_whitespace);
        len += usize::from(spaced) + raw.chars().count();
        match raw {
            "(" => depth += 1,
            ")" if depth == 0 => break,
            ")" => depth -= 1,
            "," | ";" if depth == 0 => break,
            _ => {}
        }
        if len > limit || starts_clause(&word, "") {
            break;
        }
    }
    len
}

/// Formats statements without a command line among them.
fn format_statements(syntax: &SqlSyntax, text: &str, opts: &FormatOptions) -> String {
    let mut tokens = Vec::new();
    syntax.lex(text, LexState::Normal, &mut tokens);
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
        let item = match (opts.comma_first, prev, raw) {
            (false, ",", _) => Some(index),
            (true, _, ",") => Some(index + 1),
            _ => None,
        };
        let comma_break = item.is_some_and(|item| {
            let before = line_len + if opts.comma_first { 2 } else { 1 };
            before + item_len(text, &tokens, item, opts.max_line) > opts.max_line
        });
        // Without a `;` it is the empty line that ends the statement before.
        let ends_at_blank =
            parens.is_empty() && !after_semi && previous.is_some() && gap.matches('\n').count() > 1;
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
                || ends_at_blank
                || comma_break
                || string_newline);
        if newline {
            out.push('\n');
            if ends_at_blank || starts_statement && opts.blank_line_between_statements {
                out.push('\n');
            }
            let depth = parens.len().min(50);
            let indent = match opts.indent {
                Indent::Spaces(n) => " ".repeat(n.min(16) * depth),
                Indent::Tabs => "\t".repeat(depth),
            };
            out.push_str(&indent);
            line_len = match opts.indent {
                // As wide as the editor draws it.
                Indent::Tabs => 4 * depth,
                Indent::Spaces(_) => indent.len(),
            };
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
        line_len = match value.rfind('\n') {
            Some(at) => value[at + 1..].chars().count(),
            None => line_len + value.chars().count(),
        };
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
    out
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
