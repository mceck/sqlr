//! Workbook and Parquet endpoints of a transfer: their rows are read on a blocking thread
//! into the same batches the other sources send, and written from batches on one.

use std::path::{Path, PathBuf};

use sqlr_core::{ColumnMeta, DriverError, ErrorKind, Value};
use tokio::sync::mpsc;

use super::error::TransferFileError;
use super::pipeline::{Records, text_columns};
use super::{RowBatch, parquet, partial_path, xlsx};
use crate::job::{JobControl, JobOutcome, JobProgress};

fn failed(message: impl Into<String>) -> DriverError {
    DriverError::new(ErrorKind::Other, message)
}

/// The rows of a workbook sheet: it is read whole (Excel caps a sheet at about a million
/// rows) and sent in batches of `batch`.
pub(super) async fn workbook_rows(
    path: PathBuf,
    sheet: Option<String>,
    header: bool,
    batch: usize,
) -> Result<Records, DriverError> {
    let loaded =
        tokio::task::spawn_blocking(move || xlsx::read_sheet(&path, sheet.as_deref(), header))
            .await
            .map_err(|e| failed(e.to_string()))?
            .map_err(|e| failed(e.to_string()))?;
    let (names, rows) = loaded;
    let (tx, rx) = mpsc::channel::<RowBatch>(2);
    let first_line = if header { 2 } else { 1 };
    tokio::spawn(async move {
        let mut chunk = Vec::with_capacity(batch);
        for (line, row) in (first_line..).zip(rows) {
            chunk.push((line, row));
            if chunk.len() >= batch && tx.send(Ok(std::mem::take(&mut chunk))).await.is_err() {
                return;
            }
        }
        if !chunk.is_empty() {
            let _ = tx.send(Ok(chunk)).await;
        }
    });
    Ok(Records::Rows {
        columns: text_columns(&names),
        reader: rx,
        kind: super::RowKind::Rows,
    })
}

/// The rows of a Parquet file, streamed in batches of `batch`.
pub(super) async fn parquet_rows(path: PathBuf, batch: usize) -> Result<Records, DriverError> {
    let probe = path.clone();
    let columns = tokio::task::spawn_blocking(move || parquet::columns(&probe))
        .await
        .map_err(|e| failed(e.to_string()))?
        .map_err(|e| failed(e.to_string()))?;
    let (tx, rx) = mpsc::channel::<RowBatch>(2);
    tokio::task::spawn_blocking(move || {
        let mut chunk = Vec::with_capacity(batch);
        let outcome = parquet::read_rows(&path, |line, row| {
            chunk.push((line, row));
            chunk.len() < batch || tx.blocking_send(Ok(std::mem::take(&mut chunk))).is_ok()
        });
        if !chunk.is_empty() {
            let _ = tx.blocking_send(Ok(chunk));
        }
        if let Err(e) = outcome {
            let _ = tx.blocking_send(Err(e));
        }
    });
    Ok(Records::Rows {
        columns,
        reader: rx,
        kind: super::RowKind::Rows,
    })
}

/// A file written row by row on a blocking thread.
trait RowSink: Send {
    fn row(&mut self, row: Vec<Value>) -> Result<(), TransferFileError>;
    fn finish(self: Box<Self>) -> Result<(), TransferFileError>;
}

struct XlsxSink {
    writer: xlsx::SheetWriter,
    path: PathBuf,
}

impl RowSink for XlsxSink {
    fn row(&mut self, row: Vec<Value>) -> Result<(), TransferFileError> {
        self.writer.write_row(&row)
    }

    fn finish(self: Box<Self>) -> Result<(), TransferFileError> {
        let Self { writer, path } = *self;
        writer.save(&path)
    }
}

struct ParquetSink(parquet::ParquetWriter);

impl RowSink for ParquetSink {
    fn row(&mut self, row: Vec<Value>) -> Result<(), TransferFileError> {
        self.0.write_row(row)
    }

    fn finish(self: Box<Self>) -> Result<(), TransferFileError> {
        self.0.finish()
    }
}

/// Writes `records` to a workbook at `path` (through a partial file, renamed when done).
pub(super) async fn records_to_workbook(
    job: &JobControl,
    records: Records,
    path: PathBuf,
) -> JobOutcome {
    let Records::Rows {
        columns, reader, ..
    } = records
    else {
        return JobOutcome::Failed(failed("Documents are written as JSON, not as a workbook"));
    };
    let names: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
    let partial = partial_path(&path);
    let sink = match xlsx::SheetWriter::new(&names) {
        Ok(writer) => Box::new(XlsxSink {
            writer,
            path: partial.clone(),
        }) as Box<dyn RowSink>,
        Err(e) => return JobOutcome::Failed(failed(e.to_string())),
    };
    sink_rows(job, reader, sink, partial, path).await
}

/// Writes `records` to a Parquet file at `path`.
pub(super) async fn records_to_parquet(
    job: &JobControl,
    records: Records,
    path: PathBuf,
) -> JobOutcome {
    let Records::Rows {
        columns, reader, ..
    } = records
    else {
        return JobOutcome::Failed(failed("Documents are written as JSON, not as Parquet"));
    };
    let partial = partial_path(&path);
    let names: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
    let kinds = parquet_kinds(&columns);
    let sink = match parquet::ParquetWriter::create(&partial, names, kinds) {
        Ok(writer) => Box::new(ParquetSink(writer)) as Box<dyn RowSink>,
        Err(e) => return JobOutcome::Failed(unwritten(&path, &partial, &e)),
    };
    sink_rows(job, reader, sink, partial, path).await
}

/// Why the file at `path` could not be written, without the partial file the user never
/// chose.
fn unwritten(path: &Path, partial: &Path, e: &TransferFileError) -> DriverError {
    let path = path.display().to_string();
    let why = e.to_string();
    let why = why.split(" (os error").next().unwrap_or(&why);
    let why = why
        .strip_prefix(&format!("{}: ", partial.display()))
        .unwrap_or(why);
    failed(format!("Could not write {path}: {why}"))
}

fn parquet_kinds(columns: &[ColumnMeta]) -> Vec<parquet::Kind> {
    columns.iter().map(|c| parquet::Kind::of(c.kind)).collect()
}

/// Feeds batches to a sink on a blocking thread, then moves its file into place; a failure
/// or a cancel removes the partial file.
async fn sink_rows(
    job: &JobControl,
    mut reader: mpsc::Receiver<RowBatch>,
    mut sink: Box<dyn RowSink>,
    partial: PathBuf,
    path: PathBuf,
) -> JobOutcome {
    let (tx, mut rx) = mpsc::channel::<Vec<Vec<Value>>>(2);
    let writer = tokio::task::spawn_blocking(move || {
        while let Some(rows) = rx.blocking_recv() {
            for row in rows {
                sink.row(row)?;
            }
        }
        sink.finish()
    });
    let mut written = 0u64;
    let mut failure: Option<TransferFileError> = None;
    // A cancel can land before the first batch (or after the last one): both must still
    // remove the partial file instead of publishing it.
    let mut cancelled = job.is_cancelled();
    while !cancelled && let Some(batch) = reader.recv().await {
        if job.is_cancelled() {
            cancelled = true;
            break;
        }
        match batch {
            Ok(rows) => {
                written += rows.len() as u64;
                let rows: Vec<Vec<Value>> = rows.into_iter().map(|(_, r)| r).collect();
                if tx.send(rows).await.is_err() {
                    // The writer stopped: its error comes out of the join below.
                    break;
                }
                job.progress(JobProgress {
                    rows: written,
                    bytes: 0,
                });
            }
            Err(e) => {
                failure = Some(e);
                break;
            }
        }
    }
    if job.is_cancelled() {
        cancelled = true;
    }
    drop(tx);
    let wrote = writer
        .await
        .map_err(TransferFileError::from)
        .and_then(|r| r);
    let remove = |p: &Path| {
        let _ = std::fs::remove_file(p);
    };
    if cancelled {
        remove(&partial);
        return JobOutcome::Cancelled;
    }
    if let Some(e) = failure {
        remove(&partial);
        return JobOutcome::Failed(failed(e.to_string()));
    }
    if let Err(e) = wrote {
        remove(&partial);
        return JobOutcome::Failed(unwritten(&path, &partial, &e));
    }
    if let Err(e) = tokio::fs::rename(&partial, &path).await {
        remove(&partial);
        return JobOutcome::Failed(failed(format!("{}: {e}", path.display())));
    }
    let bytes = tokio::fs::metadata(&path).await.map_or(0, |m| m.len());
    job.progress(JobProgress {
        rows: written,
        bytes,
    });
    JobOutcome::Exported {
        rows: written,
        path,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::job::{JobKind, Jobs};

    struct EmptySink;

    impl RowSink for EmptySink {
        fn row(&mut self, _: Vec<Value>) -> Result<(), TransferFileError> {
            Ok(())
        }
        fn finish(self: Box<Self>) -> Result<(), TransferFileError> {
            Ok(())
        }
    }

    /// The Mapping and a new table take their types from the file.
    #[tokio::test]
    async fn a_parquet_file_says_the_types_of_its_columns() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.parquet");
        let schema = ::parquet::schema::parser::parse_message_type(
            "message schema {
                optional boolean ok;
                optional int32 small (INTEGER(16, true));
                optional int32 n;
                required int64 id;
                optional int64 big (INTEGER(64, false));
                optional float f;
                optional double d;
                optional int64 price (DECIMAL(12, 2));
                optional int32 day (DATE);
                optional int64 at (TIMESTAMP(MICROS, false));
                optional int64 instant (TIMESTAMP(MILLIS, true));
                optional binary name (STRING);
                optional binary doc (JSON);
                optional binary raw;
                optional int64 clock (TIME(MICROS, false));
                optional group tags (LIST) { repeated group list { optional binary element (STRING); } }
            }",
        )
        .unwrap();
        let file = std::fs::File::create(&path).unwrap();
        ::parquet::file::writer::SerializedFileWriter::new(
            file,
            std::sync::Arc::new(schema),
            Default::default(),
        )
        .unwrap()
        .close()
        .unwrap();
        let Records::Rows { columns, .. } = parquet_rows(path, 10).await.unwrap() else {
            panic!("not rows")
        };
        let types: Vec<(&str, &str)> = columns
            .iter()
            .map(|c| (c.name.as_str(), c.type_name.as_str()))
            .collect();
        assert_eq!(
            types,
            [
                ("ok", "boolean"),
                ("small", "smallint"),
                ("n", "integer"),
                ("id", "bigint"),
                ("big", "numeric(20,0)"),
                ("f", "real"),
                ("d", "double"),
                ("price", "numeric(12,2)"),
                ("day", "date"),
                ("at", "timestamp"),
                ("instant", "timestamp with time zone"),
                ("name", "text"),
                ("doc", "json"),
                ("raw", "blob"),
                ("clock", "time"),
                ("tags", "text"),
            ]
        );
        for (name, ty) in types {
            let (_, warning) = sqlr_core::map_type("file", ty, "postgres");
            assert_eq!(warning, None, "{name}");
        }
    }

    #[tokio::test]
    async fn a_cancel_before_the_first_batch_leaves_no_file() {
        let jobs = Jobs::default();
        let job = jobs.create(JobKind::Export);
        jobs.cancel(job.id);
        let (tx, rx) = mpsc::channel::<RowBatch>(2);
        drop(tx);
        let dir = tempfile::tempdir().unwrap();
        let partial = dir.path().join("partial");
        let path = dir.path().join("out.xlsx");
        std::fs::write(&partial, b"partial").unwrap();
        let outcome = sink_rows(&job, rx, Box::new(EmptySink), partial.clone(), path.clone()).await;
        assert!(matches!(outcome, JobOutcome::Cancelled));
        assert!(!partial.exists(), "the partial file survived a cancel");
        assert!(!path.exists(), "a cancelled export published its file");
    }
}
