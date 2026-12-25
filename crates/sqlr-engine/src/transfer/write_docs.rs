//! A collection or index as a transfer target: rows become flat documents (one field per
//! mapped column), documents of a collection or JSON file are inserted whole.
//!
//! Documents go in batches of the import's batch size, one `insertMany` (MongoDB) or
//! `_bulk` request (Elasticsearch) each, through the driver's own statement path. There is
//! no transaction: after a failure the documents of earlier batches stay, and the error says
//! how many. With "skip bad rows", documents are inserted one at a time from the start: a
//! batch that failed after a prefix cannot be retried without duplicating that prefix.

use std::collections::HashMap;
use std::sync::Arc;

use sqlr_core::{
    DocTarget, DocValue, DocumentConn, DriverError, ErrorKind, insert_many_text, row_to_doc,
};

use super::pipeline::Records;
use super::{ImportOptions, MAX_REJECTED};
use crate::engine::{Shared, not_connected};
use crate::job::{JobControl, JobOutcome, JobProgress};
use crate::session::{SessionIo, SessionKey};
use crate::tx::READ_ONLY;

/// How a batch insert went.
struct Batches<'a> {
    doc: &'a dyn DocumentConn,
    target: &'a DocTarget,
    skip_bad: bool,
    written: u64,
    rejected: Vec<(u64, String)>,
    /// Every rejection seen, including those past the stored file's cap.
    rejected_count: u64,
    /// Stop the transfer at this many rejected documents.
    max_rejected: u64,
}

/// The error that stops a load after too many rejected documents.
fn too_many_rejected(count: u64, line: u64, reason: &str) -> DriverError {
    let rows = if count == 1 { "row" } else { "rows" };
    DriverError::new(
        ErrorKind::Other,
        format!("Stopped after {count} rejected {rows} (line {line}: {reason})"),
    )
}

impl Batches<'_> {
    /// Inserts `docs` (each with its line); an error stops the transfer.
    async fn insert(&mut self, docs: Vec<(u64, DocValue)>) -> Result<(), DriverError> {
        // A document sqlr cannot write back without loss is never inserted.
        let mut kept = Vec::with_capacity(docs.len());
        for (line, d) in docs {
            match d.unmodelled() {
                None => kept.push((line, d)),
                Some(what) => {
                    let reason = format!(
                        "document {line} holds {what}, which sqlr cannot write without loss"
                    );
                    if !self.skip_bad {
                        return Err(DriverError::new(ErrorKind::Unsupported, reason));
                    }
                    self.rejected_count += 1;
                    if self.rejected.len() < MAX_REJECTED {
                        self.rejected.push((line, reason.clone()));
                    }
                    if self.rejected_count >= self.max_rejected {
                        return Err(too_many_rejected(self.rejected_count, line, &reason));
                    }
                }
            }
        }
        let docs = kept;
        if docs.is_empty() {
            return Ok(());
        }
        if self.skip_bad {
            // A batch request can be partially applied before it fails (MongoDB's ordered
            // insertMany, an Elasticsearch _bulk). Retrying the whole batch would insert
            // the successful prefix twice, so write one document at a time instead.
            for (line, d) in docs {
                match self.doc.insert_doc(self.target, &d).await {
                    Ok(_) => self.written += 1,
                    Err(e) if e.kind == ErrorKind::Connection => return Err(e),
                    Err(e) => {
                        self.rejected_count += 1;
                        if self.rejected.len() < MAX_REJECTED {
                            self.rejected.push((line, e.message.clone()));
                        }
                        if self.rejected_count >= self.max_rejected {
                            return Err(too_many_rejected(self.rejected_count, line, &e.message));
                        }
                    }
                }
            }
            return Ok(());
        }
        let only: Vec<DocValue> = docs.iter().map(|(_, d)| d.clone()).collect();
        let text = insert_many_text(self.doc.language(), self.target, &only)
            .map_err(|e| DriverError::new(ErrorKind::Other, e.to_string()))?;
        self.doc
            .run(self.target.database.as_deref(), &text)
            .await
            .map(|_| self.written += docs.len() as u64)
    }
}

/// `doc` with its fields under the names given to them; `None` leaves a field out.
fn renamed(doc: DocValue, names: &HashMap<&str, Option<&str>>) -> DocValue {
    match doc {
        DocValue::Document(fields) if !names.is_empty() => DocValue::Document(
            fields
                .into_iter()
                .filter_map(|(key, value)| match names.get(key.as_str()) {
                    Some(target) => target.map(|t| (t.to_string(), value)),
                    None => Some((key, value)),
                })
                .collect(),
        ),
        other => other,
    }
}

impl Shared {
    #[expect(
        clippy::too_many_arguments,
        reason = "the job, session, I/O, records, target, mapping and options are independent borrows of the transfer pipeline; grouping them would need a struct built at the single call site"
    )]
    pub(crate) async fn records_to_collection(
        self: &Arc<Self>,
        job: &JobControl,
        key: &SessionKey,
        io: &Arc<SessionIo>,
        records: Records,
        target: &DocTarget,
        mapping: &[sqlr_core::ColumnMapping],
        options: &ImportOptions,
    ) -> JobOutcome {
        job.progress(JobProgress { rows: 0, bytes: 0 });
        {
            let mut inner = self.inner.lock();
            match inner.session(key, io) {
                None => return JobOutcome::Failed(not_connected()),
                Some(s) if s.tx.read_only => {
                    return JobOutcome::Failed(DriverError::new(ErrorKind::Permission, READ_ONLY));
                }
                Some(_) => {}
            }
        }
        if options.truncate_first {
            return JobOutcome::Failed(DriverError::new(
                ErrorKind::Unsupported,
                "Deleting a collection's documents first is not offered: drop it or delete them \
                 with a statement",
            ));
        }
        let conn = match self.session_connection(key, io, None).await {
            Ok(conn) => conn,
            Err(e) => return JobOutcome::Failed(e),
        };
        let Some(doc) = conn.document() else {
            return JobOutcome::Failed(DriverError::new(
                ErrorKind::Unsupported,
                "this connection has no documents",
            ));
        };
        job.set_cancel(Some(conn.cancel_handle()));
        let batch = options.batch.clamp(1, 10_000);
        let mut out = Batches {
            doc,
            target,
            skip_bad: options.skip_bad_rows,
            written: 0,
            rejected: Vec::new(),
            rejected_count: 0,
            max_rejected: options.max_rejected.unwrap_or(MAX_REJECTED as u64),
        };
        let mut read = 0u64;
        let mut pending: Vec<(u64, DocValue)> = Vec::new();
        let outcome: Result<(), DriverError> = async {
            match records {
                Records::Docs { mut reader, fields } => {
                    // Fields met after the ones the mapping knows keep their names.
                    let names: HashMap<&str, Option<&str>> = mapping
                        .iter()
                        .filter_map(|m| Some((fields.get(m.source)?.as_str(), m.target.as_deref())))
                        .collect();
                    while let Some(docs) = reader.recv().await {
                        let docs =
                            docs.map_err(|e| DriverError::new(ErrorKind::Other, e.to_string()))?;
                        for (line, d) in docs {
                            read += 1;
                            pending.push((line, renamed(d, &names)));
                            if pending.len() >= batch {
                                out.insert(std::mem::take(&mut pending)).await?;
                                job.progress(JobProgress {
                                    rows: read,
                                    bytes: 0,
                                });
                            }
                        }
                        if job.is_cancelled() {
                            return Ok(());
                        }
                    }
                }
                Records::Rows {
                    columns,
                    mut reader,
                    kind,
                } => {
                    let typed_text = kind == super::RowKind::Delimited;
                    // Without a mapping, every column under its own name.
                    let fields: Vec<(usize, String)> = if mapping.is_empty() {
                        columns
                            .iter()
                            .enumerate()
                            .map(|(i, c)| (i, c.name.clone()))
                            .collect()
                    } else {
                        mapping
                            .iter()
                            .filter_map(|m| Some((m.source, m.target.clone()?)))
                            .collect()
                    };
                    if fields.is_empty() {
                        return Err(DriverError::new(
                            ErrorKind::Other,
                            "No source column is mapped to a field",
                        ));
                    }
                    while let Some(rows) = reader.recv().await {
                        let rows =
                            rows.map_err(|e| DriverError::new(ErrorKind::Other, e.to_string()))?;
                        for (line, row) in rows {
                            read += 1;
                            pending.push((line, row_to_doc(&fields, &row, typed_text)));
                            if pending.len() >= batch {
                                out.insert(std::mem::take(&mut pending)).await?;
                                job.progress(JobProgress {
                                    rows: read,
                                    bytes: 0,
                                });
                            }
                        }
                        if job.is_cancelled() {
                            return Ok(());
                        }
                    }
                }
            }
            out.insert(std::mem::take(&mut pending)).await
        }
        .await;
        job.set_cancel(None);
        // There is no transaction to undo: what was inserted stays.
        job.set_kept(out.written);
        if out.written > 0 {
            // The explorer shows how many documents a collection has.
            self.refresh_loaded_nodes(&key.conn);
        }
        if job.is_cancelled() {
            return JobOutcome::Cancelled;
        }
        match outcome {
            Ok(()) => {
                job.progress(JobProgress {
                    rows: read,
                    bytes: 0,
                });
                JobOutcome::Imported {
                    read,
                    written: out.written,
                    rejected: out.rejected,
                    notes: Vec::new(),
                }
            }
            Err(e) => {
                self.on_error(key, io, &e);
                let kept = match out.written {
                    0 => "; nothing was inserted".to_string(),
                    n => format!("; {n} documents inserted before the failure stay"),
                };
                JobOutcome::Failed(DriverError::new(e.kind, format!("{}{kept}", e.message)))
            }
        }
    }
}
