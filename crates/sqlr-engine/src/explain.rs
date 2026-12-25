//! Explain jobs (spec §8.6): the plan of one statement, as a tree. The statement is explained
//! on the session's own connection, in its turn; with Analyze a data change runs inside a
//! transaction that is rolled back, so it never commits.

use std::sync::Arc;

use sqlr_core::{DriverError, ErrorKind, StatementClass};

use crate::engine::{Command, Engine, Shared, not_connected};
use crate::job::{JobControl, JobId, JobKind, JobOutcome};
use crate::session::{SessionIo, SessionKey};
use crate::transfer::take_turn;

impl Engine {
    /// Explains `sql` on session `key` as a job ([`JobOutcome::Plan`]); `analyze` runs it.
    pub fn explain(&self, key: &SessionKey, sql: String, analyze: bool) -> JobId {
        self.explain_in(key, None, sql, analyze)
    }

    /// Explains a statement in the selected database, reusing the session's query connection.
    pub fn explain_in(
        &self,
        key: &SessionKey,
        database: Option<&str>,
        sql: String,
        analyze: bool,
    ) -> JobId {
        let job = self.shared.jobs.create(JobKind::Explain);
        let id = job.id;
        let io = {
            let mut inner = self.shared.inner.lock();
            // A tab's own session may have never run a statement: open it like a query
            // would, so the plan sees the tab's temporary tables and settings.
            self.shared.live_or_reopen(&mut inner, key)
        };
        match io {
            None => self
                .shared
                .jobs
                .finish(id, JobOutcome::Failed(not_connected())),
            Some(io) => {
                let ticket = io.issue_ticket();
                let task = self.shared.clone().run_explain(
                    job,
                    key.clone(),
                    io,
                    ticket,
                    database.map(str::to_owned),
                    sql,
                    analyze,
                );
                self.shared
                    .send(Command::job(id, Some(key.conn.clone()), task));
            }
        }
        self.shared.repaint();
        id
    }
}

impl Shared {
    #[expect(
        clippy::too_many_arguments,
        reason = "the spawned job owns the engine, job control, session key, I/O, turn ticket, database, SQL and analyze flag it was started with; a parameter struct would only be built to be unpacked on the first line"
    )]
    async fn run_explain(
        self: Arc<Self>,
        job: JobControl,
        key: SessionKey,
        io: Arc<SessionIo>,
        ticket: u64,
        database: Option<String>,
        sql: String,
        analyze: bool,
    ) {
        let (mut io, mut ticket) = (io, ticket);
        let mut again = true;
        let outcome = loop {
            let outcome = {
                let _slot = take_turn(&self, &io, ticket).await;
                self.explain_on(&key, &io, database.as_deref(), &sql, analyze)
                    .await
            };
            let Err(e) = &outcome else {
                break outcome;
            };
            // The connection it waited for is gone (an unanswered Stop closed it, or this
            // statement found it closed): a plan changes nothing, so it is asked for once
            // more, on a new one. Not inside a transaction the connection took with it.
            let kept = self.on_error(&key, &io, e).is_none() && !io.lost_transaction();
            if !(std::mem::take(&mut again) && kept && self.io_retired(&key, &io)) {
                break outcome;
            }
            let new = {
                let mut inner = self.inner.lock();
                self.live_or_reopen(&mut inner, &key)
            };
            let Some(new) = new else {
                break outcome;
            };
            ticket = new.issue_ticket();
            io = new;
        };
        let outcome = match outcome {
            Ok(plan) => JobOutcome::Plan(plan),
            Err(e) => JobOutcome::Failed(e),
        };
        self.jobs.finish(job.id, outcome);
        self.repaint();
    }

    async fn explain_on(
        &self,
        key: &SessionKey,
        io: &Arc<SessionIo>,
        database: Option<&str>,
        sql: &str,
        analyze: bool,
    ) -> Result<sqlr_core::PlanTree, DriverError> {
        self.connected(key, io).await?;
        let conn = self.session_connection(key, io, database).await?;
        let rel = conn.relational().ok_or_else(|| {
            DriverError::new(ErrorKind::Unsupported, "this connection has no query plans")
        })?;
        if analyze {
            let open = {
                let mut inner = self.inner.lock();
                inner.session(key, io).is_some_and(|s| s.tx.is_open())
            };
            if open && rel.dialect().syntax().classify_script(sql) != StatementClass::Read {
                return Err(DriverError::new(
                    ErrorKind::Other,
                    "A transaction is open on this session: commit or roll back first, or use \
                     Explain without Analyze",
                ));
            }
        }
        rel.explain(sql, analyze).await
    }
}
