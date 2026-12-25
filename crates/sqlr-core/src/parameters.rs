//! Named parameters (`:name`) of a statement: where they are, and the statement with their
//! values written in as literals. The place of an error in what was sent is found again in
//! what was written.

use std::ops::Range;

use crate::{Dialect, LexState, SqlSyntax, TokenKind};

/// One `:name` in a statement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parameter {
    /// Without the colon.
    pub name: String,
    /// Byte range, with the colon.
    pub at: Range<usize>,
}

/// The parameters of `sql`, in order, repeated ones included. None in a `CREATE` or `ALTER`,
/// whose body has colons of its own (`:new.id` in an Oracle trigger).
pub fn parameters(syntax: &SqlSyntax, sql: &str) -> Vec<Parameter> {
    let mut tokens = Vec::new();
    syntax.lex(sql, LexState::Normal, &mut tokens);
    let word = tokens.iter().find(|t| {
        matches!(
            t.kind,
            TokenKind::Keyword | TokenKind::Ident | TokenKind::Function
        )
    });
    if word.is_some_and(|t| {
        let word = &sql[t.start..t.end];
        word.eq_ignore_ascii_case("CREATE") || word.eq_ignore_ascii_case("ALTER")
    }) {
        return Vec::new();
    }
    tokens
        .iter()
        .filter(|t| t.kind == TokenKind::Param && sql[t.start..].starts_with(':'))
        // `a[1:n]`, `doc:field`, `'key':value`: a colon that belongs to what is before it.
        .filter(|t| {
            !sql[..t.start].ends_with(|c: char| {
                c.is_alphanumeric() || matches!(c, '_' | '"' | '\'' | '`' | ')' | ']' | '}' | '[')
            })
        })
        .map(|t| Parameter {
            name: sql[t.start + 1..t.end].to_string(),
            at: t.start..t.end,
        })
        .collect()
}

/// How the value of a parameter is written in the statement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParameterKind {
    /// A string literal.
    Text,
    /// A number, as typed.
    Number,
    /// `NULL`, whatever was typed.
    Null,
    /// As typed: a list for `IN`, a date literal, a function call.
    Sql,
}

impl ParameterKind {
    /// Every kind, in the order they are offered.
    pub const ALL: [Self; 4] = [Self::Text, Self::Number, Self::Null, Self::Sql];

    /// The kind as the user reads it.
    pub fn label(self) -> &'static str {
        match self {
            Self::Text => "Text",
            Self::Number => "Number",
            Self::Null => "NULL",
            Self::Sql => "SQL",
        }
    }
}

/// What the user gave for a parameter. No `Debug`: a value is never logged.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ParameterValue {
    /// What was typed.
    pub text: String,
    /// `None` until it is chosen: [`ParameterValue::kind`] goes by the text.
    pub chosen: Option<ParameterKind>,
}

impl ParameterValue {
    /// The kind chosen, else a number for what can only be read as one (`007` is a code).
    pub fn kind(&self) -> ParameterKind {
        self.chosen.unwrap_or_else(|| {
            let digits = self.text.strip_prefix('-').unwrap_or(&self.text);
            let whole = digits.split('.').next().unwrap_or_default();
            if number(&self.text) && (whole == "0" || !whole.starts_with('0')) {
                ParameterKind::Number
            } else {
                ParameterKind::Text
            }
        })
    }

    /// The value as SQL; the error says what to correct.
    pub fn literal(&self, dialect: &dyn Dialect) -> Result<String, &'static str> {
        let typed = self.text.trim();
        match self.kind() {
            ParameterKind::Text => Ok(dialect.string_literal(&self.text)),
            ParameterKind::Null => Ok("NULL".into()),
            ParameterKind::Number if number(typed) => Ok(typed.into()),
            ParameterKind::Number => Err("Not a number"),
            ParameterKind::Sql if typed.is_empty() => Err("Write an expression"),
            ParameterKind::Sql => Ok(typed.into()),
        }
    }
}

/// `-12.5e3`: digits, with a sign, decimals and an exponent if any.
fn number(text: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let text = text.strip_prefix('-').unwrap_or(text);
    let (mantissa, exponent) = match text.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, Some(exponent)),
        None => (text, None),
    };
    let (whole, decimals) = match mantissa.split_once('.') {
        Some((whole, decimals)) => (whole, Some(decimals)),
        None => (mantissa, None),
    };
    digits(whole)
        && decimals.is_none_or(digits)
        && exponent.is_none_or(|e| digits(e.strip_prefix(['+', '-']).unwrap_or(e)))
}

/// A value written in place of its parameter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilledSpot {
    /// Char offset in the statement sent.
    at: usize,
    /// Chars of the value there, and of the parameter it replaced.
    sent: usize,
    written: usize,
}

/// `sql` with the literal `value` gives for each of its parameters, and where they are.
/// A parameter without a value stays as written.
pub fn fill_parameters(
    syntax: &SqlSyntax,
    sql: &str,
    value: impl Fn(&str) -> Option<String>,
) -> (String, Vec<FilledSpot>) {
    let mut out = String::with_capacity(sql.len());
    let mut chars = 0;
    let mut from = 0;
    let mut spots = Vec::new();
    for parameter in parameters(syntax, sql) {
        let Some(mut literal) = value(&parameter.name) else {
            continue;
        };
        let before = &sql[from..parameter.at.start];
        out.push_str(before);
        chars += before.chars().count();
        // `a-:n` with -5 would start a comment.
        if literal.starts_with('-') && out.ends_with('-') {
            literal.insert(0, ' ');
        }
        let spot = FilledSpot {
            at: chars,
            sent: literal.chars().count(),
            written: sql[parameter.at.clone()].chars().count(),
        };
        out.push_str(&literal);
        chars += spot.sent;
        spots.push(spot);
        from = parameter.at.end;
    }
    out.push_str(&sql[from..]);
    (out, spots)
}

/// Where char `position` of the statement sent is in the one written: a place inside a
/// value is its parameter's.
pub fn written_position(spots: &[FilledSpot], position: usize) -> usize {
    let (mut sent, mut written) = (0, 0);
    for spot in spots {
        if position < spot.at {
            break;
        }
        if position < spot.at + spot.sent {
            return spot.at - sent + written;
        }
        sent += spot.sent;
        written += spot.written;
    }
    position - sent + written
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Ansi;
    impl Dialect for Ansi {
        fn quote_ident(&self, ident: &str) -> String {
            format!("\"{ident}\"")
        }
        fn select_all(&self, _node: &crate::Node, _limit: Option<usize>) -> Option<String> {
            None
        }
    }

    fn postgres() -> SqlSyntax {
        SqlSyntax {
            dollar_quotes: true,
            ..(*SqlSyntax::ansi()).clone()
        }
    }

    fn names(sql: &str) -> Vec<String> {
        parameters(&postgres(), sql)
            .into_iter()
            .map(|p| p.name)
            .collect()
    }

    #[test]
    fn parameters_are_names_after_a_colon_of_their_own() {
        assert_eq!(
            names("SELECT :a, b FROM t WHERE id=:id AND x >= :a AND (:città)"),
            ["a", "id", "a", "città"]
        );
        for sql in [
            "SELECT '1'::int, x::text, a[1:n], a[:n], doc:field.x",
            "SELECT ':a', \":b\", $$ :c $$ -- :d",
            "SELECT /* :a */ 1, '10:30'",
            "SELECT json_object('k':v)",
            "UPDATE t SET @x := 1",
            "CREATE TRIGGER g BEFORE INSERT ON t BEGIN :new.id := 1; END",
        ] {
            assert_eq!(names(sql), [""; 0], "{sql}");
        }
    }

    #[test]
    fn a_value_is_text_unless_it_can_only_be_a_number() {
        let kind = |text: &str| {
            ParameterValue {
                text: text.into(),
                chosen: None,
            }
            .kind()
        };
        for n in ["0", "12", "-3", "4.50", "0.5"] {
            assert_eq!(kind(n), ParameterKind::Number, "{n}");
        }
        for t in ["", "007", "-", "1.", ".5", "1,5", "2026-01-01", " 1", "+39"] {
            assert_eq!(kind(t), ParameterKind::Text, "{t}");
        }
    }

    #[test]
    fn a_literal_follows_its_kind() {
        let literal = |text: &str, kind| {
            ParameterValue {
                text: text.into(),
                chosen: Some(kind),
            }
            .literal(&Ansi)
        };
        assert_eq!(
            literal("O'Hara ", ParameterKind::Text),
            Ok("'O''Hara '".into())
        );
        assert_eq!(literal("", ParameterKind::Text), Ok("''".into()));
        assert_eq!(literal("5", ParameterKind::Text), Ok("'5'".into()));
        assert_eq!(literal(" 1e3 ", ParameterKind::Number), Ok("1e3".into()));
        assert_eq!(literal("1; x", ParameterKind::Number), Err("Not a number"));
        assert_eq!(literal("x", ParameterKind::Null), Ok("NULL".into()));
        assert_eq!(literal("1, 2", ParameterKind::Sql), Ok("1, 2".into()));
        assert!(literal(" ", ParameterKind::Sql).is_err());
    }

    #[test]
    fn a_filled_statement_keeps_the_places_of_the_written_one() {
        let sql = "SELECT 'è', a-:n FROM t WHERE x = :name AND bad";
        let (sent, spots) = fill_parameters(&postgres(), sql, |name| {
            Some(if name == "n" { "-5" } else { "'Zoë Ann'" }.to_string())
        });
        assert_eq!(sent, "SELECT 'è', a- -5 FROM t WHERE x = 'Zoë Ann' AND bad");
        let place = |text: &str, part: &str| text[..text.find(part).unwrap()].chars().count();
        for part in ["SELECT", "a-", "FROM", "x =", "AND", "bad"] {
            assert_eq!(
                written_position(&spots, place(&sent, part)),
                place(sql, part),
                "{part}"
            );
        }
        assert_eq!(
            written_position(&spots, place(&sent, "Ann")),
            place(sql, ":name")
        );
        // Without a value it stays.
        let (same, spots) = fill_parameters(&postgres(), sql, |_| None);
        assert_eq!((same.as_str(), spots.len()), (sql, 0));
    }
}
