//! DuckDB sidecar driver: the bundled engine, with one worker thread per connection.
//! Sessions of one connection share a native database inside the sidecar process.

#![cfg_attr(not(test), deny(clippy::unwrap_used))]

mod catalog;
mod dialect;
mod execute;
mod manifest;
mod types;
mod worker;

pub use dialect::DuckdbDialect;
use sqlr_driver_sdk::{
    CancelHandle, Connection, ConnectionConfig, Driver, DriverError, DriverManifest, ErrorKind,
    Execution, Node, NodePath, RelationalConn, SchemaCatalog, Secrets, ServerInfo, TableInfo,
    TableRef, Value,
};
use std::{
    collections::HashMap,
    sync::{Arc, Weak},
};
use worker::Worker;

pub struct DuckdbDriver {
    manifest: DriverManifest,
    databases: tokio::sync::Mutex<HashMap<String, Weak<Database>>>,
}
impl DuckdbDriver {
    pub fn new() -> Self {
        Self {
            manifest: manifest::manifest(),
            databases: Default::default(),
        }
    }
}
impl Default for DuckdbDriver {
    fn default() -> Self {
        Self::new()
    }
}
#[async_trait::async_trait]
impl Driver for DuckdbDriver {
    fn manifest(&self) -> &DriverManifest {
        &self.manifest
    }
    fn dialect(&self) -> Option<Arc<dyn sqlr_driver_sdk::Dialect>> {
        Some(Arc::new(DuckdbDialect))
    }
    async fn connect(
        &self,
        cfg: &ConnectionConfig,
        _: &Secrets,
    ) -> Result<Arc<dyn Connection>, DriverError> {
        let path = cfg
            .value(&self.manifest, "path")
            .filter(|p| !p.trim().is_empty())
            .ok_or_else(|| {
                DriverError::new(
                    ErrorKind::Connection,
                    "choose a DuckDB database file or :memory:",
                )
            })?;
        let read_only = cfg.value(&self.manifest, "read_only") == Some("true");
        let key = if path == ":memory:" {
            format!("memory:{}", cfg.id)
        } else {
            format!("file:{path}")
        };
        let key = format!("{key}:read_only={read_only}");
        let mut databases = self.databases.lock().await;
        let database = match databases.get(&key).and_then(Weak::upgrade) {
            Some(database) => database,
            None => {
                let database = Arc::new(Database {
                    anchor: Worker::open(path.into(), read_only).await?,
                });
                databases.insert(key, Arc::downgrade(&database));
                database
            }
        };
        let worker = Arc::new(database.anchor.clone_connection().await?);
        Ok(Arc::new(DuckdbConnection {
            worker,
            dialect: DuckdbDialect,
            _database: database,
        }))
    }
}
/// A weak cache entry keeps one native database alive while any of its sessions exists.
struct Database {
    anchor: Worker,
}

struct DuckdbConnection {
    _database: Arc<Database>,
    worker: Arc<Worker>,
    dialect: DuckdbDialect,
}
#[async_trait::async_trait]
impl Connection for DuckdbConnection {
    async fn ping(&self) -> Result<ServerInfo, DriverError> {
        let version = self
            .worker
            .call(|conn| {
                conn.query_row("SELECT version()", [], |row| row.get::<_, String>(0))
                    .map_err(map_error)
            })
            .await??;
        Ok(ServerInfo {
            product: "DuckDB".into(),
            version,
        })
    }
    async fn browse(&self, path: &NodePath) -> Result<Vec<Node>, DriverError> {
        let path = path.clone();
        self.worker
            .call(move |conn| catalog::browse(conn, &path))
            .await?
    }
    fn cancel_handle(&self) -> Arc<dyn CancelHandle> {
        Arc::new(DuckdbCancel(self.worker.clone()))
    }
    fn relational(&self) -> Option<&dyn RelationalConn> {
        Some(self)
    }
}
#[async_trait::async_trait]
impl RelationalConn for DuckdbConnection {
    async fn execute(&self, sql: &str) -> Result<Execution, DriverError> {
        execute::execute(&self.worker, sql.into(), Vec::new()).await
    }
    async fn execute_with(&self, sql: &str, params: &[Value]) -> Result<Execution, DriverError> {
        execute::execute(&self.worker, sql.into(), params.to_vec()).await
    }
    async fn describe(&self, table: &TableRef) -> Result<TableInfo, DriverError> {
        let table = table.clone();
        self.worker
            .call(move |conn| catalog::describe(conn, &table))
            .await?
    }
    async fn catalog(&self, schema: &str) -> Result<SchemaCatalog, DriverError> {
        let schema = schema.to_string();
        self.worker
            .call(move |conn| catalog::catalog(conn, &schema))
            .await?
    }
    fn dialect(&self) -> &dyn sqlr_driver_sdk::Dialect {
        &self.dialect
    }
}
struct DuckdbCancel(Arc<Worker>);
#[async_trait::async_trait]
impl CancelHandle for DuckdbCancel {
    async fn cancel(&self) -> Result<(), DriverError> {
        self.0.interrupt();
        Ok(())
    }
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "used as a `map_err` function pointer, which receives the error by value"
)]
pub(crate) fn map_error(error: duckdb::Error) -> DriverError {
    let message = error.to_string();
    DriverError::new(kind_of(&message), message)
}

/// Why the database did not open. DuckDB lets one process at a time write a file: that one
/// is told in plain words, with the program that holds it.
pub(crate) fn open_error(message: &str) -> DriverError {
    let holder = message
        .split_once("Conflicting lock is held in ")
        .map(|(_, rest)| rest.split(". See also").next().unwrap_or(rest));
    match holder {
        Some(holder) => DriverError::new(
            ErrorKind::Connection,
            format!("another program has the file open: {holder}"),
        )
        .with_hint("Close it there, or open the file read-only in both."),
        None => DriverError::new(ErrorKind::Connection, message),
    }
}

/// [`map_error`] for an error of the statement `sql`: the "LINE 2: …" drawing with its caret
/// becomes a position in `sql`.
pub(crate) fn map_error_in(error: duckdb::Error, sql: &str) -> DriverError {
    let mut error = map_error(error);
    if let Some((start, end, position)) = place(&error.message, sql) {
        error.position = Some(position);
        error.message.replace_range(start..end, "");
        error.message.truncate(error.message.trim_end().len());
    }
    error
}

/// Where the drawing of the place is in `message`, and the char offset in `sql` it shows:
///
/// ```text
/// LINE 2: ...a, b, nope, c...
///                  ^^^^
/// ```
fn place(message: &str, sql: &str) -> Option<(usize, usize, usize)> {
    let start = message.rfind("\nLINE ")? + 1;
    let mut lines = message[start..].lines();
    let (shown, carets) = (lines.next()?, lines.next()?);
    let end = start + shown.len() + 1 + carets.len();
    let (number, text) = shown.strip_prefix("LINE ")?.split_once(": ")?;
    let number: usize = number.parse().ok()?;
    let prefix = shown.chars().count() - text.chars().count();
    let caret = carets.chars().position(|c| c == '^')?.checked_sub(prefix)?;
    // The whole line, or a part of it between dots.
    let cut = text.strip_prefix("...");
    let part = cut.unwrap_or(text);
    let caret = caret.checked_sub(if cut.is_some() { 3 } else { 0 })?;
    let part = part.strip_suffix("...").unwrap_or(part);
    let line = sql.split('\n').nth(number.checked_sub(1)?)?;
    let at = line.find(part)?;
    let before: usize = sql
        .split('\n')
        .take(number - 1)
        .map(|l| l.chars().count() + 1)
        .sum();
    Some((start, end, before + line[..at].chars().count() + caret))
}

/// The kind of a DuckDB error, from its message.
fn kind_of(message: &str) -> ErrorKind {
    let lower = message.to_ascii_lowercase();
    if lower.contains("database has been invalidated") {
        // After a fatal error DuckDB refuses everything until the database is opened again.
        ErrorKind::Connection
    } else if lower.contains("interrupt") {
        ErrorKind::Cancelled
    } else if lower.contains("parser error") || lower.contains("syntax error") {
        ErrorKind::Syntax
    } else if lower.contains("read-only")
        || lower.contains("read only")
        || lower.contains("permission")
    {
        ErrorKind::Permission
    } else {
        ErrorKind::Other
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_locked_file_names_the_program_that_holds_it() {
        let error = open_error(
            "IO Error: Could not set lock on file \"/data/a.duckdb\": Conflicting lock is held \
             in /usr/local/bin/duckdb (PID 42) by user ada. See also \
             https://duckdb.org/docs/current/connect/concurrency",
        );
        assert_eq!(
            error.message,
            "another program has the file open: /usr/local/bin/duckdb (PID 42) by user ada"
        );
        assert!(error.hint.is_some());
    }

    #[test]
    fn an_invalidated_database_is_a_lost_connection() {
        let message = "FATAL Error: Failed: database has been invalidated because of a previous \
                       fatal error. The database must be restarted prior to being used again.";
        assert_eq!(kind_of(message), ErrorKind::Connection);
        assert_eq!(
            kind_of("INTERRUPT Error: Interrupted!"),
            ErrorKind::Cancelled
        );
        assert_eq!(
            kind_of("Parser Error: syntax error at end of input"),
            ErrorKind::Syntax
        );
    }
}
