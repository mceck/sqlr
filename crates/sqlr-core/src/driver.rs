//! Driver traits implemented by database backends.

use std::borrow::Cow;
use std::sync::Arc;

use crate::admin::Admin;
use crate::catalog::SchemaCatalog;
use crate::chunk::{ColumnMeta, ResultChunk};
use crate::config::{ConnectionConfig, Secrets};
use crate::error::{DriverError, ErrorKind};
use crate::manifest::DriverManifest;
use crate::node::{Node, NodePath};
use crate::schema::{ObjectDef, ObjectRef, TableDef};
use crate::schema_change::{SchemaChange, diff_table};
use crate::syntax::{LexState, SqlSyntax, TokenKind};
use crate::table::{TableInfo, TableRef};
use crate::value::Value;

/// What the server reports about itself.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ServerInfo {
    /// The product name.
    pub product: String,
    /// The server version.
    pub version: String,
}

/// A database driver: describes itself with a manifest and opens connections.
#[async_trait::async_trait]
pub trait Driver: Send + Sync {
    /// The driver's manifest: its family, capabilities and connection fields.
    fn manifest(&self) -> &DriverManifest;
    /// Opens a connection for the saved `cfg`, with the secrets entered or read from the vault.
    async fn connect(
        &self,
        cfg: &ConnectionConfig,
        secrets: &Secrets,
    ) -> Result<Arc<dyn Connection>, DriverError>;
    /// Dialect data (syntax, default schemas) for editors and autocomplete.
    fn dialect(&self) -> Option<Arc<dyn Dialect>> {
        None
    }
    /// Dialect defaults for a saved connection, available before any network work.
    /// Drivers with a configured default schema can specialize editor completion here.
    fn dialect_for(&self, _cfg: &ConnectionConfig) -> Option<Arc<dyn Dialect>> {
        self.dialect()
    }
}

/// An open connection to a server, shared by the explorer and the sessions.
#[async_trait::async_trait]
pub trait Connection: Send + Sync {
    /// Checks that the server answers and returns what it reports about itself.
    async fn ping(&self) -> Result<ServerInfo, DriverError>;
    /// The children of the node at `path`.
    async fn browse(&self, path: &NodePath) -> Result<Vec<Node>, DriverError>;
    /// A handle that cancels the running statement and stays valid while the connection is busy.
    fn cancel_handle(&self) -> Arc<dyn CancelHandle>;
    /// The relational family of the connection (SQL); `None` for other families.
    fn relational(&self) -> Option<&dyn RelationalConn> {
        None
    }
    /// The document family (MongoDB, Elasticsearch).
    fn document(&self) -> Option<&dyn crate::document::DocumentConn> {
        None
    }
    /// The key-value family (Redis).
    fn key_value(&self) -> Option<&dyn crate::kv::KeyValueConn> {
        None
    }
    /// The database this connection is attached to, when the driver can browse several.
    fn database_name(&self) -> Option<&str> {
        None
    }
    /// The path whose children are this connection's schemas: the root, or the current
    /// database when the explorer lists databases first.
    fn schema_path(&self) -> NodePath {
        NodePath::root()
    }
    /// The database whose objects `path` belongs to, when it is not this connection's own.
    fn database_for_path(&self, _path: &NodePath) -> Option<String> {
        None
    }
    /// Opens a connection to another database on the same server.
    async fn connect_database(&self, _database: &str) -> Result<Arc<dyn Connection>, DriverError> {
        Err(DriverError::new(
            ErrorKind::Unsupported,
            "multiple databases are not supported",
        ))
    }
}

/// Cancels what a connection is running, from another task.
#[async_trait::async_trait]
pub trait CancelHandle: Send + Sync {
    /// Asks the server to cancel the current statement.
    async fn cancel(&self) -> Result<(), DriverError>;
}

/// What running a statement produced.
pub enum Execution {
    /// A stream of result chunks.
    Rows(Box<dyn RowStream>),
    /// The number of rows a statement changed.
    Affected(u64),
}

/// The relational family of a driver: runs SQL and describes its dialect.
#[async_trait::async_trait]
pub trait RelationalConn: Send + Sync {
    /// Runs `sql` as is.
    async fn execute(&self, sql: &str) -> Result<Execution, DriverError>;
    /// Runs `sql` with `params` bound to its placeholders ([`Dialect::placeholder`]).
    async fn execute_with(&self, _sql: &str, _params: &[Value]) -> Result<Execution, DriverError> {
        Err(DriverError::new(
            ErrorKind::Unsupported,
            "bound parameters are not supported",
        ))
    }
    /// Columns and keys of `table`.
    async fn describe(&self, _table: &TableRef) -> Result<TableInfo, DriverError> {
        Err(DriverError::new(
            ErrorKind::Unsupported,
            "table descriptions are not supported",
        ))
    }
    /// The plan of `sql` (one statement): the dialect's explain statements run on this
    /// connection. With `analyze` the statement runs; a data change is rolled back.
    async fn explain(
        &self,
        sql: &str,
        analyze: bool,
    ) -> Result<crate::plan::PlanTree, DriverError> {
        let dialect = self.dialect();
        let statement = crate::plan::explain_check(&dialect.syntax(), sql)?;
        let spec = dialect.explain_spec(&statement, analyze)?;
        let run = |sql: String| async move {
            let mut rows: Vec<Vec<Value>> = Vec::new();
            if let Execution::Rows(mut stream) = self.execute(&sql).await? {
                while let Some(chunk) = stream.next_chunk(500).await? {
                    for r in 0..chunk.len() {
                        rows.push(
                            (0..chunk.columns().len())
                                .map(|c| Value::from_cell(chunk.cell(r, c)))
                                .collect(),
                        );
                    }
                }
                stream.close().await?;
            }
            Ok::<_, DriverError>(rows)
        };
        let placed = |e, ran: &str| crate::plan::explain_error(e, ran, sql, &statement);
        for before in &spec.before {
            run(before.clone()).await.map_err(|e| placed(e, before))?;
        }
        let rows = run(spec.sql.clone()).await;
        // Whatever the explain did, the transaction around it ends.
        for sql in &spec.after {
            let _ = run(sql.clone()).await;
        }
        spec.parser.parse(&rows.map_err(|e| placed(e, &spec.sql))?)
    }
    /// The SQL that creates the object `node` stands for: its definition loaded through
    /// [`Introspect`] and written by the dialect's [`DdlGen`].
    async fn ddl(&self, node: &Node) -> Result<String, DriverError> {
        let (Some(introspect), Some(generator)) = (self.introspect(), self.dialect().ddl_gen())
        else {
            return Err(DriverError::new(
                ErrorKind::Unsupported,
                "DDL is not supported",
            ));
        };
        let object = self.object_ref(node).ok_or_else(|| {
            DriverError::new(
                ErrorKind::Unsupported,
                format!("no DDL for {:?}", node.path.segments()),
            )
        })?;
        let def = introspect.load_object(&object).await?;
        generator.create_ddl(&def)
    }
    /// The object an explorer node stands for; `None` for nodes that are no object
    /// (folders, columns).
    fn object_ref(&self, _node: &Node) -> Option<ObjectRef> {
        None
    }
    /// What can be edited on this server, when it differs from the driver's manifest: one
    /// driver can serve servers with different objects.
    fn editing(&self) -> Option<crate::ObjectEditing> {
        None
    }
    /// Object definitions, for object editors.
    fn introspect(&self) -> Option<&dyn Introspect> {
        None
    }
    /// Users, roles, sessions, locks, properties and statistics.
    fn admin(&self) -> Option<&dyn Admin> {
        None
    }
    /// Server notices and warnings received since the last call.
    async fn take_notices(&self) -> Vec<String> {
        Vec::new()
    }
    /// Confirms, in the connection's open transaction, that `table` (named by a column
    /// origin of this connection's results) is still the table the origin was read from;
    /// an error when it was renamed or dropped since. Drivers whose origins cannot go stale
    /// keep the default.
    async fn check_origin(&self, _table: &TableRef) -> Result<(), DriverError> {
        Ok(())
    }
    /// The dialect of the connection.
    fn dialect(&self) -> &dyn Dialect;
    /// Tables, views and columns of `schema`, for autocomplete.
    async fn catalog(&self, _schema: &str) -> Result<SchemaCatalog, DriverError> {
        Err(DriverError::new(ErrorKind::Unsupported, "no catalog"))
    }
}

/// The result chunks of one statement, read page by page.
#[async_trait::async_trait]
pub trait RowStream: Send {
    /// The columns of the result.
    fn columns(&self) -> Arc<[ColumnMeta]>;
    /// Next chunk of at most `max_rows` rows; `Ok(None)` once the result is exhausted.
    async fn next_chunk(&mut self, max_rows: usize) -> Result<Option<ResultChunk>, DriverError>;
    /// Moves to the statement's next result (a procedure can return several) once this one
    /// is exhausted; `columns` are then that result's. `false` when it was the last.
    async fn next_result(&mut self) -> Result<bool, DriverError> {
        Ok(false)
    }
    /// Releases server resources (cursor, transaction). Idempotent.
    async fn close(&mut self) -> Result<(), DriverError>;
    /// What the server said since the last call, while the rows were read.
    fn take_notices(&mut self) -> Vec<String> {
        Vec::new()
    }
}

/// How a database writes SQL: quoting, placeholders, transaction statements and syntax.
pub trait Dialect: Send + Sync {
    /// `ident` quoted as one identifier, with embedded quotes doubled.
    fn quote_ident(&self, ident: &str) -> String;
    /// `ident`, written without quotes, as the server keeps it (Oracle: in upper case).
    fn unquoted_ident(&self, ident: &str) -> String {
        ident.to_string()
    }
    /// `SELECT * FROM <object>` (+ ` LIMIT n`) for nodes whose kind opens data; `None` otherwise.
    fn select_all(&self, node: &Node, limit: Option<usize>) -> Option<String>;
    /// The lexical rules of the dialect; ANSI by default.
    fn syntax(&self) -> Arc<SqlSyntax> {
        SqlSyntax::ansi()
    }
    /// Schemas searched when a name is unqualified, in order.
    fn default_schemas(&self) -> Vec<String> {
        Vec::new()
    }
    /// Whether `schema` holds only the server's own objects (PostgreSQL's `pg_catalog` and
    /// `information_schema`), which the object Palette leaves out.
    fn is_system_schema(&self, _schema: &str) -> bool {
        false
    }
    /// Whether the server keeps databases and schemas at the same level (MySQL), so a
    /// database name is also a schema name.
    fn database_is_schema(&self) -> bool {
        false
    }
    /// The placeholder for the `index`-th bound parameter (1-based).
    fn placeholder(&self, _index: usize) -> String {
        "?".to_string()
    }
    /// `table` quoted and qualified by its schema when it has one.
    fn qualified(&self, table: &TableRef) -> String {
        match &table.schema {
            Some(schema) => format!(
                "{}.{}",
                self.quote_ident(schema),
                self.quote_ident(&table.name)
            ),
            None => self.quote_ident(&table.name),
        }
    }
    /// The statement that starts a transaction.
    fn begin_sql(&self) -> &'static str {
        "BEGIN"
    }
    /// A successful BEGIN inside an open transaction increments a nesting counter
    /// (SQL Server). Each COMMIT removes one level; ROLLBACK ends every level.
    fn nested_begin_increments_depth(&self) -> bool {
        false
    }
    /// Whether `SAVEPOINT` with an existing name replaces the old one instead of nesting a
    /// second savepoint with the same name (MySQL, MariaDB, Oracle).
    fn savepoint_names_replace(&self) -> bool {
        false
    }
    /// Whether a successful typed `BEGIN`/`START TRANSACTION` inside an open transaction
    /// commits it first and starts a new one (MySQL, MariaDB).
    fn begin_commits_transaction(&self) -> bool {
        false
    }
    /// Whether the server refused the statement that failed with `error` before running it
    /// (while parsing), so none of what it does before it runs, such as an implicit commit,
    /// happened. The default knows no such errors.
    fn refused_before_running(&self, error: &crate::DriverError) -> bool {
        let _ = error;
        false
    }
    /// What `sql` does to an open transaction before it runs: the default is DDL on a
    /// dialect whose DDL commits, and nothing elsewhere.
    fn transaction_impact(&self, sql: &str) -> crate::TransactionImpact {
        if self.ddl_commits_transaction() && self.syntax().is_schema_change(sql) {
            crate::TransactionImpact::Commits(crate::DDL_COMMITS_NOTE)
        } else {
            crate::TransactionImpact::None
        }
    }
    /// Whether a top-level `SAVEPOINT` starts a transaction by itself (SQLite).
    fn savepoint_starts_transaction(&self) -> bool {
        false
    }
    /// Whether a transaction can have savepoints (not in DuckDB).
    fn has_savepoints(&self) -> bool {
        true
    }
    /// The query that counts the transactions open in the session, on a server that ends one
    /// by itself after some errors (SQL Server); `None` when it is never asked.
    fn open_transactions_sql(&self) -> Option<&'static str> {
        None
    }
    /// A savepoint set outside a transaction is gone at once, so one that cannot be released
    /// tells that none is open: how to ask a server that ends a transaction by itself but
    /// has no query for it (MySQL, after a deadlock).
    fn lost_savepoint_means_no_transaction(&self) -> bool {
        false
    }
    /// The statement that sets the savepoint `name`.
    fn savepoint_sql(&self, name: &str) -> String {
        format!("SAVEPOINT {}", self.quote_ident(name))
    }
    /// The statement that rolls back to the savepoint `name`.
    fn rollback_to_sql(&self, name: &str) -> String {
        format!("ROLLBACK TO SAVEPOINT {}", self.quote_ident(name))
    }
    /// The statement that drops `name` (and the savepoints made after it) without undoing
    /// its work; `None` when the server has no such statement (SQL Server, Oracle), so the
    /// savepoint stays harmless until its transaction ends.
    fn release_savepoint_sql(&self, name: &str) -> Option<String> {
        Some(format!("RELEASE SAVEPOINT {}", self.quote_ident(name)))
    }
    /// The statement that turns the session's read-only mode on or off; `None` when the
    /// server has no such setting.
    fn read_only_sql(&self, _on: bool) -> Option<String> {
        None
    }
    /// An unordered read returns an updated row in another place (PostgreSQL writes a new
    /// version of it, usually after the others).
    fn updates_move_rows(&self) -> bool {
        false
    }
    /// A geometry's bytes start with its SRID, as MySQL's do, instead of being plain WKB.
    fn geometry_srid_first(&self) -> bool {
        false
    }
    /// `sql` re-run sorted by `order` (`(column, descending)`), NULLs last.
    fn wrap_order(&self, sql: &str, order: &[(String, bool)]) -> String {
        let keys: Vec<String> = order
            .iter()
            .map(|(column, desc)| {
                let dir = if *desc { " DESC" } else { "" };
                format!("{}{dir} NULLS LAST", self.quote_ident(column))
            })
            .collect();
        wrap_subquery(&self.syntax(), sql, &keys)
    }
    /// `sql` re-run filtered by the user's `condition`.
    fn wrap_where(&self, sql: &str, condition: &str) -> String {
        format!(
            "SELECT * FROM (\n{}\n) sqlr_q WHERE {}",
            trim_statement_in(&self.syntax(), sql),
            condition.trim()
        )
    }
    /// The server commits an open transaction before running DDL (MySQL).
    fn ddl_commits_transaction(&self) -> bool {
        false
    }
    /// A failed statement aborts the open transaction until it is rolled back (PostgreSQL).
    fn error_aborts_transaction(&self) -> bool {
        false
    }
    /// Whether a statement that starts with `BEGIN` starts a transaction. False for a
    /// dialect where `BEGIN` opens an anonymous PL/SQL block (Oracle), which the engine
    /// then classifies by its body.
    fn begin_is_plsql(&self) -> bool {
        false
    }
    /// Database-specific statement syntax the shared classifier does not recognize.
    /// `None` keeps the shared classification.
    fn statement_class(&self, _sql: &str) -> Option<crate::StatementClass> {
        None
    }
    /// `text` as a string literal.
    fn string_literal(&self, text: &str) -> String {
        format!("'{}'", text.replace('\'', "''"))
    }
    /// `value` as a boolean literal (servers without `TRUE`/`FALSE` write a bit).
    fn bool_literal(&self, value: bool) -> &'static str {
        if value { "TRUE" } else { "FALSE" }
    }
    /// `bytes` as a binary literal.
    fn bytes_literal(&self, bytes: &[u8]) -> String {
        let hex = crate::chunk::hex_bytes(bytes);
        format!("X'{}'", &hex[2..])
    }
    /// An `INSERT` of one row of defaults into `table` (already quoted and qualified).
    fn insert_defaults_sql(&self, table: &str) -> String {
        format!("INSERT INTO {table} DEFAULT VALUES")
    }

    /// A row of defaults when a raw column name is known. Some servers (Oracle)
    /// require an explicit column with a DEFAULT value instead of DEFAULT VALUES.
    fn insert_defaults_with_column_sql(&self, table: &str, _column: &str) -> String {
        self.insert_defaults_sql(table)
    }

    /// `insert` (a plain `INSERT INTO … VALUES (…)` this dialect wrote) turned into an
    /// insert-or-update by the `key` columns, updating the `update` columns on a conflict
    /// (none: keep the existing row). `None` when the dialect cannot.
    fn upsert_sql(&self, _insert: &str, _key: &[String], _update: &[String]) -> Option<String> {
        None
    }
    /// A one-row insert-or-update of `table` (already quoted and qualified): `columns` are
    /// the raw names, `placeholders` the matching bound parameters. The default writes the
    /// plain insert and hands it to [`Dialect::upsert_sql`]; dialects that cannot extend an
    /// `INSERT` (`MERGE`) override it.
    fn upsert_row_sql(
        &self,
        table: &str,
        columns: &[String],
        placeholders: &[String],
        key: &[String],
        update: &[String],
    ) -> Option<String> {
        let names: Vec<String> = columns.iter().map(|c| self.quote_ident(c)).collect();
        let insert = format!(
            "INSERT INTO {table} ({}) VALUES ({})",
            names.join(", "),
            placeholders.join(", ")
        );
        self.upsert_sql(&insert, key, update)
    }
    /// The statements that switch foreign keys (and unique checks, where the server has
    /// them) off for a bulk load, and the ones that switch them back on. They run outside
    /// the load's transaction. `None` when the dialect cannot.
    fn constraints_toggle_sql(&self) -> Option<(Vec<String>, Vec<String>)> {
        None
    }

    /// Statements that put the session in the state a bulk load assumes (UTC for a server
    /// that reads datetime literals in its session zone), and the ones that put it back.
    /// They run outside the load's transaction. `None` when nothing is needed.
    fn load_session_sql(&self) -> Option<(Vec<String>, Vec<String>)> {
        None
    }

    /// What an `INSERT` says between its columns and `VALUES` to write its own values in
    /// columns the server numbers by itself, with a space before it. Empty when it says
    /// nothing.
    fn insert_automatic_clause(&self) -> &'static str {
        ""
    }

    /// Statements that let a load write its own values in the columns `table` (already
    /// quoted and qualified) numbers by itself, and the ones that put that back. They run
    /// outside the load's transaction. `None` when nothing is needed.
    fn load_automatic_sql(&self, _table: &str) -> Option<(Vec<String>, Vec<String>)> {
        None
    }

    /// For a server that keeps counting where it was when a row brings its own number: the
    /// query, with its parameters, that moves the counter of `column` past the values in
    /// `table` (already quoted and qualified). It returns one row with the next number, or
    /// none when the counter is already past them. `None` when the server does it itself.
    fn move_counter_sql(&self, _table: &str, _column: &str) -> Option<(String, Vec<Value>)> {
        None
    }

    /// The session variable that receives an output argument written `name` in a `CALL`;
    /// `None` where any value takes its place.
    fn output_variable(&self, _name: &str) -> Option<String> {
        None
    }

    /// How many parameters a statement takes on a server whose `INSERT … VALUES (…), (…)`
    /// writes many rows at once; `None` where a load writes one row at a time. With an
    /// upsert, what [`Dialect::upsert_sql`] adds has to hold for many rows too.
    fn many_rows_params(&self) -> Option<usize> {
        None
    }

    /// For a server where a value it cannot convert ends the whole transaction, so that no
    /// savepoint brings a load back: the query that takes a row's parameters and returns, a row
    /// each, the `columns` (name and type) their values do not fit.
    fn unfit_values_sql(&self, _columns: &[(&str, &str)]) -> Option<String> {
        None
    }

    /// For a server where a refused statement can leave some of its rows behind: the query,
    /// with its parameters, that returns a row when `table` never keeps them. `None` when no
    /// table does.
    fn undoes_statements_sql(&self, _table: &TableRef) -> Option<(String, Vec<Value>)> {
        None
    }

    /// The statements that explain `sql` (one statement), with `analyze` the server runs it:
    /// a data change is run inside a transaction that is rolled back.
    fn explain_spec(
        &self,
        _sql: &str,
        _analyze: bool,
    ) -> Result<crate::plan::ExplainSpec, DriverError> {
        Err(DriverError::new(
            ErrorKind::Unsupported,
            "this database has no query plans",
        ))
    }

    /// DDL generation for schema changes; `None` when object editing is not supported.
    fn ddl_gen(&self) -> Option<&dyn DdlGen> {
        None
    }
}

/// A one-row `MERGE` of `table`: `source` is the row as a derived table whose columns are
/// `columns`; `update` columns are set on a match (none: a match keeps the row).
pub fn merge_sql(
    dialect: &dyn Dialect,
    table: &str,
    source: &str,
    columns: &[String],
    key: &[String],
    update: &[String],
) -> String {
    let q = |c: &String| dialect.quote_ident(c);
    let on: Vec<String> = key
        .iter()
        .map(|k| format!("sqlr_t.{0} = sqlr_s.{0}", q(k)))
        .collect();
    let mut sql = format!(
        "MERGE INTO {table} sqlr_t USING {source} ON ({})",
        on.join(" AND ")
    );
    if !update.is_empty() {
        let sets: Vec<String> = update
            .iter()
            .map(|c| format!("sqlr_t.{0} = sqlr_s.{0}", q(c)))
            .collect();
        sql.push_str(&format!(
            " WHEN MATCHED THEN UPDATE SET {}",
            sets.join(", ")
        ));
    }
    let names: Vec<String> = columns.iter().map(q).collect();
    let values: Vec<String> = columns.iter().map(|c| format!("sqlr_s.{}", q(c))).collect();
    sql.push_str(&format!(
        " WHEN NOT MATCHED THEN INSERT ({}) VALUES ({})",
        names.join(", "),
        values.join(", ")
    ));
    sql
}

/// Loads object definitions from the server's catalogs.
#[async_trait::async_trait]
pub trait Introspect: Send + Sync {
    /// Loads the definition of one object.
    async fn load_object(&self, object: &ObjectRef) -> Result<ObjectDef, DriverError>;
    /// The roles (users and groups) of the server.
    async fn list_roles(&self) -> Result<Vec<String>, DriverError>;
    /// Every table (with its columns, constraints, indexes and triggers), view, sequence
    /// and routine of `schema` on `database` (the connection's own when `None`), read in a
    /// fixed number of catalog queries whatever the object count: schema compare reads
    /// thousands of objects.
    async fn load_schema(
        &self,
        _database: Option<&str>,
        _schema: &str,
    ) -> Result<crate::compare::SchemaSnapshot, DriverError> {
        Err(DriverError::new(
            ErrorKind::Unsupported,
            "schema compare is not supported by this driver",
        ))
    }
}

/// Writes DDL. Statements carry no trailing semicolon; identifiers are quoted through
/// [`Dialect::quote_ident`], expression fields are written as is.
///
/// Applying a statement list follows one rule, set by [`DdlGen::placement`]: statements
/// run in order; each maximal run of [`Placement::Transaction`] statements runs in one
/// transaction (where the driver declares transactional DDL); a [`Placement::Alone`]
/// statement runs by itself outside any transaction; after a failure the remaining
/// statements are skipped, except [`Placement::Cleanup`] ones, which run outside any
/// transaction whatever happened before them.
pub trait DdlGen: Send + Sync {
    /// The statements that apply `changes`, in order.
    fn ddl(&self, changes: &[SchemaChange]) -> Result<Vec<String>, DriverError>;
    /// The script that creates `def` (statements ending in `;`, separated by blank lines).
    fn create_ddl(&self, def: &ObjectDef) -> Result<String, DriverError>;
    /// The statements that turn table `before` into `after`. Drivers whose `ALTER TABLE`
    /// cannot express a change rebuild the table instead (SQLite).
    fn table_ddl(&self, before: &TableDef, after: &TableDef) -> Result<Vec<String>, DriverError> {
        self.ddl(&diff_table(before, after))
    }
    /// Whether a `DROP` can say `IF EXISTS`.
    fn drops_if_exists(&self) -> bool {
        true
    }
    /// Whether a schema snapshot of this database holds its sequences, functions and
    /// procedures, and the triggers of its tables, or only tables and views.
    fn snapshots_programs(&self) -> bool {
        true
    }
    /// Whether the server made up this constraint name, so that it says nothing.
    fn is_generated_name(&self, _name: &str) -> bool {
        false
    }
    /// Where `statement`, one this generator wrote, must run.
    fn placement(&self, _statement: &str) -> Placement {
        Placement::Transaction
    }
}

/// Where an engine runs a statement a [`DdlGen`] wrote (see [`DdlGen`] for the rule).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Placement {
    /// In the apply's transaction.
    Transaction,
    /// By itself, outside any transaction (PostgreSQL `CREATE DATABASE`,
    /// `CREATE INDEX CONCURRENTLY`; SQLite `PRAGMA foreign_keys = OFF`).
    Alone,
    /// Outside any transaction, and run even after a failure: it restores session state
    /// (SQLite `PRAGMA foreign_keys = ON`).
    Cleanup,
}

/// `statements` as one script: each ends in `;`, blank lines between them. A statement
/// that ends in a line comment gets its `;` on a line of its own, outside the comment.
pub fn script(statements: &[String]) -> String {
    let syntax = SqlSyntax::ansi();
    statements
        .iter()
        .map(|s| {
            let s = trim_statement_in(&syntax, s);
            if ends_in_line_comment(&syntax, &s) {
                format!("{s}\n;")
            } else {
                format!("{s};")
            }
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Whether the last token of `sql` is a comment that runs to the end of the line.
fn ends_in_line_comment(syntax: &SqlSyntax, sql: &str) -> bool {
    let mut tokens = Vec::new();
    syntax.lex(sql, LexState::Normal, &mut tokens);
    tokens.last().is_some_and(|t| {
        t.kind == TokenKind::Comment && t.end == sql.len() && !sql[t.start..t.end].ends_with("*/")
    })
}

/// `sql` without surrounding whitespace and trailing semicolons, lexed as ANSI SQL (see
/// [`trim_statement_in`]).
pub fn trim_statement(sql: &str) -> Cow<'_, str> {
    trim_statement_in(&SqlSyntax::ansi(), sql)
}

/// `sql` without surrounding whitespace and without the top-level semicolons that follow
/// its last token, including those before a trailing comment (`select 1; -- note` becomes
/// `select 1 -- note`). Semicolons in strings, quoted identifiers and block comments stay;
/// a trailing line comment loses the semicolons at its end (`select 1 -- note;`).
pub fn trim_statement_in<'a>(syntax: &SqlSyntax, sql: &'a str) -> Cow<'a, str> {
    let sql = sql.trim();
    let mut tokens = Vec::new();
    syntax.lex(sql, LexState::Normal, &mut tokens);
    let last = tokens
        .iter()
        .rposition(|t| !matches!(t.kind, TokenKind::Semicolon | TokenKind::Comment));
    let trailing: Vec<_> = tokens[last.map_or(0, |i| i + 1)..]
        .iter()
        .filter(|t| t.kind == TokenKind::Semicolon)
        .collect();
    let mut out = String::with_capacity(sql.len());
    let mut at = 0;
    for t in trailing {
        out.push_str(&sql[at..t.start]);
        at = t.end;
    }
    out.push_str(&sql[at..]);
    // Removing a semicolon can leave whitespace at the end (`select 1;\n ;`).
    let kept = out.trim_end().len();
    out.truncate(kept);
    if ends_in_line_comment(syntax, &out) {
        let kept = out
            .trim_end_matches(|c: char| c == ';' || c.is_whitespace())
            .len();
        out.truncate(kept);
    }
    if out == sql {
        Cow::Borrowed(sql)
    } else {
        Cow::Owned(out)
    }
}

/// `SELECT * FROM (<sql>) sqlr_q [ORDER BY <keys>]`, `sql` lexed with `syntax`. The
/// newlines keep a trailing line comment in `sql` from swallowing the closing parenthesis.
pub fn wrap_subquery(syntax: &SqlSyntax, sql: &str, order_keys: &[String]) -> String {
    let mut out = format!(
        "SELECT * FROM (\n{}\n) sqlr_q",
        trim_statement_in(syntax, sql)
    );
    if !order_keys.is_empty() {
        out.push_str(" ORDER BY ");
        out.push_str(&order_keys.join(", "));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Ansi;

    impl Dialect for Ansi {
        fn quote_ident(&self, ident: &str) -> String {
            format!("\"{}\"", ident.replace('"', "\"\""))
        }
        fn select_all(&self, _node: &Node, _limit: Option<usize>) -> Option<String> {
            None
        }
    }

    #[test]
    fn default_wrappers_quote_identifiers() {
        let order = [("My Col".to_string(), true), ("b".to_string(), false)];
        assert_eq!(
            Ansi.wrap_order("select 1 -- note;\n ;", &order),
            "SELECT * FROM (\nselect 1 -- note\n) sqlr_q ORDER BY \"My Col\" DESC NULLS LAST, \"b\" NULLS LAST"
        );
        assert_eq!(
            Ansi.wrap_where("select * from t;", " a > 1 "),
            "SELECT * FROM (\nselect * from t\n) sqlr_q WHERE a > 1"
        );
        let t = TableRef {
            database: None,
            schema: Some("s".into()),
            name: "a\"b".into(),
        };
        assert_eq!(Ansi.qualified(&t), "\"s\".\"a\"\"b\"");
        assert_eq!(Ansi.savepoint_sql("sp"), "SAVEPOINT \"sp\"");
        assert_eq!(Ansi.rollback_to_sql("sp"), "ROLLBACK TO SAVEPOINT \"sp\"");
        assert_eq!(
            Ansi.release_savepoint_sql("sp").as_deref(),
            Some("RELEASE SAVEPOINT \"sp\"")
        );
        assert_eq!(Ansi.string_literal("it's"), "'it''s'");
        assert_eq!(Ansi.bytes_literal(&[0, 255]), "X'00ff'");
    }

    #[test]
    fn script_terminates_a_statement_that_ends_in_a_line_comment() {
        let sql = script(&["SELECT 1 -- one".to_string(), "SELECT 2".to_string()]);
        let ranges = crate::syntax::SqlSyntax::ansi().split(&sql, crate::syntax::LexState::Normal);
        assert_eq!(ranges.len(), 2, "{sql}");
    }

    #[test]
    fn wrapping_drops_a_semicolon_before_a_trailing_comment() {
        assert_eq!(trim_statement("select 1; -- note"), "select 1 -- note");
        let order = [("a".to_string(), true)];
        for sql in [
            Ansi.wrap_order("select 1; -- note", &order),
            Ansi.wrap_where("select 1; -- note", "a > 0"),
        ] {
            assert!(!sql.contains(';'), "{sql}");
        }
    }

    #[test]
    fn trimming_keeps_semicolons_inside_literals_and_block_comments() {
        assert_eq!(trim_statement("select ';' ; "), "select ';'");
        assert_eq!(trim_statement("select \"a;\";;"), "select \"a;\"");
        assert_eq!(
            trim_statement("select 1 /* a; */ ; /* b */"),
            "select 1 /* a; */  /* b */"
        );
        assert_eq!(trim_statement("select 1"), "select 1");
        assert!(matches!(
            trim_statement(" select 1 "),
            Cow::Borrowed("select 1")
        ));
    }

    #[test]
    fn script_ends_every_statement_outside_its_comments() {
        let statements = [
            "SELECT 1 /* one */".to_string(),
            "SELECT 2 -- two;".to_string(),
            "SELECT 3;".to_string(),
        ];
        assert_eq!(
            script(&statements),
            "SELECT 1 /* one */;\n\nSELECT 2 -- two\n;\n\nSELECT 3;"
        );
    }
}
