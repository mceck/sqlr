//! Query execution: results streamed row by row off the wire, row counts, warnings.
//!
//! The MySQL protocol cannot abandon a result: the rest of it must be read before the next
//! statement. A stream closed early first stops the statement with `KILL QUERY` (from the
//! control connection), then reads what is left.

use parking_lot::Mutex as StdMutex;
use std::sync::Arc;

use mysql_async::prelude::Queryable;
use mysql_async::{BinaryProtocol, Column, Conn, Params, QueryResult, Row, TextProtocol};
use sqlr_core::{
    ChunkBuilder, ColumnMeta, DriverError, ErrorKind, Execution, LexState, ResultChunk, RowStream,
    TokenKind, trim_statement_in,
};
use tokio::sync::{Mutex, OwnedMutexGuard};

use crate::connect::Killer;
use crate::dialect::MyDialect;
use crate::errors::{map_error, statement_error};
use crate::syntax::mysql_syntax;
use crate::types::{self, Decode, Decoded};

/// Server warnings and notes not yet taken.
pub(crate) type Notices = Arc<StdMutex<Vec<String>>>;

/// A statement to run: plain text, or prepared with bound parameters.
pub(crate) enum Statement<'a> {
    Text(&'a str),
    Prepared(&'a str, Vec<mysql_async::Value>),
}

/// A result still on the wire of the query connection.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Pending {
    /// Read with the binary protocol (a prepared statement).
    binary: bool,
    /// Rows of the streamed result set remain unread.
    rows_left: bool,
}

/// The connection that runs user queries; a live result stream holds its lock.
pub(crate) struct QueryConn {
    pub(crate) conn: Conn,
    pending: Option<Pending>,
    /// The database a `USE` chose, over the one the connection opened with.
    used: Option<String>,
}

impl QueryConn {
    pub(crate) fn new(conn: Conn) -> Self {
        Self {
            conn,
            pending: None,
            used: None,
        }
    }

    /// The next row of the current result set; `None` at its end.
    async fn next_row(&mut self, binary: bool) -> mysql_async::Result<Option<Row>> {
        if binary {
            QueryResult::<'_, '_, BinaryProtocol>::new(&mut self.conn)
                .next()
                .await
        } else {
            QueryResult::<'_, '_, TextProtocol>::new(&mut self.conn)
                .next()
                .await
        }
    }

    /// The columns of the next set of rows (a procedure call can return several); `None` when
    /// nothing is left on the wire. What a call says of itself has no columns and is skipped.
    async fn next_set(&mut self, binary: bool) -> mysql_async::Result<Option<Arc<[Column]>>> {
        if binary {
            next_set(QueryResult::<'_, '_, BinaryProtocol>::new(&mut self.conn)).await
        } else {
            next_set(QueryResult::<'_, '_, TextProtocol>::new(&mut self.conn)).await
        }
    }

    /// Reads and drops whatever is left of the last statement's results.
    async fn drain(&mut self, binary: bool) -> mysql_async::Result<()> {
        if binary {
            drain(QueryResult::<'_, '_, BinaryProtocol>::new(&mut self.conn)).await
        } else {
            drain(QueryResult::<'_, '_, TextProtocol>::new(&mut self.conn)).await
        }
    }

    /// Checks the query connection itself: the explorer connection the idle ping uses
    /// otherwise stays alive, and a query connection the server closed while idle would go
    /// unnoticed until the next statement failed on it.
    pub(crate) async fn ping(&mut self, killer: &Killer) -> Result<(), DriverError> {
        self.finish(killer).await;
        self.conn.ping().await.map_err(map_error)
    }

    /// Ends the previous statement: stops it when rows were left unread, then drains it.
    /// Errors belong to that statement (most often "query execution was interrupted") and
    /// are only logged.
    async fn finish(&mut self, killer: &Killer) {
        let Some(pending) = self.pending.take() else {
            return;
        };
        if pending.rows_left
            && let Err(e) = killer.kill_query(self.conn.id()).await
        {
            tracing::warn!("could not stop the unfinished MySQL query: {e}");
        }
        if let Err(e) = self.drain(pending.binary).await {
            tracing::debug!("draining an unfinished MySQL result: {e}");
        }
    }
}

async fn drain<P>(mut result: QueryResult<'_, '_, P>) -> mysql_async::Result<()>
where
    P: mysql_async::prelude::Protocol,
{
    while !result.is_empty() {
        while result.next().await?.is_some() {}
    }
    Ok(())
}

async fn next_set<P>(
    mut result: QueryResult<'_, '_, P>,
) -> mysql_async::Result<Option<Arc<[Column]>>>
where
    P: mysql_async::prelude::Protocol,
{
    while !result.is_empty() {
        if let Some(columns) = result.columns().filter(|c| !c.is_empty()) {
            return Ok(Some(columns));
        }
        result.next().await?;
    }
    // The client holds back the error of a call that failed after its last set of rows.
    result.next().await?;
    Ok(None)
}

/// Appends the server's `SHOW WARNINGS` to `notices`.
async fn collect_warnings(conn: &mut Conn, notices: &Notices) {
    match conn.query::<Row, _>("SHOW WARNINGS").await {
        Ok(rows) => {
            let mut list = notices.lock();
            for row in rows {
                let field = |i| match row.as_ref(i) {
                    Some(mysql_async::Value::Bytes(b)) => String::from_utf8_lossy(b).into_owned(),
                    Some(mysql_async::Value::NULL) | None => String::new(),
                    Some(v) => v.as_sql(true),
                };
                list.push(format!("{} {}: {}", field(0), field(1), field(2)));
            }
        }
        Err(e) => tracing::warn!("SHOW WARNINGS failed: {e}"),
    }
}

/// The database a `USE` statement chooses.
fn used_database(sql: &str) -> Option<String> {
    let syntax = mysql_syntax();
    let mut lexed = Vec::new();
    syntax.lex(sql, LexState::Normal, &mut lexed);
    let mut words = lexed
        .iter()
        .filter(|t| t.kind != TokenKind::Comment)
        .map(|t| &sql[t.start..t.end]);
    words
        .next()
        .filter(|word| word.eq_ignore_ascii_case("USE"))?;
    words.next().map(|name| syntax.unquote(name).0)
}

pub(crate) async fn execute(
    query: Arc<Mutex<QueryConn>>,
    killer: Arc<Killer>,
    notices: Notices,
    statement: Statement<'_>,
    dialect: &MyDialect,
) -> Result<Execution, DriverError> {
    let mut guard = query.lock_owned().await;
    guard.finish(&killer).await;
    let sql = match &statement {
        Statement::Text(sql) | Statement::Prepared(sql, _) => *sql,
    };
    let (columns, binary) = match statement {
        Statement::Text(sql) => {
            let result = guard
                .conn
                .query_iter(trim_statement_in(&mysql_syntax(), sql))
                .await
                .map_err(|e| statement_error(e, sql))?;
            (result.columns(), false)
        }
        Statement::Prepared(sql, params) => {
            let params = if params.is_empty() {
                Params::Empty
            } else {
                Params::Positional(params)
            };
            let result = guard
                .conn
                .exec_iter(trim_statement_in(&mysql_syntax(), sql), params)
                .await
                .map_err(|e| statement_error(e, sql))?;
            (result.columns(), true)
        }
    };

    let Some(raw) = columns.filter(|c| !c.is_empty()) else {
        if let Some(database) = used_database(sql) {
            guard.used = Some(database);
        }
        // An OK packet. Its counts are read before draining any further results.
        let affected = guard.conn.affected_rows();
        let warnings = guard.conn.get_warnings();
        guard.drain(binary).await.map_err(map_error)?;
        if warnings > 0 {
            collect_warnings(&mut guard.conn, &notices).await;
        }
        return Ok(Execution::Affected(affected));
    };

    let (mut metas, decoders): (Vec<ColumnMeta>, Vec<Decode>) =
        raw.iter().map(types::column).unzip();
    if dialect.mariadb {
        let current = guard.used.as_deref().or(dialect.database.as_deref());
        metas = types::without_derived_origins(metas, &raw, sql, dialect, current);
    }
    guard.pending = Some(Pending {
        binary,
        rows_left: true,
    });
    Ok(Execution::Rows(Box::new(MyRowStream {
        guard: Some(guard),
        columns: metas.into(),
        decoders,
        raw,
        binary,
        done: false,
        warnings: false,
        next: None,
        failed: None,
        notices,
        killer,
    })))
}

/// Holds the query connection until it is closed or dropped; the next `execute` waits for
/// that, then finishes whatever is left on the wire.
struct MyRowStream {
    /// `None` once closed.
    guard: Option<OwnedMutexGuard<QueryConn>>,
    columns: Arc<[ColumnMeta]>,
    decoders: Vec<Decode>,
    /// Kept for the row width check.
    raw: Arc<[Column]>,
    binary: bool,
    /// The result set ended (or failed).
    done: bool,
    /// A result set so far came with warnings.
    warnings: bool,
    /// The columns of the result set that follows this one, once this one ended.
    next: Option<Arc<[Column]>>,
    /// An error that came after rows not handed over yet: told once they are.
    failed: Option<DriverError>,
    notices: Notices,
    killer: Arc<Killer>,
}

impl MyRowStream {
    /// After the last row: finds the result set that follows, or collects the warnings.
    async fn end(&mut self) -> Result<(), DriverError> {
        self.done = true;
        let Some(guard) = self.guard.as_mut() else {
            return Ok(());
        };
        self.warnings |= guard.conn.get_warnings() > 0;
        match guard.next_set(self.binary).await {
            Ok(Some(next)) => self.next = Some(next),
            Ok(None) => {
                guard.pending = None;
                if self.warnings {
                    collect_warnings(&mut guard.conn, &self.notices).await;
                }
            }
            Err(e) => {
                guard.pending = None;
                return Err(map_error(e));
            }
        }
        Ok(())
    }
}

fn protocol(message: impl std::fmt::Display) -> DriverError {
    DriverError::new(ErrorKind::Protocol, message.to_string())
}

#[async_trait::async_trait]
impl RowStream for MyRowStream {
    fn columns(&self) -> Arc<[ColumnMeta]> {
        self.columns.clone()
    }

    async fn next_chunk(&mut self, max_rows: usize) -> Result<Option<ResultChunk>, DriverError> {
        if let Some(e) = self.failed.take() {
            return Err(e);
        }
        if self.done {
            return Ok(None);
        }
        let Some(guard) = self.guard.as_mut() else {
            return Ok(None);
        };
        let mut builder = ChunkBuilder::new(self.columns.clone());
        let mut ended = false;
        while builder.len() < max_rows.max(1) {
            let row = match guard.next_row(self.binary).await {
                Ok(Some(row)) => row,
                Ok(None) => {
                    ended = true;
                    break;
                }
                Err(e) => {
                    // An error packet ends the result; nothing is left on the wire.
                    self.done = true;
                    guard.pending = None;
                    if builder.is_empty() {
                        return Err(map_error(e));
                    }
                    self.failed = Some(map_error(e));
                    break;
                }
            };
            if row.len() != self.raw.len() {
                return Err(protocol(format!(
                    "row has {} values, expected {}",
                    row.len(),
                    self.raw.len()
                )));
            }
            let mut decoded: Vec<Decoded<'_>> = Vec::with_capacity(self.decoders.len());
            for (i, decoder) in self.decoders.iter().enumerate() {
                let value = row
                    .as_ref(i)
                    .ok_or_else(|| protocol("row value already taken"))?;
                decoded.push(types::decode(*decoder, value)?);
            }
            let cells: Vec<_> = decoded.iter().map(Decoded::cell).collect();
            builder.push_row(&cells).map_err(protocol)?;
        }
        let empty = builder.is_empty();
        let chunk = builder.finish();
        if ended && let Err(e) = self.end().await {
            if empty {
                return Err(e);
            }
            self.failed = Some(e);
        }
        Ok((!empty).then_some(chunk))
    }

    async fn next_result(&mut self) -> Result<bool, DriverError> {
        let Some(raw) = self.next.take() else {
            return Ok(false);
        };
        let (metas, decoders): (Vec<ColumnMeta>, Vec<Decode>) =
            raw.iter().map(types::column).unzip();
        // The statement (a call) does not say which tables a later result reads.
        self.columns = metas.into_iter().map(|m| m.with_origin(None)).collect();
        self.decoders = decoders;
        self.raw = raw;
        self.done = false;
        Ok(true)
    }

    async fn close(&mut self) -> Result<(), DriverError> {
        self.done = true;
        // Releasing the guard lets the next `execute` run even if this stream is kept alive.
        if let Some(mut guard) = self.guard.take() {
            guard.finish(&self.killer).await;
        }
        Ok(())
    }
}
