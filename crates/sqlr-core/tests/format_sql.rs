use sqlr_core::{FormatOptions, LexState, SqlSyntax, TokenKind, format_sql, try_format_sql};
fn tokens(syntax: &SqlSyntax, text: &str) -> Vec<(TokenKind, String)> {
    let mut ts = vec![];
    syntax.lex(text, LexState::Normal, &mut ts);
    ts.into_iter()
        .map(|t| {
            (
                t.kind,
                if t.kind == TokenKind::Keyword {
                    text[t.start..t.end].to_ascii_uppercase()
                } else {
                    text[t.start..t.end].to_string()
                },
            )
        })
        .collect()
}
#[test]
fn formatter_corpus() {
    assert_eq!(
        format_sql(
            &SqlSyntax::ansi(),
            "select a,b from t where a=1",
            &FormatOptions::default()
        ),
        "SELECT a, b\nFROM t\nWHERE a = 1"
    );
}
#[test]
fn formatter_preserves_tokens_corpus() {
    let mut syntax = (*SqlSyntax::ansi()).clone();
    syntax.dollar_quotes = true;
    syntax.hash_comments = true;
    for sql in [
        "select 'a  b',\"MiX\" from t -- comment\nwhere a!=2;",
        "select $$begin; end$$, $body$x\ny$body$;",
        "select 1 # hello\nfrom t",
        "select /*a*/foo/*b*/(x), a::int from t",
        "select 1e-2, :p, ? from t",
        "select ((((((((((((((((((((((((((((((((((((((((((((((((((1))))))))))))))))))))))))))))))))))))))))))))))))))",
    ] {
        let f = format_sql(&syntax, sql, &FormatOptions::default());
        assert_eq!(tokens(&syntax, sql), tokens(&syntax, &f), "{sql} => {f}");
        assert_eq!(
            format_sql(&syntax, &f, &FormatOptions::default()),
            f,
            "idempotent: {sql}"
        );
    }
}
#[test]
fn formatter_idempotent() {
    let sql = "select a,b from t where x in (select x from y) and a > 1;select 2";
    let s = SqlSyntax::ansi();
    let opts = FormatOptions::default();
    let f = format_sql(&s, sql, &opts);
    assert_eq!(format_sql(&s, &f, &opts), f);
}
#[test]
fn formatter_large_statement_time() {
    let text = format!("select '{}' from t", "x".repeat(1_000_000));
    let start = std::time::Instant::now();
    let out = format_sql(&SqlSyntax::ansi(), &text, &FormatOptions::default());
    assert!(out.contains(&"x".repeat(1_000_000)));
    if !cfg!(debug_assertions) {
        assert!(start.elapsed() < std::time::Duration::from_millis(200));
    }
}

#[test]
fn formatter_preserves_semantically_significant_string_boundaries() {
    let syntax = SqlSyntax::ansi();
    let options = FormatOptions::default();
    let f = format_sql(&syntax, "select 'hello'\n'world'", &options);
    assert!(
        f.contains("'hello'\n'world'"),
        "PostgreSQL concatenates strings separated by a newline: {f}"
    );
    let f = format_sql(&syntax, "select 'hello'\n/* c */ 'world'", &options);
    assert!(
        f.contains("\n'world'"),
        "a comment between two literals must not remove their newline: {f}"
    );
    let f = format_sql(&syntax, "select U&'d\\0061t'", &options);
    assert!(
        f.contains("U&'d\\0061t'"),
        "Unicode string prefix must stay attached: {f}"
    );
}

#[test]
fn formatter_preserves_adjacent_dialect_lexemes() {
    let output = format_sql(
        &SqlSyntax::ansi(),
        "select 0xFF, ?1, @name, data ?| array['x'], U&\"d\\0061t\" from t",
        &FormatOptions::default(),
    );
    for lexeme in ["0xFF", "?1", "@name", "?|", "U&\"d\\0061t\""] {
        assert!(
            output.contains(lexeme),
            "lost adjacent dialect lexeme {lexeme}: {output}"
        );
    }
}

#[test]
fn a_sign_stays_with_its_number() {
    let s = SqlSyntax::ansi();
    for (sql, expected) in [
        (
            "select -1, +2, (-3), a = -4, a - -5",
            "SELECT -1, +2, (-3), a = -4, a - -5",
        ),
        ("select a-1, a -1, f(x)-1", "SELECT a - 1, a - 1, f(x) - 1"),
    ] {
        assert_eq!(format_sql(&s, sql, &FormatOptions::default()), expected);
    }
}
#[test]
fn formatter_spacing_and_line_breaks() {
    let options = FormatOptions::default();
    for (sql, expected) in [
        // A string after an operator or a comma is spaced like any other operand.
        (
            "select a from t where v='x' and w in ('a','b')",
            "SELECT a\nFROM t\nWHERE v = 'x'\nAND w IN ('a', 'b')",
        ),
        // The words of one join, of a DELETE and of a foreign key action stay together.
        (
            "select 1 from a left outer join b on x full join c on y cross join d",
            "SELECT 1\nFROM a\nLEFT OUTER JOIN b ON x\nFULL JOIN c ON y\nCROSS JOIN d",
        ),
        ("delete from t where a=1", "DELETE FROM t\nWHERE a = 1"),
        // `OR REPLACE` and a trigger's events are no conditions.
        (
            "create or REPLACE view v as select 1 where a or b",
            "CREATE OR REPLACE VIEW v AS\nSELECT 1\nWHERE a\nOR b",
        ),
        (
            "create TRIGGER x BEFORE insert or update or delete on t",
            "CREATE TRIGGER x BEFORE INSERT OR UPDATE OR DELETE ON t",
        ),
        (
            "alter table t add foreign key (a) references b on delete set null",
            "ALTER TABLE t ADD FOREIGN KEY (a) REFERENCES b ON DELETE SET NULL",
        ),
        // Only a query inside parentheses is broken into its clauses.
        (
            "select extract(year from d), sum(x) over (partition by a order by b) from t",
            "SELECT extract(year FROM d), sum(x) over (partition BY a ORDER BY b)\nFROM t",
        ),
        (
            "select 1 where a is distinct from b",
            "SELECT 1\nWHERE a IS DISTINCT FROM b",
        ),
        (
            "select 1 where a between 1 and 2 and b = 3",
            "SELECT 1\nWHERE a BETWEEN 1 AND 2\nAND b = 3",
        ),
    ] {
        let f = format_sql(&SqlSyntax::ansi(), sql, &options);
        assert_eq!(f, expected);
        assert_eq!(
            format_sql(&SqlSyntax::ansi(), &f, &options),
            f,
            "idempotent"
        );
    }
}

#[test]
fn formatter_keeps_comments_where_they_were() {
    let options = FormatOptions::default();
    for (sql, expected) in [
        ("select 1; -- one\nselect 2", "SELECT 1; -- one\n\nSELECT 2"),
        (
            "select a, -- the a\n-- about b\nb from t",
            "SELECT a, -- the a\n-- about b\nb\nFROM t",
        ),
        ("select a\n-- about b\n, b", "SELECT a\n-- about b\n, b"),
        (
            "select 1;\n-- two\nselect 2",
            "SELECT 1;\n\n-- two\nSELECT 2",
        ),
    ] {
        let f = format_sql(&SqlSyntax::ansi(), sql, &options);
        assert_eq!(f, expected);
        assert_eq!(
            format_sql(&SqlSyntax::ansi(), &f, &options),
            f,
            "idempotent"
        );
    }
}

/// `name`, `type` and the like are keywords and usual names of columns: where a name is
/// expected they keep their case, which some servers tell apart.
#[test]
fn formatter_leaves_names_that_are_keywords() {
    let mut syntax = (*SqlSyntax::ansi()).clone();
    syntax.keywords.extend(["NAME", "TYPE", "DATE"]);
    syntax.keywords.sort_unstable();
    syntax
        .reserved
        .retain(|w| !["NAME", "TYPE", "DATE"].contains(w));
    let options = FormatOptions::default();
    for (sql, expected) in [
        (
            "select b.name, name, b.Type from b",
            "SELECT b.name, name, b.Type\nFROM b",
        ),
        (
            "update t set name='x' where name=1 order by name",
            "UPDATE t\nSET name = 'x'\nWHERE name = 1\nORDER BY name",
        ),
        (
            "select x as name, date '2020-01-01'",
            "SELECT x AS name, DATE '2020-01-01'",
        ),
        (
            "select a.select, b.from from a",
            "SELECT a.select, b.from\nFROM a",
        ),
    ] {
        assert_eq!(format_sql(&syntax, sql, &options), expected);
    }
}

#[test]
fn an_unfinished_text_is_not_formatted() {
    let s = SqlSyntax::ansi();
    assert_eq!(
        try_format_sql(&s, "select 'a", &FormatOptions::default()),
        None
    );
    assert_eq!(
        try_format_sql(&s, "select 1 /* a", &FormatOptions::default()),
        None
    );
    assert!(try_format_sql(&s, "select 1", &FormatOptions::default()).is_some());
}

/// An empty line ends a statement as a `;` does: without it two statements would be sent as
/// one.
#[test]
fn formatting_keeps_the_statements_apart() {
    for blank_line_between_statements in [true, false] {
        let options = FormatOptions {
            blank_line_between_statements,
            ..FormatOptions::default()
        };
        let apart = if blank_line_between_statements {
            "SELECT 1;\n\nSELECT 2"
        } else {
            "SELECT 1;\nSELECT 2"
        };
        for (sql, expected) in [
            ("select 1;\n\n\nselect 2", apart),
            ("select 1\n\n\nselect 2", "SELECT 1\n\nSELECT 2"),
            (
                "select 1\n\n-- two\nupdate t set a=1",
                "SELECT 1\n\n-- two\nUPDATE t\nSET a = 1",
            ),
            // In parentheses it ends nothing.
            ("select f(1,\n\n2)", "SELECT f(1, 2)"),
        ] {
            let f = format_sql(&SqlSyntax::ansi(), sql, &options);
            assert_eq!(f, expected);
            assert_eq!(
                format_sql(&SqlSyntax::ansi(), &f, &options),
                f,
                "idempotent"
            );
        }
    }
}

#[test]
fn lines_that_are_no_sql_stay_lines() {
    let options = FormatOptions::default();
    let mut syntax = (*SqlSyntax::ansi()).clone();
    syntax.batch_line = Some(sqlr_core::BatchLine::Go);
    assert_eq!(
        format_sql(&syntax, "select 1\ngo 2\nselect go from t\nGO", &options),
        "SELECT 1\ngo 2\nSELECT go\nFROM t\nGO"
    );
    syntax.batch_line = Some(sqlr_core::BatchLine::Slash);
    assert_eq!(
        format_sql(&syntax, "begin p; end;\n/\nselect 1/2 from t", &options),
        "begin p;\n\nEND;\n/\nSELECT 1 / 2\nFROM t"
    );
    let program = "create procedure p() begin select 1; end //";
    assert_eq!(
        format_sql(
            &SqlSyntax::ansi(),
            &format!("select 1;\nDELIMITER //\n{program}\ndelimiter ;\nselect 2"),
            &options
        ),
        format!("SELECT 1;\nDELIMITER //\n{program}\ndelimiter ;\nSELECT 2")
    );
}

#[test]
fn no_line_grows_past_the_limit_at_a_comma() {
    let sql = "select first_name, last_name, created_at, coalesce(city, 'x', 'y') as c, d from t";
    for (comma_first, expected) in [
        (
            false,
            "SELECT first_name, last_name,\ncreated_at,\ncoalesce(city, 'x', 'y') AS c,\nd\nFROM t",
        ),
        (
            true,
            "SELECT first_name, last_name\n, created_at\n, coalesce(city, 'x', 'y') AS c\n, d\nFROM t",
        ),
    ] {
        let options = FormatOptions {
            max_line: 31,
            comma_first,
            ..FormatOptions::default()
        };
        let f = format_sql(&SqlSyntax::ansi(), sql, &options);
        assert_eq!(f, expected);
        assert!(f.lines().all(|l| l.len() <= 31), "{f}");
        assert_eq!(
            format_sql(&SqlSyntax::ansi(), &f, &options),
            f,
            "idempotent"
        );
    }
}
