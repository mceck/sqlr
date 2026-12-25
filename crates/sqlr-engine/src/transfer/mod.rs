//! Export, import, file preview and clipboard jobs (§8.3, Decisions "Export" and
//! "Import"). Files are read and written here, never on the UI thread; an export writes a
//! temporary file next to the target and renames it only once it is complete.
//!
//! Transfers between NoSQL endpoints (`Engine::transfer`) reuse these jobs:
//! `pipeline` routes a source to a sink, `read_docs` and `read_keys` read collections and
//! Redis keys, `write_docs` inserts into collections; tables and files are written by the
//! import and export code below.

mod clipboard;
mod convert;
mod encoding;
mod error;
mod files;
mod parquet;
mod pipeline;
mod read_docs;
mod read_keys;
mod write_docs;
mod write_table;
mod xlsx;

pub(crate) use write_table::create_ddl;

use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use sqlr_core::{
    Cell, ColumnKind, ColumnMeta, Connection, Dialect, DisplayHint, DriverError, Encoder,
    ErrorKind, Execution, RowStream, StatementClass, TableInfo, TableRef, TextFormat, Transform,
    Value, read_ragged_rows,
};

use sqlr_core::ColumnMapping;
pub use sqlr_core::ImportOptions;

use self::convert::{apply_transform, full_offset, utc_naive};
use self::error::{ConvertError, MappingError, TransferFileError};
use self::write_table::RejectedFile;
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;

use crate::engine::{Shared, not_connected};
use crate::job::{JobControl, JobOutcome, JobProgress};
use crate::result::QueryId;
use crate::session::{SessionIo, SessionKey};
use crate::tx::{READ_ONLY, run_sql};

/// Rows per chunk of a re-run export.
const EXPORT_CHUNK: usize = 500;
/// Loaded rows encoded per result lock.
const LOADED_BATCH: usize = 1000;
/// Rows shown by a file preview.
pub const PREVIEW_ROWS: usize = 100;
/// Rejected rows an import report keeps.
const MAX_REJECTED: usize = 1000;
/// Encoded text written to the file at a time.
const WRITE_BYTES: usize = 256 * 1024;

/// What an export writes.
#[derive(Clone, Debug, PartialEq)]
pub enum ExportSource {
    /// The rows the result has loaded, in fetch order.
    Loaded(QueryId),
    /// Every row of `sql`, run again on the session `key` (on the server database
    /// `database` when given) and streamed to the file.
    Rerun {
        key: SessionKey,
        database: Option<String>,
        sql: String,
    },
}

/// A transfer job for the runtime.
pub(crate) struct TransferRun {
    pub job: JobControl,
    pub work: Work,
}

pub(crate) enum Work {
    CopyGrid {
        q: QueryId,
        source: sqlr_core::ClipboardSource,
        format: TextFormat,
    },
    CopyQuery {
        key: SessionKey,
        io: Arc<SessionIo>,
        ticket: u64,
        database: Option<String>,
        sql: String,
    },
    ExportLoaded {
        q: QueryId,
        format: TextFormat,
        path: PathBuf,
    },
    ExportRerun {
        key: SessionKey,
        io: Arc<SessionIo>,
        ticket: u64,
        database: Option<String>,
        sql: String,
        format: TextFormat,
        path: PathBuf,
    },
    Import {
        key: SessionKey,
        io: Arc<SessionIo>,
        ticket: u64,
        path: PathBuf,
        format: TextFormat,
        target: TableRef,
        mapping: Vec<ColumnMapping>,
        options: ImportOptions,
    },
    Preview {
        path: PathBuf,
        format: TextFormat,
    },
    Copy {
        q: QueryId,
        rows: Vec<usize>,
        cols: Vec<usize>,
        format: TextFormat,
    },
    SaveText {
        path: PathBuf,
        text: String,
    },
    /// Copies a file the engine produced (the rejected rows of an import) to a chosen path.
    CopyFile {
        from: PathBuf,
        to: PathBuf,
    },
    /// A transfer between endpoints (`pipeline`).
    Endpoints(Box<pipeline::EndpointWork>),
    /// Looking into a transfer source (`Engine::probe_source`).
    Probe {
        source: sqlr_core::Endpoint,
        options: ImportOptions,
    },
}

/// `path` is the file the user chose, never the partial one behind it.
fn write_error(path: &Path, e: &std::io::Error) -> DriverError {
    let reason = e.to_string();
    // "No such file or directory (os error 2)": the number tells nobody anything.
    let reason = reason.split(" (os error").next().unwrap_or(&reason);
    DriverError::new(
        ErrorKind::Other,
        format!("Could not write {}: {reason}", path.display()),
    )
}

/// The hidden file an export writes before it is complete.
fn partial_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map_or_else(|| "export".into(), |n| n.to_string_lossy().into_owned());
    path.with_file_name(format!(".{name}.sqlr-partial"))
}

/// An export's file: written to a partial file, renamed into place on `finish`, removed on
/// `discard`.
struct OutFile {
    file: tokio::fs::File,
    partial: PathBuf,
    target: PathBuf,
    pending: String,
    bytes: u64,
}

impl OutFile {
    async fn create(target: PathBuf) -> Result<Self, DriverError> {
        let partial = partial_path(&target);
        let file = tokio::fs::File::create(&partial)
            .await
            .map_err(|e| write_error(&target, &e))?;
        Ok(Self {
            file,
            partial,
            target,
            pending: String::new(),
            bytes: 0,
        })
    }

    /// Writes the pending text once it is large enough (always with `force`).
    async fn flush(&mut self, force: bool) -> Result<(), DriverError> {
        if self.pending.is_empty() || (!force && self.pending.len() < WRITE_BYTES) {
            return Ok(());
        }
        self.file
            .write_all(self.pending.as_bytes())
            .await
            .map_err(|e| write_error(&self.target, &e))?;
        self.bytes += self.pending.len() as u64;
        self.pending.clear();
        Ok(())
    }

    async fn finish(mut self) -> Result<PathBuf, DriverError> {
        self.flush(true).await?;
        self.file
            .flush()
            .await
            .map_err(|e| write_error(&self.target, &e))?;
        drop(self.file);
        tokio::fs::rename(&self.partial, &self.target)
            .await
            .map_err(|e| write_error(&self.target, &e))?;
        Ok(self.target)
    }

    async fn discard(self) {
        drop(self.file);
        let _ = tokio::fs::remove_file(&self.partial).await;
    }

    fn written(&self) -> u64 {
        self.bytes + self.pending.len() as u64
    }
}

/// The SQL type an imported value is converted to before it is bound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    Int,
    Float,
    Bool,
    Bytes,
    /// A date and time without a zone: an offset in the text is folded into UTC.
    Datetime,
    /// A date and time with a zone: its offset is written as every server reads it.
    DatetimeOffset,
    Json,
    /// Anything else: the server converts the text.
    Text,
}

impl Target {
    fn of(type_name: &str) -> Self {
        let t = type_name.to_ascii_lowercase();
        let base = t
            .split(|c: char| c == '(' || c.is_whitespace())
            .next()
            .unwrap_or("");
        match base {
            "int" | "integer" | "int2" | "int4" | "int8" | "smallint" | "bigint" | "tinyint"
            | "mediumint" | "serial" | "bigserial" | "smallserial" | "serial4" | "serial8" => {
                Target::Int
            }
            "real" | "float" | "float4" | "float8" | "double" => Target::Float,
            "bool" | "boolean" => Target::Bool,
            "blob" | "tinyblob" | "mediumblob" | "longblob" | "bytea" | "binary" | "varbinary" => {
                Target::Bytes
            }
            "datetime" | "datetime2" | "timestamp" if !t.contains("with time zone") => {
                Target::Datetime
            }
            "timestamp" | "timestamptz" | "datetimeoffset" => Target::DatetimeOffset,
            "json" | "jsonb" => Target::Json,
            _ => Target::Text,
        }
    }
}

/// A string of a JSON source as the text of a JSON string, so that a JSON column keeps it.
/// An object or an array written as text is the document it holds: that is how other tools
/// export JSON columns.
fn json_string(value: Value) -> Value {
    let Value::Text(text) = value else {
        return value;
    };
    let document = text.trim_start().starts_with(['{', '['])
        && serde_json::from_str::<serde_json::Value>(&text).is_ok();
    Value::Text(if document {
        text
    } else {
        serde_json::Value::String(text).to_string()
    })
}

/// `text` (`0x` + hex digits) as bytes.
fn parse_hex(text: &str) -> Option<Vec<u8>> {
    let hex = text.strip_prefix("0x")?;
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok())
        .collect()
}

/// `value` converted for a column of type `target`; the reason when it cannot be.
fn convert(column: &str, value: Value, target: Target) -> Result<Value, ConvertError> {
    let bad = |what: &'static str, v: &Value| {
        let shown: String = v.display().chars().take(40).collect();
        ConvertError {
            column: column.to_string(),
            shown,
            what,
        }
    };
    Ok(match (target, value) {
        (_, Value::Null) => Value::Null,
        (Target::Text | Target::Json, v) => v,
        (Target::Int, Value::Text(t)) => match t.trim().parse::<i64>() {
            Ok(i) => Value::Int(i),
            // Beyond i64 (unsigned 64-bit columns): the server decides.
            Err(_) if t.trim().parse::<u64>().is_ok() => Value::Text(t.trim().to_string()),
            Err(_) => return Err(bad("an integer", &Value::Text(t))),
        },
        (Target::Int, Value::Int(i)) => Value::Int(i),
        (Target::Int, Value::Bool(b)) => Value::Int(i64::from(b)),
        (Target::Int, Value::Float(f)) if f.fract() == 0.0 && f.abs() < 9.0e18 => {
            Value::Int(f as i64)
        }
        (Target::Float, Value::Text(t)) => match t.trim().parse::<f64>() {
            Ok(f) => Value::Float(f),
            Err(_) => return Err(bad("a number", &Value::Text(t))),
        },
        (Target::Float, Value::Float(f)) => Value::Float(f),
        (Target::Float, Value::Int(i)) => Value::Float(i as f64),
        (Target::Bool, Value::Text(t)) => match t.trim().to_ascii_lowercase().as_str() {
            "true" | "t" | "1" | "yes" | "y" | "on" => Value::Bool(true),
            "false" | "f" | "0" | "no" | "n" | "off" => Value::Bool(false),
            _ => return Err(bad("a boolean", &Value::Text(t))),
        },
        (Target::Bool, Value::Bool(b)) => Value::Bool(b),
        (Target::Bool, Value::Int(i)) if i == 0 || i == 1 => Value::Bool(i == 1),
        (Target::Bytes, Value::Text(t)) => match parse_hex(&t) {
            Some(bytes) => Value::Bytes(bytes),
            None => Value::Bytes(t.into_bytes()),
        },
        (Target::Bytes, Value::Bytes(b)) => Value::Bytes(b),
        (Target::Datetime, Value::Text(t)) => Value::Text(utc_naive(&t)),
        (Target::DatetimeOffset, Value::Text(t)) => Value::Text(full_offset(&t)),
        (Target::Datetime | Target::DatetimeOffset, v) => v,
        (Target::Int, v) => return Err(bad("an integer", &v)),
        (Target::Float, v) => return Err(bad("a number", &v)),
        (Target::Bool, v) => return Err(bad("a boolean", &v)),
        (Target::Bytes, v) => return Err(bad("binary data", &v)),
    })
}

/// Waits for the session's turn and takes its stream lock (closing the stream a result
/// still holds), so the job never runs concurrently with the session's queries.
pub(crate) async fn take_turn<'a>(
    shared: &Shared,
    io: &'a Arc<SessionIo>,
    ticket: u64,
) -> tokio::sync::MutexGuard<'a, crate::session::StreamSlot> {
    io.connect_finished().await;
    let turn = io.wait_turn(ticket).await;
    let mut slot = io.stream.lock().await;
    drop(turn);
    if let Some((prev, mut stream)) = slot.take() {
        let _ = stream.close().await;
        shared.mark_complete(prev);
    }
    slot
}

impl Shared {
    pub(crate) async fn run_transfer(self: Arc<Self>, run: TransferRun) {
        let TransferRun { job, work } = run;
        let outcome = match work {
            Work::CopyGrid { q, source, format } => self.copy_grid(&job, q, source, format).await,
            Work::CopyQuery {
                key,
                io,
                ticket,
                database,
                sql,
            } => {
                let _slot = take_turn(&self, &io, ticket).await;
                self.copy_query(&job, &key, &io, database.as_deref(), &sql)
                    .await
            }
            Work::ExportLoaded { q, format, path } => {
                self.export_loaded(&job, q, format, path).await
            }
            Work::ExportRerun {
                key,
                io,
                ticket,
                database,
                sql,
                format,
                path,
            } => {
                let _slot = take_turn(&self, &io, ticket).await;
                self.export_rerun(&job, &key, &io, database.as_deref(), &sql, format, path)
                    .await
            }
            Work::Import {
                key,
                io,
                ticket,
                path,
                format,
                target,
                mapping,
                options,
            } => {
                let _slot = take_turn(&self, &io, ticket).await;
                let kind = RowKind::of(&format);
                // The rejected rows are saved under the file's column names.
                let columns = match &options.rejected_file {
                    Some(_) => match preview(&path, &format, options.encoding.clone()).await {
                        JobOutcome::Preview { columns, .. } => Some(
                            columns
                                .into_iter()
                                .map(|name| {
                                    ColumnMeta::new(
                                        name,
                                        "text",
                                        ColumnKind::Text,
                                        DisplayHint::Plain,
                                    )
                                })
                                .collect::<Vec<_>>(),
                        ),
                        _ => None,
                    },
                    None => None,
                };
                let reader = spawn_reader(
                    path.clone(),
                    format,
                    options.batch.clamp(1, 10_000),
                    options.encoding.clone(),
                );
                let rows = RowSource {
                    reader,
                    columns: columns.as_deref(),
                    path: Some(&path),
                    kind,
                };
                self.import(&job, &key, &io, rows, &target, &mapping, &options, None)
                    .await
            }
            Work::Preview { path, format } => preview(&path, &format, None).await,
            Work::Copy {
                q,
                rows,
                cols,
                format,
            } => self.copy(&job, q, rows, cols, format).await,
            Work::SaveText { path, text } => save_text(path, text).await,
            Work::CopyFile { from, to } => copy_file(from, to).await,
            Work::Endpoints(work) => self.clone().run_endpoints(&job, *work).await,
            Work::Probe { source, options } => self.clone().run_probe(&job, source, options).await,
        };
        self.jobs.finish(job.id, outcome);
        self.repaint();
    }

    /// The dialect of the session a result ran on, while it is connected.
    fn result_connection(&self, q: QueryId) -> Option<Arc<dyn Connection>> {
        let key = self.result_key(q)?;
        let inner = self.inner.lock();
        inner.sessions.get(&key)?.conn.clone()
    }

    async fn export_loaded(
        &self,
        job: &JobControl,
        q: QueryId,
        format: TextFormat,
        path: PathBuf,
    ) -> JobOutcome {
        let Some(result) = self.result(q) else {
            return JobOutcome::Failed(DriverError::new(ErrorKind::Other, "the result is closed"));
        };
        let conn = self.result_connection(q);
        let dialect = conn
            .as_ref()
            .and_then(|c| c.relational())
            .map(|r| r.dialect());
        let (columns, total) = {
            let r = result.read();
            (r.rows.columns().to_vec(), r.rows.row_count())
        };
        let mut out = match OutFile::create(path).await {
            Ok(out) => out,
            Err(e) => return JobOutcome::Failed(e),
        };
        let mut encoder = Encoder::new(format, &columns, dialect).with_spreadsheet_safe();
        if let Some(formats) = self.export_formats.lock().clone() {
            encoder = encoder.with_formats(formats, &columns);
        }
        encoder.header(&mut out.pending);
        let mut row = 0;
        while row < total {
            if job.is_cancelled() {
                out.discard().await;
                return JobOutcome::Cancelled;
            }
            let end = total.min(row + LOADED_BATCH);
            {
                let r = result.read();
                let mut cells: Vec<Cell<'_>> = Vec::with_capacity(columns.len());
                for i in row..end {
                    cells.clear();
                    cells.extend(
                        (0..columns.len()).map(|c| r.rows.cell(i, c).unwrap_or(Cell::Null)),
                    );
                    encoder.row(&cells, &mut out.pending);
                }
            }
            row = end;
            if let Err(e) = out.flush(false).await {
                out.discard().await;
                return JobOutcome::Failed(e);
            }
            job.progress(JobProgress {
                rows: row as u64,
                bytes: out.written(),
            });
        }
        encoder.footer(&mut out.pending);
        let bytes = out.written();
        match out.finish().await {
            Ok(path) => {
                job.progress(JobProgress {
                    rows: total as u64,
                    bytes,
                });
                JobOutcome::Exported {
                    rows: total as u64,
                    path,
                }
            }
            Err(e) => JobOutcome::Failed(e),
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the job, session, I/O, database, SQL, format and path are independent values of one export run; grouping them would need a struct built at the single call site"
    )]
    async fn export_rerun(
        self: &Arc<Self>,
        job: &JobControl,
        key: &SessionKey,
        io: &Arc<SessionIo>,
        database: Option<&str>,
        sql: &str,
        format: TextFormat,
        path: PathBuf,
    ) -> JobOutcome {
        if job.is_cancelled() {
            return JobOutcome::Cancelled;
        }
        let conn = match self.session_connection(key, io, database).await {
            Ok(conn) => conn,
            Err(e) => return JobOutcome::Failed(e),
        };
        let Some(rel) = conn.relational() else {
            return JobOutcome::Failed(DriverError::new(
                ErrorKind::Unsupported,
                "this connection does not run SQL",
            ));
        };
        // Review: an export must never run a statement that changes data a second time.
        if rel.dialect().syntax().classify_script(sql) != StatementClass::Read {
            return JobOutcome::Failed(DriverError::new(
                ErrorKind::Permission,
                "Only a statement that only reads can be re-run for an export; export the \
                 loaded rows instead",
            ));
        }
        job.set_cancel(Some(conn.cancel_handle()));
        let mut stream = match rel.execute(sql).await {
            Ok(Execution::Rows(stream)) => stream,
            Ok(Execution::Affected(_)) => {
                return JobOutcome::Failed(DriverError::new(
                    ErrorKind::Other,
                    "the statement returned no rows to export",
                ));
            }
            Err(e) => {
                self.on_error(key, io, &e);
                return cancelled_or(job, e);
            }
        };
        let outcome = self
            .stream_to_file(job, stream.as_mut(), rel.dialect(), format, path)
            .await;
        let _ = stream.close().await;
        job.set_cancel(None);
        if let JobOutcome::Failed(e) = &outcome {
            self.on_error(key, io, e);
        }
        outcome
    }

    async fn stream_to_file(
        &self,
        job: &JobControl,
        stream: &mut dyn RowStream,
        dialect: &dyn Dialect,
        format: TextFormat,
        path: PathBuf,
    ) -> JobOutcome {
        let columns = stream.columns();
        let mut out = match OutFile::create(path).await {
            Ok(out) => out,
            Err(e) => return JobOutcome::Failed(e),
        };
        let mut encoder = Encoder::new(format, &columns, Some(dialect)).with_spreadsheet_safe();
        if let Some(formats) = self.export_formats.lock().clone() {
            encoder = encoder.with_formats(formats, &columns);
        }
        encoder.header(&mut out.pending);
        let mut rows = 0u64;
        loop {
            if job.is_cancelled() {
                out.discard().await;
                return JobOutcome::Cancelled;
            }
            let chunk = match stream.next_chunk(EXPORT_CHUNK).await {
                Ok(Some(chunk)) => chunk,
                Ok(None) => break,
                Err(e) => {
                    out.discard().await;
                    return cancelled_or(job, e);
                }
            };
            let mut cells: Vec<Cell<'_>> = Vec::with_capacity(columns.len());
            for i in 0..chunk.len() {
                cells.clear();
                cells.extend((0..columns.len()).map(|c| chunk.cell(i, c)));
                encoder.row(&cells, &mut out.pending);
            }
            rows += chunk.len() as u64;
            if let Err(e) = out.flush(false).await {
                out.discard().await;
                return JobOutcome::Failed(e);
            }
            job.progress(JobProgress {
                rows,
                bytes: out.written(),
            });
        }
        if job.is_cancelled() {
            out.discard().await;
            return JobOutcome::Cancelled;
        }
        encoder.footer(&mut out.pending);
        let bytes = out.written();
        match out.finish().await {
            Ok(path) => {
                job.progress(JobProgress { rows, bytes });
                JobOutcome::Exported { rows, path }
            }
            Err(e) => JobOutcome::Failed(e),
        }
    }

    /// Writes `rows` into `target`: creates it first when `create` says so, then inserts (or
    /// upserts) every mapped row in one transaction, or in one per batch.
    #[expect(
        clippy::too_many_arguments,
        reason = "the job, session, I/O, row source, target, mapping, options and optional new table are independent borrows of the transfer pipeline; grouping them would need a struct built at the single call site"
    )]
    pub(super) async fn import(
        self: &Arc<Self>,
        job: &JobControl,
        key: &SessionKey,
        io: &Arc<SessionIo>,
        rows: RowSource<'_>,
        target: &TableRef,
        mapping: &[ColumnMapping],
        options: &ImportOptions,
        create: Option<NewTable>,
    ) -> JobOutcome {
        job.progress(JobProgress { rows: 0, bytes: 0 });
        let conn = match self
            .session_connection(key, io, target.database.as_deref())
            .await
        {
            Ok(conn) => conn,
            Err(e) => return JobOutcome::Failed(e),
        };
        {
            let mut inner = self.inner.lock();
            let transactions = inner.supports_transactions(&key.conn);
            let Some(s) = inner.session(key, io) else {
                return JobOutcome::Failed(not_connected());
            };
            if s.tx.read_only {
                return JobOutcome::Failed(DriverError::new(ErrorKind::Permission, READ_ONLY));
            }
            if !transactions {
                return JobOutcome::Failed(DriverError::new(
                    ErrorKind::Unsupported,
                    "sqlr cannot load rows into this database yet: its driver has no transactions",
                ));
            }
            if s.tx.is_open() {
                return JobOutcome::Failed(DriverError::new(
                    ErrorKind::Other,
                    "A transaction is open on this session; commit or roll back first",
                ));
            }
        }
        let Some(rel) = conn.relational() else {
            return JobOutcome::Failed(DriverError::new(
                ErrorKind::Unsupported,
                "this connection does not run SQL",
            ));
        };
        let dialect = rel.dialect();
        let local = TableRef {
            database: None,
            ..target.clone()
        };
        // The user's own statement may create the table only where it is missing.
        let existed = create.is_some() && rel.describe(&local).await.is_ok();
        if let Some(new) = &create {
            let statements = match &new.ddl {
                Some(ddl) => write_table::split_statements(dialect, ddl),
                None => match write_table::create_table_statements(
                    dialect,
                    &new.from_dialect,
                    &new.to_dialect,
                    &local,
                    &new.columns,
                ) {
                    Ok((statements, warnings)) => {
                        for warning in warnings {
                            job.log(warning);
                        }
                        statements
                    }
                    Err(e) => return JobOutcome::Failed(e),
                },
            };
            for sql in statements {
                job.log(sql.clone());
                if let Err(e) = run_sql(&conn, &sql).await {
                    self.on_error(key, io, &e);
                    return cancelled_or(job, e);
                }
            }
        }
        let committed = AtomicU64::new(0);
        let outcome = self
            .load_rows(
                job, key, io, rows, &conn, &local, mapping, options, &committed,
            )
            .await;
        // A new table is part of the load: when nothing reached it, it goes too, so that the
        // same transfer can run again.
        if create.is_some()
            && !existed
            && matches!(outcome, JobOutcome::Failed(_) | JobOutcome::Cancelled)
            && committed.load(Ordering::Relaxed) == 0
        {
            job.set_cancel(None);
            let table = dialect.qualified(&local);
            match run_sql(&conn, &format!("DROP TABLE {table}")).await {
                Ok(()) => job.log("The new table was dropped again: no row reached it"),
                Err(e) => job.log(format!("The new table stays, empty: {}", e.message)),
            }
        }
        outcome
    }

    /// Writes `rows` into the existing table `local` of `conn` and counts in `committed` the
    /// rows that stay whatever happens next.
    #[expect(
        clippy::too_many_arguments,
        reason = "the job, session, I/O, row source, connection, target, mapping, options and count are independent borrows of one load; grouping them would need a struct built at the single call site"
    )]
    async fn load_rows(
        self: &Arc<Self>,
        job: &JobControl,
        key: &SessionKey,
        io: &Arc<SessionIo>,
        rows: RowSource<'_>,
        conn: &Arc<dyn Connection>,
        local: &TableRef,
        mapping: &[ColumnMapping],
        options: &ImportOptions,
        committed: &AtomicU64,
    ) -> JobOutcome {
        let RowSource {
            reader,
            columns: source_columns,
            path,
            kind,
        } = rows;
        let Some(rel) = conn.relational() else {
            return JobOutcome::Failed(not_connected());
        };
        let dialect = rel.dialect();
        let info = match rel.describe(local).await {
            Ok(info) => info,
            Err(e) => return JobOutcome::Failed(e),
        };
        // Without a mapping, source columns go to the table's columns of the same name.
        let by_name: Vec<ColumnMapping>;
        let mapping = match source_columns {
            Some(names) if mapping.is_empty() => {
                by_name = names
                    .iter()
                    .enumerate()
                    .filter_map(|(i, n)| {
                        let column = info
                            .columns
                            .iter()
                            .find(|c| c.name.eq_ignore_ascii_case(&n.name))?;
                        Some(ColumnMapping::new(i, Some(column.name.clone())))
                    })
                    .collect();
                &by_name[..]
            }
            _ => mapping,
        };
        let columns = match mapped_columns(&info, mapping, source_columns) {
            Ok(columns) => columns,
            Err(e) => {
                return JobOutcome::Failed(DriverError::new(ErrorKind::Other, e.to_string()));
            }
        };
        let table = dialect.qualified(local);
        let names: Vec<String> = columns
            .iter()
            .map(|c| dialect.quote_ident(&c.name))
            .collect();
        let placeholders: Vec<String> = (1..=columns.len())
            .map(|i| dialect.placeholder(i))
            .collect();
        let automatic = columns
            .iter()
            .any(|c| info.column(&c.name).is_some_and(|c| c.automatic));
        let clause = if automatic {
            dialect.insert_automatic_clause()
        } else {
            ""
        };
        let mut insert = format!(
            "INSERT INTO {table} ({}){clause} VALUES ({})",
            names.join(", "),
            placeholders.join(", ")
        );
        if let Some(upsert_key) = &options.upsert_key {
            if let Some(missing) = upsert_key
                .iter()
                .find(|k| !columns.iter().any(|c| c.name.eq_ignore_ascii_case(k)))
            {
                return JobOutcome::Failed(DriverError::new(
                    ErrorKind::Other,
                    format!("The upsert key column \"{missing}\" is not among the mapped columns"),
                ));
            }
            let update: Vec<String> = columns
                .iter()
                .filter(|c| !upsert_key.iter().any(|k| k.eq_ignore_ascii_case(&c.name)))
                .map(|c| c.name.clone())
                .collect();
            let raw: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
            let upsert = if clause.is_empty() {
                dialect.upsert_row_sql(&table, &raw, &placeholders, upsert_key, &update)
            } else {
                dialect.upsert_sql(&insert, upsert_key, &update)
            };
            insert = match upsert {
                Some(sql) => sql,
                None => {
                    return JobOutcome::Failed(DriverError::new(
                        ErrorKind::Unsupported,
                        "This connection cannot upsert",
                    ));
                }
            };
        }
        // Many rows in one statement: a trip to the server for each group instead of each row.
        // A refused group is undone, then written row by row to name the bad ones.
        let mut group = match dialect.many_rows_params() {
            Some(params) if dialect.has_savepoints() => {
                (params / columns.len()).clamp(1, GROUP_ROWS)
            }
            _ => 1,
        };
        if group > 1
            && let Some((sql, params)) = dialect.undoes_statements_sql(local)
            && !returns_a_row(rel, &sql, &params).await
        {
            group = 1;
        }
        let tuples = |rows: usize| {
            (0..rows)
                .map(|row| {
                    let first = row * columns.len() + 1;
                    let row: Vec<String> = (first..first + columns.len())
                        .map(|i| dialect.placeholder(i))
                        .collect();
                    format!("({})", row.join(", "))
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        let update: Vec<String> = columns
            .iter()
            .filter(|c| {
                options
                    .upsert_key
                    .iter()
                    .flatten()
                    .all(|k| !k.eq_ignore_ascii_case(&c.name))
            })
            .map(|c| c.name.clone())
            .collect();
        let insert_many = |rows: usize| {
            let insert = format!(
                "INSERT INTO {table} ({}){clause} VALUES {}",
                names.join(", "),
                tuples(rows)
            );
            match &options.upsert_key {
                Some(key) => dialect.upsert_sql(&insert, key, &update),
                None => Some(insert),
            }
        };
        let toggle = if options.disable_constraints {
            match dialect.constraints_toggle_sql() {
                Some(toggle) => Some(toggle),
                None => {
                    return JobOutcome::Failed(DriverError::new(
                        ErrorKind::Unsupported,
                        "This connection cannot switch its constraints off for a load",
                    ));
                }
            }
        } else {
            None
        };
        // The session's own settings the load relies on, set for its length.
        let own_values = automatic
            .then(|| dialect.load_automatic_sql(&table))
            .flatten();
        let session: Vec<_> = dialect
            .load_session_sql()
            .into_iter()
            .chain(own_values)
            .collect();
        for (set, _) in &session {
            for sql in set {
                if let Err(e) = run_sql(conn, sql).await {
                    return JobOutcome::Failed(DriverError::new(
                        e.kind,
                        format!("Could not prepare the session: {}", e.message),
                    ));
                }
            }
        }
        if let Some((off, _)) = &toggle {
            for sql in off {
                if let Err(e) = run_sql(conn, sql).await {
                    return JobOutcome::Failed(DriverError::new(
                        e.kind,
                        format!("Could not switch constraints off: {}", e.message),
                    ));
                }
            }
        }
        let checked: Vec<(&str, &str)> = columns
            .iter()
            .map(|c| {
                let ty = info.column(&c.name).map_or("", |i| i.type_name.as_str());
                (c.name.as_str(), ty)
            })
            .collect();
        let unfit = options
            .skip_bad_rows
            .then(|| dialect.unfit_values_sql(&checked))
            .flatten();
        let load = Load {
            shared: self,
            job,
            key,
            io,
            conn,
            table: &table,
            columns: &columns,
            insert: &insert,
            unfit: unfit.as_deref(),
            group,
            insert_many: &insert_many,
            options,
            source: source_columns,
            kind,
            committed,
        };
        let mut outcome = load.run(reader, path).await;
        // Constraints come back on whatever happened, cancel included: a cancel aimed at
        // the load must not land on the statements that restore them.
        job.set_cancel(None);
        if let Some((_, on)) = &toggle {
            for sql in on {
                if let Err(e) = run_sql(conn, sql).await {
                    job.log(format!(
                        "Could not switch constraints back on: {}",
                        e.message
                    ));
                }
            }
        }
        for (_, reset) in &session {
            for sql in reset {
                if let Err(e) = run_sql(conn, sql).await {
                    job.log(format!("Could not restore the session: {}", e.message));
                }
            }
        }
        let wrote = match &outcome {
            JobOutcome::Imported { written, .. } => *written > 0,
            _ => committed.load(Ordering::Relaxed) > 0,
        };
        if wrote {
            let numbered = columns
                .iter()
                .filter(|c| info.column(&c.name).is_some_and(|c| c.automatic));
            for column in numbered {
                let Some(note) = move_counter(rel, &table, &column.name).await else {
                    continue;
                };
                job.log(note.clone());
                if let JobOutcome::Imported { notes, .. } = &mut outcome {
                    notes.push(note);
                }
            }
            // The explorer shows how many rows a table has.
            self.refresh_loaded_nodes(&key.conn);
        }
        outcome
    }

    /// Encodes `rows` × `cols` of a result on a blocking thread, taking the result's lock
    /// for one batch of rows at a time.
    async fn copy(
        &self,
        job: &JobControl,
        q: QueryId,
        rows: Vec<usize>,
        cols: Vec<usize>,
        format: TextFormat,
    ) -> JobOutcome {
        let Some(result) = self.result(q) else {
            return JobOutcome::Failed(DriverError::new(ErrorKind::Other, "the result is closed"));
        };
        let conn = self.result_connection(q);
        let job = job.clone();
        let encoded = tokio::task::spawn_blocking(move || {
            let dialect = conn
                .as_ref()
                .and_then(|c| c.relational())
                .map(|r| r.dialect());
            let columns: Vec<ColumnMeta> = {
                let r = result.read();
                let all = r.rows.columns();
                cols.iter().filter_map(|&c| all.get(c).cloned()).collect()
            };
            let mut encoder = Encoder::new(format, &columns, dialect).with_spreadsheet_safe();
            let mut out = String::new();
            encoder.header(&mut out);
            for batch in rows.chunks(LOADED_BATCH) {
                if job.is_cancelled() {
                    return None;
                }
                let r = result.read();
                let mut cells: Vec<Cell<'_>> = Vec::with_capacity(cols.len());
                for &row in batch {
                    cells.clear();
                    cells.extend(
                        cols.iter()
                            .map(|&c| r.rows.cell(row, c).unwrap_or(Cell::Null)),
                    );
                    encoder.row(&cells, &mut out);
                }
            }
            encoder.footer(&mut out);
            job.progress(JobProgress {
                rows: rows.len() as u64,
                bytes: out.len() as u64,
            });
            Some(out)
        })
        .await;
        match encoded {
            Ok(Some(text)) => JobOutcome::Copied(text),
            Ok(None) => JobOutcome::Cancelled,
            Err(e) => JobOutcome::Failed(DriverError::new(ErrorKind::Other, e.to_string())),
        }
    }
}

/// The most rows of one `INSERT`: more save little, and are written again when one is bad.
const GROUP_ROWS: usize = 100;
/// The most bytes of one `INSERT`, unless one row alone holds more: a server closes the
/// connection on a statement over its limit.
const GROUP_BYTES: usize = 1024 * 1024;

/// Whether `sql` returns a row; not when it fails.
async fn returns_a_row(rel: &dyn sqlr_core::RelationalConn, sql: &str, params: &[Value]) -> bool {
    let Ok(Execution::Rows(mut rows)) = rel.execute_with(sql, params).await else {
        return false;
    };
    let chunk = rows.next_chunk(1).await;
    let _ = rows.close().await;
    matches!(chunk, Ok(Some(chunk)) if !chunk.is_empty())
}

/// The first column of the rows `sql` returns; none when it fails.
async fn first_texts(
    rel: &dyn sqlr_core::RelationalConn,
    sql: &str,
    params: &[Value],
) -> Vec<String> {
    let Ok(Execution::Rows(mut rows)) = rel.execute_with(sql, params).await else {
        return Vec::new();
    };
    let chunk = rows.next_chunk(1000).await;
    let _ = rows.close().await;
    let Ok(Some(chunk)) = chunk else {
        return Vec::new();
    };
    (0..chunk.len())
        .map(|row| Value::from_cell(chunk.cell(0, row)).display().to_string())
        .collect()
}

/// Moves the server's own counter of `column` past the numbers the load wrote, so that the
/// next row does not repeat one. What happened, in a sentence; `None` when there was nothing
/// to do.
async fn move_counter(
    rel: &dyn sqlr_core::RelationalConn,
    table: &str,
    column: &str,
) -> Option<String> {
    let (sql, params) = rel.dialect().move_counter_sql(table, column)?;
    let next = async {
        let Execution::Rows(mut rows) = rel.execute_with(&sql, &params).await? else {
            return Ok(None);
        };
        let chunk = rows.next_chunk(1).await?;
        rows.close().await?;
        Ok::<_, DriverError>(
            chunk
                .filter(|c| !c.is_empty())
                .map(|c| Value::from_cell(c.cell(0, 1)).display().to_string()),
        )
    };
    match next.await {
        Ok(next) => next.map(|next| format!("New rows go on from {next} in \"{column}\"")),
        Err(e) => Some(format!(
            "The numbers of new rows in \"{column}\" may repeat the loaded ones: {}",
            e.message
        )),
    }
}

/// The import's transaction on one connection.
struct ImportTx<'a> {
    shared: &'a Arc<Shared>,
    key: &'a SessionKey,
    io: &'a Arc<SessionIo>,
    conn: &'a Arc<dyn Connection>,
}

impl ImportTx<'_> {
    async fn run(&mut self, sql: &str) -> Result<(), DriverError> {
        let outcome = run_sql(self.conn, sql).await;
        if let Err(e) = &outcome {
            self.shared.on_error(self.key, self.io, e);
        }
        outcome
    }

    async fn insert(&mut self, sql: &str, params: &[Value]) -> Result<(), DriverError> {
        let rel = self.conn.relational().ok_or_else(not_connected)?;
        match rel.execute_with(sql, params).await {
            Ok(Execution::Affected(_)) => Ok(()),
            Ok(Execution::Rows(mut rows)) => {
                let _ = rows.close().await;
                Ok(())
            }
            Err(e) => {
                self.shared.on_error(self.key, self.io, &e);
                Err(e)
            }
        }
    }

    async fn rollback(&mut self) {
        // A stop of the load can hit this very statement and leave the transaction open: the
        // second try finds the stop spent, or no transaction, which is as good.
        if run_sql(self.conn, "ROLLBACK").await.is_err() {
            let _ = run_sql(self.conn, "ROLLBACK").await;
        }
    }
}

/// `Cancelled` when the job was cancelled (the error is the interrupted statement's), else
/// `Failed(e)`.
fn cancelled_or(job: &JobControl, e: DriverError) -> JobOutcome {
    if job.is_cancelled() || e.kind == ErrorKind::Cancelled {
        JobOutcome::Cancelled
    } else {
        JobOutcome::Failed(e)
    }
}

/// The mapped source columns with their conversions.
fn mapped_columns(
    info: &TableInfo,
    mapping: &[ColumnMapping],
    source: Option<&[ColumnMeta]>,
) -> Result<Vec<MappedColumn>, MappingError> {
    let mut columns: Vec<MappedColumn> = Vec::new();
    for m in mapping {
        let Some(name) = &m.target else {
            continue;
        };
        let column = info
            .column(name)
            .ok_or_else(|| MappingError::UnknownColumn {
                table: info.table.name.clone(),
                column: name.clone(),
            })?;
        if columns.iter().any(|c| &c.name == name) {
            return Err(MappingError::MappedTwice {
                column: name.clone(),
            });
        }
        let target = Target::of(m.target_type.as_deref().unwrap_or(&column.type_name));
        columns.push(MappedColumn {
            src: m.source,
            array: source
                .and_then(|s| s.get(m.source))
                .filter(|_| target == Target::Json)
                .map(|s| s.type_name.clone()),
            name: column.name.clone(),
            target,
            transform: m.transform.clone(),
        });
    }
    if columns.is_empty() {
        return Err(MappingError::NothingMapped);
    }
    Ok(columns)
}

/// What a table load needs once the table and the mapping are settled.
struct Load<'a> {
    shared: &'a Arc<Shared>,
    job: &'a JobControl,
    key: &'a SessionKey,
    io: &'a Arc<SessionIo>,
    conn: &'a Arc<dyn Connection>,
    table: &'a str,
    columns: &'a [MappedColumn],
    /// Inserts one row.
    insert: &'a str,
    /// Names the columns one row's values do not fit, where the server would end the
    /// transaction over them.
    unfit: Option<&'a str>,
    /// The most rows of one statement.
    group: usize,
    /// Inserts this many rows.
    insert_many: &'a (dyn Fn(usize) -> Option<String> + Sync),
    options: &'a ImportOptions,
    source: Option<&'a [ColumnMeta]>,
    kind: RowKind,
    /// The rows that stay whatever happens next.
    committed: &'a AtomicU64,
}

impl Load<'_> {
    /// The row loop: converts each row, inserts it (inside a savepoint when bad rows are
    /// skipped), commits per batch or once, and reports what happened.
    async fn run(&self, reader: mpsc::Receiver<RowBatch>, path: Option<&Path>) -> JobOutcome {
        let mut rejects = self.options.rejected_file.clone().map(|p| {
            let names = self
                .source
                .map(|s| s.iter().map(|c| c.name.clone()).collect());
            RejectedFile::new(p, names)
        });
        let outcome = self.run_rows(reader, path, &mut rejects).await;
        // The rejected rows are on disk whatever became of the load: that is when the user
        // needs them.
        if let Some(file) = rejects
            && let Err(e) = file.finish().await
        {
            self.job.log(e.message);
        }
        outcome
    }

    async fn run_rows(
        &self,
        mut reader: mpsc::Receiver<RowBatch>,
        path: Option<&Path>,
        rejects: &mut Option<RejectedFile>,
    ) -> JobOutcome {
        let Self {
            job,
            conn,
            table,
            options,
            ..
        } = *self;
        let Some(rel) = conn.relational() else {
            return JobOutcome::Failed(not_connected());
        };
        let begin = rel.dialect().begin_sql();
        job.set_cancel(Some(conn.cancel_handle()));

        let mut session = ImportTx {
            shared: self.shared,
            key: self.key,
            io: self.io,
            conn,
        };
        if let Err(e) = session.run(begin).await {
            return JobOutcome::Failed(e);
        }
        if options.truncate_first
            && let Err(e) = session.run(&format!("DELETE FROM {table}")).await
        {
            session.rollback().await;
            return cancelled_or(job, e);
        }
        let mut read = 0u64;
        let mut tally = Tally::default();
        let mut waiting: Vec<WaitingRow> = Vec::new();
        let mut waiting_bytes = 0;
        // The engine reads and writes at most 10,000 rows per batch; committing must not
        // wait for more than the dialog asked for or than one batch holds.
        let batch = options.batch.clamp(1, 10_000);
        // Rows arrive in batches while the source is read (a file on a blocking thread).
        while let Some(chunk) = reader.recv().await {
            let rows = match chunk {
                Ok(rows) => rows,
                Err(TransferFileError::LongRow {
                    line,
                    row,
                    expected,
                }) if options.skip_bad_rows => {
                    read += 1;
                    waiting_bytes = 0;
                    let written = std::mem::take(&mut waiting);
                    let mut step = self.write(&mut session, written, &mut tally, rejects).await;
                    if step.is_continue() {
                        let reason = format!("{} fields, expected {expected}", row.len());
                        step = self
                            .refuse(&mut session, line, &row, reason, &mut tally, rejects)
                            .await;
                    }
                    if let ControlFlow::Break(outcome) = step {
                        return *outcome;
                    }
                    continue;
                }
                Err(e) => {
                    session.rollback().await;
                    return JobOutcome::Failed(DriverError::new(
                        ErrorKind::Other,
                        format!("{e}{}", tally.kept_note()),
                    ));
                }
            };
            for (line, row) in rows {
                read += 1;
                if job.is_cancelled() {
                    return self.cancelled(&mut session, &tally).await;
                }
                match self.values_of(&row) {
                    Ok(params) => {
                        waiting_bytes += params.iter().map(value_bytes).sum::<usize>();
                        waiting.push(WaitingRow { line, row, params });
                    }
                    Err(reason) => {
                        waiting_bytes = 0;
                        // The rows are written, and refused, in their order.
                        let written = std::mem::take(&mut waiting);
                        let mut step = self.write(&mut session, written, &mut tally, rejects).await;
                        if step.is_continue() {
                            step = self
                                .refuse(
                                    &mut session,
                                    line,
                                    &row,
                                    reason.to_string(),
                                    &mut tally,
                                    rejects,
                                )
                                .await;
                        }
                        if let ControlFlow::Break(outcome) = step {
                            return *outcome;
                        }
                    }
                }
                let full = options.commit_per_batch && tally.in_batch + waiting.len() >= batch;
                if waiting.len() >= self.group || waiting_bytes >= GROUP_BYTES || full {
                    waiting_bytes = 0;
                    let rows = std::mem::take(&mut waiting);
                    let step = self.write(&mut session, rows, &mut tally, rejects).await;
                    if let ControlFlow::Break(outcome) = step {
                        return *outcome;
                    }
                }
                if options.commit_per_batch && tally.in_batch >= batch {
                    let next = match session.run("COMMIT").await {
                        Ok(()) => session.run(begin).await,
                        Err(e) => Err(e),
                    };
                    if let Err(e) = next {
                        session.rollback().await;
                        return JobOutcome::Failed(e);
                    }
                    tally.committed = tally.written;
                    self.committed.store(tally.written, Ordering::Relaxed);
                    self.job.set_kept(tally.written);
                    tally.in_batch = 0;
                }
                if read.is_multiple_of(100) {
                    job.progress(JobProgress {
                        rows: read,
                        bytes: 0,
                    });
                }
            }
        }
        let step = self.write(&mut session, waiting, &mut tally, rejects).await;
        if let ControlFlow::Break(outcome) = step {
            return *outcome;
        }
        if let Err(e) = session.run("COMMIT").await {
            session.rollback().await;
            return JobOutcome::Failed(e);
        }
        job.set_cancel(None);
        let bytes = match path {
            Some(path) => tokio::fs::metadata(path).await.map_or(0, |m| m.len()),
            None => 0,
        };
        job.progress(JobProgress { rows: read, bytes });
        JobOutcome::Imported {
            read,
            written: tally.written,
            rejected: tally.rejected,
            notes: Vec::new(),
        }
    }

    /// The values of a source row, converted to the types of the target's columns.
    fn values_of(&self, row: &[Value]) -> Result<Vec<Value>, ConvertError> {
        self.columns
            .iter()
            .map(|c| {
                let mut value = row.get(c.src).cloned().unwrap_or(Value::Null);
                if let Some(transform) = &c.transform {
                    value = apply_transform(value, transform);
                }
                if c.target == Target::Json && self.kind.has_json_strings() {
                    value = json_string(value);
                }
                if let (Some(ty), Value::Text(text)) = (&c.array, &value)
                    && let Some(json) = sqlr_core::transfer::array_as_json(ty, text)
                {
                    value = Value::Text(json);
                }
                convert(&c.name, value, c.target)
            })
            .collect()
    }

    /// Ends a cancelled load.
    async fn cancelled(&self, session: &mut ImportTx<'_>, tally: &Tally) -> JobOutcome {
        session.rollback().await;
        if tally.committed > 0 {
            self.job.log(format!(
                "{} committed by earlier batches stay",
                sqlr_core::counted(tally.committed, "row")
            ));
        }
        JobOutcome::Cancelled
    }

    /// Writes `rows`: in one statement when they are many, else, or when the server refuses
    /// it, one by one.
    async fn write(
        &self,
        session: &mut ImportTx<'_>,
        rows: Vec<WaitingRow>,
        tally: &mut Tally,
        rejects: &mut Option<RejectedFile>,
    ) -> LoadStep {
        if rows.len() > 1
            && let Some(sql) = (self.insert_many)(rows.len())
        {
            let params: Vec<Value> = rows.iter().flat_map(|r| r.params.clone()).collect();
            if self
                .try_insert(session, &sql, &params, rows[0].line, true, tally)
                .await?
                .is_none()
            {
                tally.written += rows.len() as u64;
                tally.in_batch += rows.len();
                return ControlFlow::Continue(());
            }
        }
        for WaitingRow { line, row, params } in rows {
            if self.job.is_cancelled() {
                return stop(self.cancelled(session, tally).await);
            }
            let protected = self.options.skip_bad_rows && self.has_savepoints();
            let unfit = match (self.unfit, self.conn.relational()) {
                (Some(sql), Some(rel)) => first_texts(rel, sql, &params).await,
                _ => Vec::new(),
            };
            if !unfit.is_empty() {
                let reason = format!("The value does not fit {}", unfit.join(", "));
                self.refuse(session, line, &row, reason, tally, rejects)
                    .await?;
                continue;
            }
            let refused = self
                .try_insert(session, self.insert, &params, line, protected, tally)
                .await?;
            let Some(e) = refused else {
                tally.written += 1;
                tally.in_batch += 1;
                continue;
            };
            if self.options.skip_bad_rows && !protected {
                // The failed row may have ended the transaction, and nothing undoes it alone.
                session.rollback().await;
                return stop(JobOutcome::Failed(DriverError::new(
                    e.kind,
                    format!(
                        "Line {line}: {}; without savepoints this database cannot skip a row \
                         it refuses{}",
                        e.message.trim_end_matches('.'),
                        tally.kept_note()
                    ),
                )));
            }
            self.refuse(session, line, &row, e.message, tally, rejects)
                .await?;
        }
        ControlFlow::Continue(())
    }

    fn has_savepoints(&self) -> bool {
        self.conn
            .relational()
            .is_some_and(|r| r.dialect().has_savepoints())
    }

    /// Runs one `INSERT`, inside a savepoint when `protected`, and answers why the server
    /// refused it: a protected one is undone then. What ends the load breaks, and names `line`,
    /// its first, when it took the transaction along.
    async fn try_insert(
        &self,
        session: &mut ImportTx<'_>,
        sql: &str,
        params: &[Value],
        line: u64,
        protected: bool,
        tally: &Tally,
    ) -> ControlFlow<Box<JobOutcome>, Option<DriverError>> {
        let Some(rel) = self.conn.relational() else {
            return stop(JobOutcome::Failed(not_connected()));
        };
        let dialect = rel.dialect();
        if protected && let Err(e) = session.run(&dialect.savepoint_sql("sqlr_row")).await {
            session.rollback().await;
            return stop(cancelled_or(self.job, e));
        }
        let refused = match session.insert(sql, params).await {
            Ok(()) => None,
            Err(_) if self.job.is_cancelled() => {
                return stop(self.cancelled(session, tally).await);
            }
            Err(e) if e.kind == ErrorKind::Connection => {
                session.rollback().await;
                return stop(cancelled_or(self.job, e));
            }
            Err(e) => Some(e),
        };
        if protected {
            let undone = match &refused {
                Some(_) => session.run(&dialect.rollback_to_sql("sqlr_row")).await,
                None => Ok(()),
            };
            // A server without RELEASE keeps the savepoint until the transaction ends:
            // nothing to run.
            let ended = match (undone, dialect.release_savepoint_sql("sqlr_row")) {
                (Ok(()), Some(release)) => session.run(&release).await,
                (undone, _) => undone,
            };
            if let Err(e) = ended {
                session.rollback().await;
                let e = match refused {
                    // The server's reason for the row, not for the lost savepoint.
                    Some(why) if e.kind != ErrorKind::Connection => DriverError::new(
                        why.kind,
                        format!(
                            "{} {line}: {}; the server ended the transaction over it, so the row \
                             cannot be skipped{}",
                            self.kind.numbers(),
                            why.message.trim_end_matches('.'),
                            tally.kept_note()
                        ),
                    ),
                    _ => e,
                };
                return stop(cancelled_or(self.job, e));
            }
        }
        ControlFlow::Continue(refused)
    }

    /// Takes note of a row that cannot be written, or ends the load with it.
    async fn refuse(
        &self,
        session: &mut ImportTx<'_>,
        line: u64,
        row: &[Value],
        reason: String,
        tally: &mut Tally,
        rejects: &mut Option<RejectedFile>,
    ) -> LoadStep {
        let said = reason.trim_end_matches('.').to_string();
        if !self.options.skip_bad_rows {
            session.rollback().await;
            return stop(JobOutcome::Failed(DriverError::new(
                ErrorKind::Other,
                format!(
                    "{} {line}: {said}{}",
                    self.kind.numbers(),
                    tally.kept_note()
                ),
            )));
        }
        tally.rejected_count += 1;
        if tally.rejected.len() < MAX_REJECTED {
            tally.rejected.push((line, reason.clone()));
        }
        if let Some(file) = rejects.as_mut()
            && let Err(e) = file.add(line, &reason, row).await
        {
            session.rollback().await;
            return stop(JobOutcome::Failed(e));
        }
        let count = tally.rejected_count;
        if self.options.max_rejected.is_some_and(|max| count >= max) {
            session.rollback().await;
            return stop(JobOutcome::Failed(DriverError::new(
                ErrorKind::Other,
                format!(
                    "Stopped after {count} rejected {} ({} {line}: {said}){}",
                    if count == 1 { "row" } else { "rows" },
                    self.kind.numbers().to_lowercase(),
                    tally.kept_note()
                ),
            )));
        }
        ControlFlow::Continue(())
    }
}

/// A step of a load: `Break` with the outcome that ends it.
type LoadStep = ControlFlow<Box<JobOutcome>>;

fn stop<T>(outcome: JobOutcome) -> ControlFlow<Box<JobOutcome>, T> {
    ControlFlow::Break(Box::new(outcome))
}

/// A row of the source that is converted and not written yet.
struct WaitingRow {
    line: u64,
    /// As read, for the rejected rows.
    row: Vec<Value>,
    params: Vec<Value>,
}

/// About how many bytes `value` takes in a statement.
fn value_bytes(value: &Value) -> usize {
    match value {
        Value::Text(text) => text.len(),
        Value::Bytes(bytes) => bytes.len(),
        _ => 16,
    }
}

/// What a load did so far.
#[derive(Default)]
struct Tally {
    written: u64,
    /// The rows that stay whatever happens next.
    committed: u64,
    /// Written since the last commit.
    in_batch: usize,
    rejected: Vec<(u64, String)>,
    rejected_count: u64,
}

impl Tally {
    fn kept_note(&self) -> String {
        match self.committed {
            0 => "; nothing was written".to_string(),
            n => format!(
                "; {} committed by earlier batches stay",
                sqlr_core::counted(n, "row")
            ),
        }
    }
}

/// A source column bound to a target column: the conversion it gets on the way.
struct MappedColumn {
    src: usize,
    /// The source column's type when it is an array that the target keeps as JSON.
    array: Option<String>,
    name: String,
    target: Target,
    transform: Option<Transform>,
}

/// The table a transfer creates: the source's columns and dialect, for the type mapping.
pub(crate) struct NewTable {
    /// The user's `CREATE TABLE`, replacing the generated one.
    pub ddl: Option<String>,
    /// The source's dialect id (`postgres`, `mysql`, `sqlite`) or `file`.
    pub from_dialect: String,
    pub to_dialect: String,
    /// `(name, source type, forced type)` of each column the table gets.
    pub columns: Vec<(String, String, Option<String>)>,
}

/// Writes `text` to `path` (through a partial file, like an export).
/// Copies an engine-produced file (the rejected rows of an import) to `to`.
async fn copy_file(from: PathBuf, to: PathBuf) -> JobOutcome {
    match tokio::fs::copy(&from, &to).await {
        Ok(_) => JobOutcome::Exported { rows: 0, path: to },
        Err(e) => JobOutcome::Failed(DriverError::new(
            ErrorKind::Other,
            format!("Could not save the rejected rows: {e}"),
        )),
    }
}

async fn save_text(path: PathBuf, text: String) -> JobOutcome {
    let lines = text.lines().count() as u64;
    let mut out = match OutFile::create(path).await {
        Ok(out) => out,
        Err(e) => return JobOutcome::Failed(e),
    };
    out.pending = text;
    match out.finish().await {
        Ok(path) => JobOutcome::Exported { rows: lines, path },
        Err(e) => JobOutcome::Failed(e),
    }
}

/// A batch of decoded rows (with their lines), or why reading stopped.
pub(crate) type RowBatch = Result<Vec<(u64, Vec<Value>)>, TransferFileError>;

/// Where an import's rows come from: a file read on a blocking thread, or a collection or
/// Redis keys read by a transfer.
pub(crate) struct RowSource<'a> {
    pub reader: mpsc::Receiver<RowBatch>,
    /// The source's columns, when known: rows map to the table's columns of the same
    /// name when no mapping is given.
    pub columns: Option<&'a [ColumnMeta]>,
    /// The file read, for the final byte count.
    pub path: Option<&'a Path>,
    pub kind: RowKind,
}

/// What a source's rows are, which decides how its values read and how a row is named.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RowKind {
    /// Lines of a delimited file: every value is text to type.
    Delimited,
    /// One JSON object per line.
    JsonLines,
    /// The objects of a JSON array, numbered by their place.
    JsonArray,
    /// Typed rows, numbered from the first.
    Rows,
}

impl RowKind {
    fn of(format: &TextFormat) -> Self {
        match format {
            TextFormat::Csv(_) | TextFormat::Tsv => Self::Delimited,
            TextFormat::JsonLines => Self::JsonLines,
            TextFormat::Json => Self::JsonArray,
            TextFormat::SqlInsert { .. } | TextFormat::Markdown => Self::Rows,
        }
    }

    /// What the number of a row counts.
    fn numbers(self) -> &'static str {
        match self {
            Self::Delimited | Self::JsonLines => "Line",
            Self::JsonArray | Self::Rows => "Row",
        }
    }

    /// Whether a text value is a JSON string rather than JSON written as text.
    fn has_json_strings(self) -> bool {
        matches!(self, Self::JsonLines | Self::JsonArray)
    }
}

/// Reads the file at `path` on a blocking thread, sending its rows in batches of `size`;
/// reading stops when the receiver is dropped.
pub(crate) fn spawn_reader(
    path: PathBuf,
    format: TextFormat,
    size: usize,
    encoding: Option<String>,
) -> mpsc::Receiver<RowBatch> {
    spawn_batches(path, size, encoding, move |file, push| {
        read_ragged_rows(&format, file, |columns, line, row| {
            let expected = columns.len();
            push(
                if row.len() > expected && RowKind::of(&format) == RowKind::Delimited {
                    Err(TransferFileError::LongRow {
                        line,
                        row,
                        expected,
                    })
                } else {
                    Ok((line, row))
                },
            )
        })
        .map(drop)
    })
}

/// As [`spawn_reader`], for the documents of a JSON file.
pub(crate) fn spawn_doc_reader(
    path: PathBuf,
    format: TextFormat,
    size: usize,
    encoding: Option<String>,
) -> mpsc::Receiver<pipeline::DocBatch> {
    spawn_batches(path, size, encoding, move |file, push| {
        sqlr_core::read_docs(&format, file, |line, doc| push(Ok((line, doc))))
    })
}

type TextFile = Box<dyn std::io::BufRead + Send>;
type Push<'a, T> = dyn FnMut(Result<(u64, T), TransferFileError>) -> bool + 'a;

/// Runs `read` over the file at `path`: every numbered record it pushes is sent in batches
/// of `size`, and what it cannot read by itself; pushing answers `false` once nobody listens.
fn spawn_batches<T: Send + 'static>(
    path: PathBuf,
    size: usize,
    encoding: Option<String>,
    read: impl FnOnce(TextFile, &mut Push<'_, T>) -> Result<(), sqlr_core::ReadError> + Send + 'static,
) -> mpsc::Receiver<Result<Vec<(u64, T)>, TransferFileError>> {
    let (tx, rx) = mpsc::channel(2);
    tokio::task::spawn_blocking(move || {
        let file = match encoding::open_text(&path, encoding.as_deref()) {
            Ok(file) => file,
            Err(e) => {
                let _ = tx.blocking_send(Err(TransferFileError::File {
                    path: path.clone(),
                    source: e,
                }));
                return;
            }
        };
        let mut batch = Vec::with_capacity(size);
        let outcome = read(Box::new(file), &mut |record| {
            let bad = match record {
                Ok(record) => {
                    batch.push(record);
                    if batch.len() < size {
                        return true;
                    }
                    None
                }
                Err(bad) => Some(bad),
            };
            // In the order of the file.
            (batch.is_empty() || tx.blocking_send(Ok(std::mem::take(&mut batch))).is_ok())
                && bad.is_none_or(|bad| tx.blocking_send(Err(bad)).is_ok())
        });
        if !batch.is_empty() {
            let _ = tx.blocking_send(Ok(batch));
        }
        if let Err(e) = outcome {
            let _ = tx.blocking_send(Err(e.into()));
        }
    });
    rx
}

/// The column names and first rows of a file, read on a blocking thread that stops after
/// [`PREVIEW_ROWS`].
async fn preview(path: &Path, format: &TextFormat, encoding: Option<String>) -> JobOutcome {
    let (path, format) = (path.to_path_buf(), format.clone());
    let read = tokio::task::spawn_blocking(move || {
        let file = encoding::open_text(&path, encoding.as_deref()).map_err(|source| {
            TransferFileError::File {
                path: path.clone(),
                source,
            }
        })?;
        let mut rows = Vec::new();
        // A row with too many values is cut here, and dealt with when the file is loaded.
        let columns = read_ragged_rows(&format, file, |_, _, row| {
            rows.push(row);
            rows.len() < PREVIEW_ROWS
        })?;
        for row in &mut rows {
            row.resize(columns.len(), Value::Null);
        }
        Ok::<_, TransferFileError>((columns, rows))
    })
    .await;
    match read {
        Ok(Ok((columns, _))) if columns.is_empty() => JobOutcome::Failed(DriverError::new(
            ErrorKind::Other,
            "The file is empty: there is nothing to import",
        )),
        Ok(Ok((columns, rows))) => JobOutcome::Preview { columns, rows },
        Ok(Err(e)) => JobOutcome::Failed(DriverError::new(ErrorKind::Other, e.to_string())),
        Err(e) => JobOutcome::Failed(DriverError::new(ErrorKind::Other, e.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversions_follow_the_column_type() {
        assert_eq!(Target::of("INTEGER"), Target::Int);
        assert_eq!(Target::of("bigint unsigned"), Target::Int);
        assert_eq!(Target::of("int(11)"), Target::Int);
        assert_eq!(Target::of("interval"), Target::Text);
        assert_eq!(Target::of("point"), Target::Text);
        assert_eq!(Target::of("double precision"), Target::Float);
        assert_eq!(Target::of("bytea"), Target::Bytes);
        assert_eq!(Target::of("numeric(10,2)"), Target::Text);
        assert_eq!(Target::of("datetime(6)"), Target::Datetime);
        assert_eq!(Target::of("timestamp"), Target::Datetime);
        assert_eq!(Target::of("timestamp without time zone"), Target::Datetime);
        assert_eq!(
            Target::of("timestamp with time zone"),
            Target::DatetimeOffset
        );
        assert_eq!(
            Target::of("TIMESTAMP(6) WITH TIME ZONE"),
            Target::DatetimeOffset
        );
        assert_eq!(Target::of("timestamptz"), Target::DatetimeOffset);
        assert_eq!(Target::of("jsonb"), Target::Json);
        assert_eq!(
            convert(
                "c",
                Value::Text("2024-03-09 12:00:00+02".into()),
                Target::Datetime
            ),
            Ok(Value::Text("2024-03-09 10:00:00".into()))
        );
        // SQL Server reads an offset only with its minutes, which PostgreSQL leaves out, and
        // DuckDB only next to the time, which Oracle sets apart.
        assert_eq!(Target::of("datetimeoffset(7)"), Target::DatetimeOffset);
        for (from, to) in [
            ("2024-03-09 12:00:00.5+02", "2024-03-09 12:00:00.5+02:00"),
            ("1890-01-01 00:00:00-05", "1890-01-01 00:00:00-05:00"),
            ("2024-03-09 12:00:00+0530", "2024-03-09 12:00:00+05:30"),
            ("2024-03-09 12:00:00+05:30", "2024-03-09 12:00:00+05:30"),
            (
                "2024-03-09 12:00:00.5 +02:00",
                "2024-03-09 12:00:00.5+02:00",
            ),
            ("2024-03-09T12:00:00Z", "2024-03-09T12:00:00Z"),
            ("0044-03-15 12:00:00+00 BC", "0044-03-15 12:00:00+00 BC"),
            (
                "2024-03-09 12:00:00 Europe/Rome",
                "2024-03-09 12:00:00 Europe/Rome",
            ),
            ("2024-03-09 12:00:00", "2024-03-09 12:00:00"),
            ("2024-03-09", "2024-03-09"),
            ("soon é+2", "soon é+2"),
        ] {
            assert_eq!(
                convert("c", Value::Text(from.into()), Target::DatetimeOffset),
                Ok(Value::Text(to.into()))
            );
        }
        let t = |s: &str| Value::Text(s.into());
        assert_eq!(convert("c", t(" 42 "), Target::Int), Ok(Value::Int(42)));
        assert_eq!(
            convert("c", t("18446744073709551615"), Target::Int),
            Ok(t("18446744073709551615"))
        );
        assert_eq!(
            convert("c", t("abc"), Target::Int).unwrap_err().to_string(),
            "column c: \"abc\" is not an integer"
        );
        assert_eq!(
            convert("c", t("NaN"), Target::Float).map(|v| v.is_null()),
            Ok(false)
        );
        assert_eq!(
            convert("c", t("0x00ff"), Target::Bytes),
            Ok(Value::Bytes(vec![0, 255]))
        );
        assert_eq!(
            convert("c", t("0x"), Target::Bytes),
            Ok(Value::Bytes(vec![]))
        );
        assert_eq!(
            convert("c", t("hi"), Target::Bytes),
            Ok(Value::Bytes(b"hi".to_vec()))
        );
        assert_eq!(convert("c", t("yes"), Target::Bool), Ok(Value::Bool(true)));
        assert_eq!(convert("c", Value::Null, Target::Int), Ok(Value::Null));
        assert_eq!(
            convert("c", Value::Float(3.0), Target::Int),
            Ok(Value::Int(3))
        );
        assert!(convert("c", Value::Float(3.5), Target::Int).is_err());
    }

    #[test]
    fn partial_file_is_hidden_next_to_the_target() {
        assert_eq!(
            partial_path(Path::new("/tmp/a/out.csv")),
            PathBuf::from("/tmp/a/.out.csv.sqlr-partial")
        );
    }
}
