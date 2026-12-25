//! "Generate SQL" templates for an object (explorer menu and object editor toolbar).
//! Values are `/* <column> */ NULL`, so a template runs as is and shows what goes where.

use crate::driver::Dialect;
use crate::error::{DriverError, ErrorKind};
use crate::schema::{ColumnDef, ObjectDef, ObjectKind, RoutineDef, TableDef};
use crate::schema_change::SchemaChange;
use crate::table::TableRef;

/// A kind of statement the "Generate SQL" menu produces for an object.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SqlTemplate {
    /// A `SELECT` of the object's columns.
    Select,
    /// An `INSERT` with a value per column.
    Insert,
    /// An `UPDATE` setting every column.
    Update,
    /// A `DELETE` filtered by the key.
    Delete,
    /// The DDL that creates the object.
    Create,
    /// The statement that drops the object.
    Drop,
    /// The `CALL` of a procedure.
    Call,
}

/// `name` inside a block comment; a `*/` in it would end the comment early.
fn comment(name: &str) -> String {
    format!("/* {} */", name.replace("*/", "* /"))
}

fn value(name: &str) -> String {
    format!("{} NULL", comment(name))
}

fn unsupported(template: SqlTemplate, kind: ObjectKind) -> DriverError {
    DriverError::new(
        ErrorKind::Unsupported,
        format!(
            "no {template:?} template for a {}",
            kind.keyword().to_lowercase()
        ),
    )
}

/// The longest list written on one line.
const MAX_LINE: usize = 100;

/// `items` after `open` and before `close`: on one line, or one per line when that is long.
fn list(open: &str, items: &[String], close: &str) -> String {
    let line = items.join(", ");
    if line.chars().count() <= MAX_LINE {
        let gap = if open.ends_with('(') { "" } else { " " };
        return format!("{open}{gap}{line}{close}");
    }
    let end = if close.is_empty() { "" } else { "\n" };
    format!("{open}\n    {}{end}{close}", items.join(",\n    "))
}

/// The database gives the column its number: an identity, or a sequence's next value.
fn numbered(c: &ColumnDef) -> bool {
    c.identity.is_some()
        || c.default
            .as_deref()
            .is_some_and(|d| d.trim_start().to_ascii_lowercase().starts_with("nextval("))
}

/// A relation's name, columns and row key.
struct Relation<'a> {
    name: &'a TableRef,
    columns: Vec<String>,
    /// The columns a value can be written to.
    writable: Vec<String>,
    /// Those an INSERT names: the ones the database numbers are left to it.
    inserted: Vec<String>,
    key: Option<Vec<String>>,
}

fn table_relation(t: &TableDef) -> Relation<'_> {
    Relation {
        name: &t.table,
        columns: t.columns.iter().map(|c| c.name.clone()).collect(),
        writable: t
            .columns
            .iter()
            .filter(|c| c.generated.is_none())
            .filter(|c| c.identity != Some(crate::schema::Identity::Always))
            .map(|c| c.name.clone())
            .collect(),
        inserted: t
            .columns
            .iter()
            .filter(|c| c.generated.is_none() && !numbered(c))
            .map(|c| c.name.clone())
            .collect(),
        key: t.row_key(),
    }
}

/// The `WHERE` of an UPDATE or DELETE: the row key, or a condition that matches nothing.
fn key_condition(rel: &Relation, d: &dyn Dialect) -> String {
    match &rel.key {
        Some(key) => key
            .iter()
            .map(|k| format!("{} = {}", d.quote_ident(k), value(k)))
            .collect::<Vec<_>>()
            .join(" AND "),
        None => "1 = 0 /* no key: write the condition */".to_string(),
    }
}

/// The statement that drops `def`, with `IF EXISTS` where the dialect has it (indexes drop
/// without it: MySQL has none).
fn drop_sql(def: &ObjectDef, d: &dyn Dialect) -> Result<String, DriverError> {
    let generator = d
        .ddl_gen()
        .ok_or_else(|| unsupported(SqlTemplate::Drop, def.kind()))?;
    let object = def.object_ref();
    let kind = object.kind;
    let statements = generator.ddl(&[SchemaChange::Drop {
        object,
        cascade: false,
    }])?;
    let mut sql = statements.join(";\n");
    let prefix = format!("DROP {} ", kind.keyword());
    if kind != ObjectKind::Index
        && generator.drops_if_exists()
        && sql.starts_with(&prefix)
        && !sql[prefix.len()..].starts_with("IF EXISTS")
    {
        sql.insert_str(prefix.len(), "IF EXISTS ");
    }
    Ok(format!("{sql};"))
}

/// The arguments of a declaration, split at the commas between them.
fn split_arguments(text: &str) -> Vec<&str> {
    let (mut depth, mut quote, mut start) = (0usize, None, 0);
    let mut out = Vec::new();
    for (i, c) in text.char_indices() {
        match (quote, c) {
            (Some(q), _) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '\'' | '"' | '`') => quote = Some(c),
            (None, '(' | '[') => depth += 1,
            (None, ')' | ']') => depth = depth.saturating_sub(1),
            (None, ',') if depth == 0 => {
                out.push(text[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(text[start..].trim());
    out.retain(|a| !a.is_empty());
    out
}

/// The statement that runs `routine`, with a `NULL` for each argument.
fn call_sql(
    template: SqlTemplate,
    routine: &RoutineDef,
    d: &dyn Dialect,
) -> Result<String, DriverError> {
    let function = match (template, routine.kind) {
        (SqlTemplate::Select, ObjectKind::Function) => true,
        (SqlTemplate::Call, ObjectKind::Procedure) => false,
        _ => return Err(unsupported(template, routine.kind)),
    };
    let returns = routine.returns.as_deref().unwrap_or("").trim();
    if function && returns.eq_ignore_ascii_case("trigger") {
        return Err(DriverError::new(
            ErrorKind::Unsupported,
            "a trigger function runs through its triggers",
        ));
    }
    let name = d.qualified(&TableRef {
        database: None,
        schema: routine.schema.clone(),
        name: routine.name.clone(),
    });
    let arguments: Vec<String> = split_arguments(&routine.arguments)
        .into_iter()
        .filter_map(|argument| {
            let mut words = argument.split_whitespace();
            let mode = words.next().unwrap_or("").to_ascii_uppercase();
            if !matches!(mode.as_str(), "OUT" | "INOUT") {
                return Some(value(argument));
            }
            if function {
                // Part of what it returns.
                return (mode == "INOUT").then(|| value(argument));
            }
            let variable = words.next().and_then(|name| d.output_variable(name));
            Some(match variable {
                Some(variable) => format!("{} {variable}", comment(argument)),
                None => value(argument),
            })
        })
        .collect();
    let call = list(&format!("{name}("), &arguments, ")");
    let upper = returns.to_ascii_uppercase();
    Ok(if !function {
        format!("CALL {call};")
    } else if upper.starts_with("SETOF ") || upper.starts_with("TABLE") {
        format!("SELECT *\nFROM {call};")
    } else {
        format!("SELECT {call};")
    })
}

/// The SQL of `template` for the object `def` in `dialect`; fails when the object kind or the dialect has no such template.
pub fn generate_sql(
    template: SqlTemplate,
    def: &ObjectDef,
    dialect: &dyn Dialect,
) -> Result<String, DriverError> {
    let d = dialect;
    match template {
        SqlTemplate::Create => {
            let generator = d
                .ddl_gen()
                .ok_or_else(|| unsupported(template, def.kind()))?;
            return generator.create_ddl(def);
        }
        SqlTemplate::Drop => return drop_sql(def, d),
        _ => {}
    }
    if let ObjectDef::Routine(routine) = def {
        return call_sql(template, routine, d);
    }
    let rel = match def {
        ObjectDef::Table(t) => table_relation(t),
        ObjectDef::View(v) if !v.materialized || template == SqlTemplate::Select => Relation {
            name: &v.view,
            columns: v.columns.clone(),
            writable: v.columns.clone(),
            inserted: v.columns.clone(),
            key: None,
        },
        _ => return Err(unsupported(template, def.kind())),
    };
    let name = d.qualified(rel.name);
    let quoted = |cols: &[String]| cols.iter().map(|c| d.quote_ident(c)).collect::<Vec<_>>();
    Ok(match template {
        SqlTemplate::Select => {
            let cols = if rel.columns.is_empty() {
                vec!["*".to_string()]
            } else {
                quoted(&rel.columns)
            };
            format!("{}\nFROM {name};", list("SELECT", &cols, ""))
        }
        SqlTemplate::Insert if rel.inserted.is_empty() => {
            let column = match def {
                ObjectDef::Table(t) => t.columns.iter().find(|c| c.generated.is_none()),
                _ => None,
            };
            let sql = match column {
                Some(column) => d.insert_defaults_with_column_sql(&name, &column.name),
                None => d.insert_defaults_sql(&name),
            };
            format!("{sql};")
        }
        SqlTemplate::Insert => {
            let values: Vec<String> = rel.inserted.iter().map(|c| value(c)).collect();
            format!(
                "{}\n{};",
                list(
                    &format!("INSERT INTO {name} ("),
                    &quoted(&rel.inserted),
                    ")"
                ),
                list("VALUES (", &values, ")")
            )
        }
        SqlTemplate::Update => {
            let key = rel.key.clone().unwrap_or_default();
            let mut set: Vec<String> = rel
                .writable
                .iter()
                .filter(|c| !key.contains(c))
                .map(|c| format!("{} = {}", d.quote_ident(c), value(c)))
                .collect();
            if set.is_empty() {
                // Every writable column is part of the key: a no-op assignment keeps it
                // valid. With no writable column and no key there is nothing to update.
                if key.is_empty() {
                    return Err(DriverError::new(
                        ErrorKind::Unsupported,
                        format!("no column of {} can be updated", name),
                    ));
                }
                set = key
                    .iter()
                    .map(|k| format!("{0} = {0}", d.quote_ident(k)))
                    .collect();
            }
            format!(
                "UPDATE {name}\n{}\nWHERE {};",
                list("SET", &set, ""),
                key_condition(&rel, d)
            )
        }
        SqlTemplate::Delete => format!("DELETE FROM {name}\nWHERE {};", key_condition(&rel, d)),
        SqlTemplate::Call => return Err(unsupported(template, def.kind())),
        SqlTemplate::Create | SqlTemplate::Drop => unreachable!("handled above"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::DdlGen;
    use crate::node::Node;
    use crate::schema::{ConstraintDef, Identity, ViewDef};

    struct Ansi;

    impl Dialect for Ansi {
        fn quote_ident(&self, ident: &str) -> String {
            format!("\"{}\"", ident.replace('"', "\"\""))
        }
        fn select_all(&self, _node: &Node, _limit: Option<usize>) -> Option<String> {
            None
        }
        fn ddl_gen(&self) -> Option<&dyn DdlGen> {
            Some(self)
        }
    }

    impl DdlGen for Ansi {
        fn ddl(&self, changes: &[SchemaChange]) -> Result<Vec<String>, DriverError> {
            Ok(changes
                .iter()
                .map(|c| match c {
                    SchemaChange::Drop { object, .. } => format!(
                        "DROP {} {}",
                        object.kind.keyword(),
                        self.qualified(&object.table_ref())
                    ),
                    other => format!("{other:?}"),
                })
                .collect())
        }
        fn create_ddl(&self, def: &ObjectDef) -> Result<String, DriverError> {
            Ok(format!("CREATE {};", def.kind().keyword()))
        }
    }

    fn col(name: &str, nullable: bool) -> ColumnDef {
        ColumnDef {
            name: name.into(),
            type_name: "text".into(),
            nullable,
            ..Default::default()
        }
    }

    fn users() -> TableDef {
        let mut t = TableDef::new(TableRef {
            database: None,
            schema: Some("public".into()),
            name: "users".into(),
        });
        t.columns = vec![
            ColumnDef {
                identity: Some(Identity::ByDefault),
                ..col("id", false)
            },
            col("name", false),
            col("e*/mail", true),
        ];
        t.constraints.push(ConstraintDef::PrimaryKey {
            name: None,
            columns: vec!["id".into()],
        });
        t
    }

    #[test]
    fn generate_templates() {
        let def = ObjectDef::Table(users());
        let sql = |t| generate_sql(t, &def, &Ansi).unwrap();
        assert_eq!(
            sql(SqlTemplate::Select),
            "SELECT \"id\", \"name\", \"e*/mail\"\nFROM \"public\".\"users\";"
        );
        assert_eq!(
            sql(SqlTemplate::Insert),
            "INSERT INTO \"public\".\"users\" (\"name\", \"e*/mail\")\n\
             VALUES (/* name */ NULL, /* e* /mail */ NULL);"
        );
        assert_eq!(
            sql(SqlTemplate::Update),
            "UPDATE \"public\".\"users\"\n\
             SET \"name\" = /* name */ NULL, \"e*/mail\" = /* e* /mail */ NULL\n\
             WHERE \"id\" = /* id */ NULL;"
        );
        assert_eq!(
            sql(SqlTemplate::Delete),
            "DELETE FROM \"public\".\"users\"\nWHERE \"id\" = /* id */ NULL;"
        );
        assert_eq!(sql(SqlTemplate::Create), "CREATE TABLE;");
        assert_eq!(
            sql(SqlTemplate::Drop),
            "DROP TABLE IF EXISTS \"public\".\"users\";"
        );
    }

    #[test]
    fn long_lists_take_a_line_per_item() {
        let mut t = users();
        t.columns[0].identity = None;
        t.columns[0].default = Some("nextval('users_id_seq'::regclass)".into());
        let long = ["a".repeat(60), "b".repeat(60)];
        t.columns.truncate(1);
        t.columns.extend(long.iter().map(|name| col(name, true)));
        let def = ObjectDef::Table(t);
        let [a, b] = long;
        let sql = |t| generate_sql(t, &def, &Ansi).unwrap();
        assert_eq!(
            sql(SqlTemplate::Select),
            format!("SELECT\n    \"id\",\n    \"{a}\",\n    \"{b}\"\nFROM \"public\".\"users\";")
        );
        // The sequence numbers the row.
        assert_eq!(
            sql(SqlTemplate::Insert),
            format!(
                "INSERT INTO \"public\".\"users\" (\n    \"{a}\",\n    \"{b}\"\n)\n\
                 VALUES (\n    /* {a} */ NULL,\n    /* {b} */ NULL\n);"
            )
        );
        assert_eq!(
            sql(SqlTemplate::Update),
            format!(
                "UPDATE \"public\".\"users\"\nSET\n    \"{a}\" = /* {a} */ NULL,\n    \
                 \"{b}\" = /* {b} */ NULL\nWHERE \"id\" = /* id */ NULL;"
            )
        );
    }

    #[test]
    fn update_template_when_every_column_is_key() {
        let mut t = users();
        t.columns.truncate(1);
        let def = ObjectDef::Table(t);
        assert_eq!(
            generate_sql(SqlTemplate::Update, &def, &Ansi).unwrap(),
            "UPDATE \"public\".\"users\"\nSET \"id\" = \"id\"\nWHERE \"id\" = /* id */ NULL;"
        );
    }

    #[test]
    fn update_template_fails_when_nothing_can_be_set() {
        let mut t = users();
        t.columns.truncate(1);
        t.columns[0].identity = Some(Identity::Always);
        t.constraints.clear();
        let err = generate_sql(SqlTemplate::Update, &ObjectDef::Table(t), &Ansi).unwrap_err();
        assert!(err.to_string().contains("no column"), "{err}");
    }

    #[test]
    fn insert_template_with_no_writable_column_inserts_defaults() {
        // A table whose only column is an identity or generated one has no column an
        // INSERT may name: `INSERT INTO t () VALUES ()` is not valid everywhere.
        let mut t = users();
        t.columns.truncate(1);
        t.columns[0].identity = Some(Identity::Always);
        t.constraints.clear();
        assert_eq!(
            generate_sql(SqlTemplate::Insert, &ObjectDef::Table(t), &Ansi).unwrap(),
            "INSERT INTO \"public\".\"users\" DEFAULT VALUES;"
        );
    }

    #[test]
    fn templates_skip_generated_columns_and_need_a_key() {
        let mut t = users();
        t.columns[0].identity = Some(Identity::Always);
        t.columns.push(ColumnDef {
            generated: Some("upper(name)".into()),
            ..col("shout", true)
        });
        t.constraints.clear();
        let def = ObjectDef::Table(t);
        assert_eq!(
            generate_sql(SqlTemplate::Insert, &def, &Ansi).unwrap(),
            "INSERT INTO \"public\".\"users\" (\"name\", \"e*/mail\")\n\
             VALUES (/* name */ NULL, /* e* /mail */ NULL);"
        );
        assert_eq!(
            generate_sql(SqlTemplate::Delete, &def, &Ansi).unwrap(),
            "DELETE FROM \"public\".\"users\"\nWHERE 1 = 0 /* no key: write the condition */;"
        );
        let view = ObjectDef::View(ViewDef {
            view: TableRef {
                database: None,
                schema: None,
                name: "v".into(),
            },
            query: "SELECT 1 AS a".into(),
            materialized: true,
            columns: vec!["a".into()],
            comment: None,
            options: Vec::new(),
            indexes: Vec::new(),
        });
        assert_eq!(
            generate_sql(SqlTemplate::Select, &view, &Ansi).unwrap(),
            "SELECT \"a\"\nFROM \"v\";"
        );
        let err = generate_sql(SqlTemplate::Insert, &view, &Ansi).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Unsupported);
    }

    #[test]
    fn a_routine_is_called_with_its_arguments() {
        let routine = |kind, arguments: &str, returns: Option<&str>| {
            ObjectDef::Routine(crate::schema::RoutineDef {
                schema: Some("s".into()),
                name: "f".into(),
                kind,
                arguments: arguments.into(),
                identity_arguments: None,
                returns: returns.map(String::from),
                language: None,
                body: String::new(),
                options: Vec::new(),
            })
        };
        let select = |arguments: &str, returns: &str| {
            let def = routine(ObjectKind::Function, arguments, Some(returns));
            generate_sql(SqlTemplate::Select, &def, &Ansi).map_err(|e| e.message)
        };
        assert_eq!(select("", "integer").unwrap(), "SELECT \"s\".\"f\"();");
        assert_eq!(
            select(
                "a numeric(10,2), b text DEFAULT 'x,y', OUT c integer",
                "integer"
            )
            .unwrap(),
            "SELECT \"s\".\"f\"(/* a numeric(10,2) */ NULL, /* b text DEFAULT 'x,y' */ NULL);"
        );
        for rows in ["SETOF integer", "TABLE(a integer)"] {
            assert_eq!(
                select("", rows).unwrap(),
                "SELECT *\nFROM \"s\".\"f\"();",
                "{rows}"
            );
        }
        assert_eq!(
            select("", "trigger").unwrap_err(),
            "a trigger function runs through its triggers"
        );
        let call = routine(ObjectKind::Procedure, "IN a int, OUT b int", None);
        assert_eq!(
            generate_sql(SqlTemplate::Call, &call, &Ansi).unwrap(),
            "CALL \"s\".\"f\"(/* IN a int */ NULL, /* OUT b int */ NULL);"
        );
    }
}
