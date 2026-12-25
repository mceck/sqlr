//! The engine facade (called from the UI thread) and the runtime tasks behind it.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use futures_util::FutureExt as _;
use parking_lot::{Mutex, RwLock};
use sqlr_core::{
    CancelHandle, CatalogNeed, Changeset, CommitMode, Connection, ConnectionConfig,
    ConnectionProfile, Driver, DriverError, DriverManifest, DumpOptions, ErrorKind, Execution,
    HistoryQuery, Node, NodePath, RecentObject, RestoreOptions, RowBuffer, Secrets, Snippet,
    TableInfo, TableRef, TextFormat,
};
use sqlr_store::Db;
use tokio::sync::Notify;
use tokio::sync::mpsc::{UnboundedSender, WeakUnboundedSender, unbounded_channel};

use crate::catalog::{CatalogCache, ConnCatalog, DbQueue, run_db_worker};
use crate::job::{JobControl, JobId, JobKind, JobOutcome, JobState, Jobs};
use crate::library::{HistoryChannel, HistoryView, Library, history_entry, now_ms};
use crate::registry::DriverRegistry;
use crate::result::{QueryId, QueryResult, QueryStatus};
use crate::script::{ScriptId, ScriptOnError, ScriptRun, ScriptState, Scripts};
use crate::session::{
    Abandoned, LoadState, Session, SessionIo, SessionKey, SessionStatus, Slot, StreamSlot,
};
use crate::ssh::{self, ConnectReport, SshContext, TunnelSlot, UnknownHostKey};
use crate::store::{ProfilesState, SharedSecretStore};
use crate::transfer::{ExportSource, ImportOptions, TransferRun, Work};
use crate::tx::{
    CLEAN_ROLLBACK_NOTE, FAILED_COMMIT_NOTE, LOST_TRANSACTION_HINT, MessageLevel, OUTSIDE_NOTE,
    OUTSIDE_REFUSED, READ_ONLY, RunMessage, SERVER_ROLLBACK_NOTE, STMT_SAVEPOINT, Stmt, TxOp,
    TxPhase, TxRules, TxState, WritesEnded, roll_back, run_sql, server_ended_tx, tx_survived,
};

pub type Repaint = Arc<dyn Fn() + Send + Sync>;

pub(crate) fn not_connected() -> DriverError {
    DriverError::new(ErrorKind::Connection, "not connected")
}

/// Chars of a statement's first line in its Messages entry.
const MESSAGE_SQL_CHARS: usize = 80;

/// What one connection overrides of the global settings the engine follows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ConnectionSettings {
    pub session_per_tab: Option<bool>,
    pub connect_timeout_s: Option<u32>,
    pub row_cap: Option<usize>,
}

/// Rows a `fetch_all` keeps before it truncates, until the settings say otherwise.
pub const DEFAULT_ROW_CAP: usize = 100_000;
const DEFAULT_RESULT_BYTES: usize = 128 << 20;
const DEFAULT_TOTAL_RESULT_BYTES: usize = 512 << 20;
const MAX_FETCH_CHUNK_ROWS: usize = 1024;
/// The results of one statement that are kept (a loop can return any number).
const MAX_STATEMENT_RESULTS: usize = 50;

pub struct Engine {
    drivers: DriverRegistry,
    pub(crate) shared: Arc<Shared>,
    /// The only strong sender of the runtime's commands (`Shared` holds a weak one);
    /// `None` only while dropping, and closing the channel stops the runtime.
    tx: Option<UnboundedSender<Command>>,
    thread: Option<JoinHandle<()>>,
}

pub(crate) enum Command {
    Connect {
        key: SessionKey,
        driver: Arc<dyn Driver>,
        cfg: ConnectionConfig,
        secrets: Secrets,
        io: Arc<SessionIo>,
        read_only: bool,
        tunnel: Arc<TunnelSlot>,
    },
    Browse {
        conn_id: String,
        path: NodePath,
        io: Arc<SessionIo>,
        /// A loaded node browsed again: its children stay shown until the new ones arrive,
        /// and an error leaves them as they were.
        soft: bool,
    },
    /// Runs a task on the runtime (object loads and DDL applies, `crate::objects`).
    Spawn(std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>),
    JobTask {
        id: JobId,
        conn: Option<String>,
        task: std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>,
    },
    DocTask {
        q: QueryId,
        conn: String,
        task: std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>,
    },
    Execute {
        q: QueryId,
        ticket: u64,
        database: Option<String>,
        io: Arc<SessionIo>,
        /// The engine moved the query to another connection after a connection error or a
        /// replaced session: it continues the operation of the first attempt.
        resumed: bool,
    },
    Fetch {
        q: QueryId,
        all: bool,
    },
    Cancel(Arc<dyn CancelHandle>),
    /// Gives the session's connection up when `q` still runs once the cancel grace has
    /// passed (the server never answered the cancel).
    WatchCancel {
        key: SessionKey,
        io: Arc<SessionIo>,
        q: QueryId,
    },
    /// Closes the session's open stream (only if it belongs to `only`, when given).
    CloseStream {
        io: Arc<SessionIo>,
        only: Option<QueryId>,
    },
    LoadCatalog {
        conn_id: String,
        /// The database the catalog describes (`None` for the connection's own).
        database: Option<String>,
        need: CatalogNeed,
        io: Arc<SessionIo>,
        token: u64,
    },
    RunScript(ScriptRun),
    /// A transaction command or read-only switch, in the session's execute order.
    Tx {
        key: SessionKey,
        io: Arc<SessionIo>,
        ticket: u64,
        op: TxOp,
    },
    /// A changeset, in the session's execute order.
    Apply {
        job: JobControl,
        key: SessionKey,
        io: Arc<SessionIo>,
        ticket: u64,
        changeset: Changeset,
    },
    Describe {
        key: SessionKey,
        io: Arc<SessionIo>,
        table: TableRef,
    },
    /// Export, import, preview and copy jobs (see `transfer.rs`).
    Transfer(TransferRun),
    /// A native dump or restore, run on its own task so other commands keep flowing.
    Tool {
        job: JobControl,
        conn: String,
        database: String,
        path: PathBuf,
        work: crate::tools::ToolWork,
    },
    /// Reading what a file to restore holds.
    ProbeArchive {
        job: JobControl,
        path: PathBuf,
    },
}

impl Command {
    pub(crate) fn job(
        id: JobId,
        conn: Option<String>,
        task: impl std::future::Future<Output = ()> + Send + 'static,
    ) -> Self {
        Self::JobTask {
            id,
            conn,
            task: Box::pin(task),
        }
    }
    pub(crate) fn document(
        q: QueryId,
        conn: String,
        task: impl std::future::Future<Output = ()> + Send + 'static,
    ) -> Self {
        Self::DocTask {
            q,
            conn,
            task: Box::pin(task),
        }
    }
}

impl Engine {
    /// An engine on an in-memory `sqlr.db`: nothing outlives it.
    pub fn new(drivers: DriverRegistry, repaint: Repaint) -> Self {
        let db = Db::open_in_memory().expect("open an in-memory database");
        Self::with_db(drivers, repaint, Arc::new(db))
    }

    /// Spawns a 2-worker tokio runtime on its own thread. The catalog cache and the
    /// snippets are restored from `db`, and its history trimmed, in the background; dropping
    /// the engine flushes pending writes to it.
    pub fn with_db(drivers: DriverRegistry, repaint: Repaint, db: Arc<Db>) -> Self {
        let (db_queue, db_jobs) = DbQueue::new();
        let (tx, mut rx) = unbounded_channel::<Command>();
        let operations = crate::operations::Operations::default();
        let shared = Arc::new(Shared {
            inner: Mutex::new(Inner::default()),
            catalog: CatalogCache::default(),
            library: Library::default(),
            drivers_hub: crate::drivers::DriverHub::new(drivers.clone()),
            scripts: Scripts::default(),
            jobs: Jobs::with_operations(operations.clone()),
            operations,
            db: db_queue,
            commands: tx.downgrade(),
            repaint,
            per_tab: AtomicBool::new(true),
            connect_timeout_s: AtomicU64::new(15),
            cancel_grace_ms: AtomicU64::new(DEFAULT_CANCEL_GRACE.as_millis() as u64),
            include_sql: AtomicBool::new(true),
            hidden_values: Mutex::new(Vec::new()),
            row_cap: AtomicUsize::new(DEFAULT_ROW_CAP),
            result_byte_cap: AtomicUsize::new(DEFAULT_RESULT_BYTES),
            tx_failure: AtomicBool::new(false),
            result_budget: crate::result_memory::ResultBudget::new(DEFAULT_TOTAL_RESULT_BYTES),
            spill_lock: tokio::sync::Mutex::new(()),
            conn_settings: Mutex::new(HashMap::new()),
            export_formats: Mutex::new(None),
            ssh: SshContext::default(),
            secret_store: Mutex::new(None),
            profiles: Mutex::new(ProfilesState::default()),
            kv: crate::kv::KvStates::default(),
            docs: crate::docs::DocStates::default(),
        });
        // The first job: trimming a large history is slow, so it never runs on the caller's
        // thread (the UI's, at startup).
        shared.db.push(|db| {
            if let Err(e) = db.trim_history() {
                tracing::warn!("could not trim the history: {e}");
            }
        });
        shared.load_snippets();
        shared.load_recent();
        let worker = shared.clone();
        let thread = std::thread::Builder::new()
            .name("sqlr-engine".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .thread_name("sqlr-engine-worker")
                    .enable_all()
                    .build()
                    .expect("build the engine runtime");
                rt.block_on(async move {
                    let db_worker = tokio::spawn(run_db_worker(worker.clone(), db, db_jobs));
                    let pinger = worker.clone();
                    tokio::spawn(async move {
                        let mut tick = tokio::time::interval(Duration::from_secs(30));
                        loop {
                            tick.tick().await;
                            pinger.ping_idle_sessions(None).await;
                        }
                    });
                    let mut next_run = 0_u64;
                    while let Some(cmd) = rx.recv().await {
                        next_run += 1;
                        let run = next_run;
                        let context = CommandContext::of(&worker, &cmd);
                        if let Some(job) = context.job_id {
                            worker.jobs.bind(JobId(job), run, context.conn.clone());
                        }
                        let span = tracing::info_span!(
                            "operation",
                            op = context.op,
                            conn = context.conn.as_deref(),
                            driver = context.driver.as_deref(),
                            database = context.database.as_deref(),
                            query_id = context.query_id,
                            job_id = context.job_id,
                            operation_id = context
                                .job_id
                                .and_then(|id| worker.jobs.operation(JobId(id)))
                                .map(|id| id.0),
                        );
                        let task = crate::operations::EngineTask(
                            std::panic::AssertUnwindSafe(
                                crate::operations::RUN.scope(run, worker.clone().handle(cmd)),
                            )
                            .catch_unwind(),
                        );
                        let supervisor = worker.clone();
                        tokio::spawn(tracing::Instrument::instrument(
                            async move {
                                if let Err(payload) = task.await {
                                    supervisor.report_command_panic(
                                        run,
                                        &context,
                                        payload.as_ref(),
                                    );
                                }
                            },
                            span,
                        ));
                    }
                    worker.stop_jobs().await;
                    // Writes already queued still reach the file.
                    worker.db.close();
                    let _ = tokio::time::timeout(Duration::from_secs(2), db_worker).await;
                });
                // Tasks still parked (e.g. a fetch the server never answers) are dropped.
                rt.shutdown_timeout(Duration::from_secs(1));
            })
            .expect("spawn the engine thread");
        Self {
            drivers,
            shared,
            tx: Some(tx),
            thread: Some(thread),
        }
    }

    pub fn drivers(&self) -> &DriverRegistry {
        &self.drivers
    }

    /// Every driver's manifest, sorted by name, with the engine's SSH fields added to those
    /// whose capabilities include `ssh`.
    pub fn manifests(&self) -> Vec<DriverManifest> {
        self.drivers
            .manifests()
            .into_iter()
            .map(ssh::with_ssh_fields)
            .collect()
    }

    /// The manifest of `driver`, with SSH fields like [`Engine::manifests`].
    pub fn manifest(&self, driver: &str) -> Option<DriverManifest> {
        self.drivers
            .get(driver)
            .map(|d| ssh::with_ssh_fields(d.manifest().clone()))
    }

    /// Whether rows can be loaded into the tables of `driver`: a load runs in a transaction.
    /// A driver that is not installed is not known to refuse.
    pub fn loads_rows(&self, driver: &str) -> bool {
        self.drivers.get(driver).is_none_or(|d| {
            let manifest = d.manifest();
            manifest.family != sqlr_core::Family::Relational || manifest.capabilities.transactions
        })
    }

    /// Seconds allowed for SSH setup plus the driver's connect (default 15).
    pub fn set_connect_timeout(&self, seconds: u32) {
        self.shared
            .connect_timeout_s
            .store(u64::from(seconds.max(1)), Ordering::Relaxed);
    }

    /// How long a cancelled or closed query may keep running before the engine gives its
    /// connection up (default 5 s): a server that never answers the cancel (a dropped
    /// network) must not hold the session's later statements forever.
    pub fn set_cancel_grace(&self, grace: Duration) {
        self.shared
            .cancel_grace_ms
            .store(grace.as_millis() as u64, Ordering::Relaxed);
    }

    /// Whether failed statements are included in failure log lines. The application's one
    /// diagnostic setting controls this and incident bundles alike.
    pub fn set_include_sql(&self, include: bool) {
        self.shared.include_sql.store(include, Ordering::Relaxed);
    }

    /// `sent` is `written` with the values of its parameters: failure lines hold `written`.
    pub fn hide_values(&self, sent: &str, written: &str) {
        let mut hidden = self.shared.hidden_values.lock();
        hidden.retain(|(s, _)| s != sent);
        hidden.push((sent.to_string(), written.to_string()));
    }

    /// `sql` as it may be logged: without the values of parameters.
    pub fn without_values(&self, sql: &str) -> String {
        self.shared.without_values(sql)
    }

    pub fn include_sql(&self) -> bool {
        self.shared.include_sql.load(Ordering::Relaxed)
    }

    /// Where SSH host keys are recorded; without one they are remembered for the engine's
    /// lifetime only.
    pub fn set_known_hosts(&self, path: std::path::PathBuf) {
        *self.shared.ssh.known_hosts.lock() = Some(path);
    }

    /// Whether the connection's last connect failed at its SSH tunnel: the database said
    /// nothing about its own secrets.
    pub fn tunnel_failed(&self, conn_id: &str) -> bool {
        self.shared.ssh.tunnel_failed(conn_id)
    }

    /// The SSH host key the connection's last connect was refused for: in no `known_hosts`,
    /// and the connection does not trust new ones.
    pub fn unknown_host_key(&self, conn_id: &str) -> Option<UnknownHostKey> {
        self.shared.ssh.unknown(conn_id)
    }

    /// The person compared `key` with the server's: the next connect that meets it records
    /// it and goes on.
    pub fn trust_host_key(&self, key: &UnknownHostKey) {
        self.shared.ssh.trust(key.clone());
    }

    /// The keychain secrets of saved connections are read from, on connect and off the UI
    /// thread; without one only the secrets given to [`Engine::connect`] are used.
    pub fn set_secret_store(&self, store: Arc<dyn sqlr_store::SecretStore>) {
        *self.shared.secret_store.lock() = Some(store);
    }

    /// Reads the connection profiles of `dir` in the background; see [`Engine::profiles`].
    pub fn load_profiles(&self, dir: std::path::PathBuf) {
        self.shared.load_profiles(dir);
    }

    /// Saves a profile (an override, for a built-in id) to `dir` in the background, then
    /// reloads the profiles. Failures become notices.
    pub fn save_profile(&self, dir: std::path::PathBuf, profile: ConnectionProfile) {
        self.shared.save_profile(dir, profile);
    }

    /// Deletes a user profile (or a built-in's override) from `dir` in the background, then
    /// reloads the profiles. Failures become notices.
    pub fn delete_profile(&self, dir: std::path::PathBuf, id: String) {
        self.shared.delete_profile(dir, id);
    }

    /// The profiles as last read; `None` until the first load finished.
    pub fn profiles(&self) -> Option<Arc<Vec<ConnectionProfile>>> {
        self.shared.profiles.lock().list.clone()
    }

    /// Bumps whenever [`Engine::profiles`] changes.
    pub fn profiles_revision(&self) -> u64 {
        self.shared.profiles.lock().revision
    }

    /// Starts the connection's explorer session, replacing any existing one, and keeps
    /// `cfg`, `secrets` and `profile` to open its tab sessions later. A changed `cfg` or
    /// `secrets` closes the tab sessions opened with the old ones.
    /// Status: `Connecting`, then `Connected` or `Failed`.
    pub fn connect(&self, cfg: ConnectionConfig, secrets: Secrets, profile: ConnectionProfile) {
        let key = SessionKey::meta(&cfg.id);
        let driver = self.drivers.get(&cfg.driver);
        self.shared.kv.forget(&cfg.id);
        {
            let mut inner = self.shared.inner.lock();
            inner.explorer.remove(&cfg.id);
            inner.tables.retain(|(conn, _), _| *conn != cfg.id);
            match driver {
                None => {
                    let io = SessionIo::new();
                    io.finish_connect();
                    let failed = SessionStatus::Failed(DriverError::new(
                        ErrorKind::Unsupported,
                        format!("unknown driver \"{}\"", cfg.driver),
                    ));
                    let tx = TxState::new(profile.commit_mode, profile.read_only, now_ms());
                    // The tabs and agents of the old connection must not keep working on a
                    // connection the user just replaced with an unknown driver.
                    let stale: Vec<SessionKey> = inner
                        .sessions
                        .keys()
                        .filter(|k| k.conn == cfg.id && k.slot != Slot::Meta)
                        .cloned()
                        .collect();
                    for k in stale {
                        if let Some(old) = inner.sessions.remove(&k) {
                            self.shared.retire(old);
                        }
                    }
                    inner.conns.remove(&cfg.id);
                    if let Some(old) = inner.sessions.insert(key, Session::new(failed, io, tx)) {
                        self.shared.retire(old);
                    }
                }
                Some(driver) => {
                    let changed = inner
                        .conns
                        .get(&cfg.id)
                        .is_none_or(|c| c.cfg != cfg || c.secrets != secrets);
                    let same = match (inner.reopening.remove(&cfg.id), inner.conns.get(&cfg.id)) {
                        (_, Some(c)) => !changed && c.profile == profile,
                        (Some(old), None) => old.0 == cfg && old.1 == profile,
                        (None, None) => false,
                    };
                    if !same {
                        // Session settings the user picked follow the new config or profile.
                        inner.prefs.retain(|k, _| k.conn != cfg.id);
                    }
                    if changed {
                        let tabs: Vec<SessionKey> = inner
                            .sessions
                            .keys()
                            .filter(|k| k.conn == cfg.id && k.slot != Slot::Meta)
                            .cloned()
                            .collect();
                        for k in tabs {
                            if let Some(old) = inner.sessions.remove(&k) {
                                self.shared.retire(old);
                            }
                        }
                    }
                    let tunnel = match inner.conns.remove(&cfg.id) {
                        Some(old) if !changed => old.tunnel,
                        _ => Arc::default(),
                    };
                    inner.conns.insert(
                        cfg.id.clone(),
                        ConnEntry {
                            driver,
                            cfg,
                            secrets,
                            profile,
                            tunnel,
                            resolved: None,
                        },
                    );
                    self.shared.open_session(&mut inner, &key);
                }
            }
        }
        self.shared.repaint();
    }

    /// Takes the name, folder, color, agent access and secret keeping of `cfg` for a
    /// connection that is open, whose sessions go on. `false`, and nothing changes, when
    /// `cfg` differs in anything else: that takes a new [`Engine::connect`].
    pub fn adopt_labels(&self, cfg: &ConnectionConfig) -> bool {
        let mut inner = self.shared.inner.lock();
        let Some(entry) = inner.conns.get_mut(&cfg.id) else {
            return false;
        };
        let relabelled = ConnectionConfig {
            name: cfg.name.clone(),
            group: cfg.group.clone(),
            color: cfg.color,
            save_secrets: cfg.save_secrets,
            agent_access: cfg.agent_access,
            ..entry.cfg.clone()
        };
        let only_labels = relabelled == *cfg;
        if only_labels {
            entry.cfg = relabelled;
        }
        only_labels
    }

    /// The secrets a connect of `cfg` would use: `given`, then, when the connection saves
    /// its secrets, the stored ones for every other secret field. A temporary test session
    /// under another id connects with them (and `save_secrets` off).
    pub async fn resolve_secrets(&self, cfg: &ConnectionConfig, given: Secrets) -> Secrets {
        let Some(driver) = self.drivers.get(&cfg.driver) else {
            return given;
        };
        let manifest = driver.manifest().clone();
        self.shared.connect_secrets(cfg, &manifest, given).await
    }

    /// Closes every session of the connection (the explorer's ends `Disconnected`), forgets
    /// what `connect` kept, and clears its explorer cache.
    pub fn disconnect(&self, conn_id: &str) {
        self.close_sessions(conn_id, false);
    }

    /// Like [`Engine::disconnect`], for a connect that follows: the commit mode and the
    /// read-only switch the user chose per session are kept, unless that connect comes with
    /// another configuration or profile.
    pub fn disconnect_to_reconnect(&self, conn_id: &str) {
        self.close_sessions(conn_id, true);
    }

    fn close_sessions(&self, conn_id: &str, reconnecting: bool) {
        self.shared.kv.forget(conn_id);
        self.shared.ssh.forget_unknown(conn_id);
        self.shared.end_docs(conn_id);
        {
            let mut inner = self.shared.inner.lock();
            let key = SessionKey::meta(conn_id);
            let Some(meta) = inner.sessions.get(&key) else {
                return;
            };
            let tx = TxState::new(meta.tx.mode, meta.tx.read_only, now_ms());
            let disconnected = Session::new(SessionStatus::Disconnected, meta.io.clone(), tx);
            let keys: Vec<SessionKey> = inner
                .sessions
                .keys()
                .filter(|k| k.conn == conn_id)
                .cloned()
                .collect();
            for k in keys {
                if let Some(old) = inner.sessions.remove(&k) {
                    self.shared.retire(old);
                }
            }
            inner.sessions.insert(key, disconnected);
            let entry = inner.conns.remove(conn_id);
            if !reconnecting {
                // The next connect starts from the profile again.
                inner.prefs.retain(|k, _| k.conn != conn_id);
                inner.reopening.remove(conn_id);
            } else if let Some(entry) = entry {
                let opened_with = (entry.cfg, entry.profile);
                inner.reopening.insert(conn_id.to_string(), opened_with);
            }
            inner.explorer.remove(conn_id);
            inner.tables.retain(|(conn, _), _| conn != conn_id);
        }
        self.shared.repaint();
        tracing::info!(
            target: "sqlr_engine::session",
            op = "disconnect",
            conn = conn_id,
            "disconnected"
        );
    }

    /// The status of the connection's explorer session.
    pub fn session_status(&self, conn_id: &str) -> Option<SessionStatus> {
        let inner = self.shared.inner.lock();
        inner
            .sessions
            .get(&SessionKey::meta(conn_id))
            .map(|s| s.status.clone())
    }

    /// Whether the connection's last connect had no secret to give to the database, entered or
    /// saved; those of its SSH tunnel do not count.
    pub fn sent_no_secret(&self, conn_id: &str) -> bool {
        let inner = self.shared.inner.lock();
        inner
            .conns
            .get(conn_id)
            .and_then(|c| c.resolved.as_ref())
            .is_some_and(|secrets| {
                let mut own = secrets.0.iter().filter(|(k, _)| !k.starts_with("ssh_"));
                own.all(|(_, v)| v.is_empty())
            })
    }

    /// Whether `key`'s own session lost its connection or could not get one. The explorer
    /// session may still look connected then: it finds out at its next request.
    pub fn session_failed(&self, key: &SessionKey) -> bool {
        let inner = self.shared.inner.lock();
        inner
            .sessions
            .get(key)
            .is_some_and(|s| matches!(s.status, SessionStatus::Failed(_)))
    }

    /// Whether `key`'s own session is being opened: what runs on it waits for that.
    pub fn session_connecting(&self, key: &SessionKey) -> bool {
        let inner = self.shared.inner.lock();
        inner
            .sessions
            .get(key)
            .is_some_and(|s| matches!(s.status, SessionStatus::Connecting))
    }

    /// How long the explorer session's connect took and the SSH host key it met, once
    /// connected.
    pub fn connect_report(&self, conn_id: &str) -> Option<ConnectReport> {
        let inner = self.shared.inner.lock();
        inner.reports.get(conn_id).cloned()
    }

    /// The database the session's own connection is attached to, once connected and when the
    /// driver names one.
    pub fn session_database(&self, conn_id: &str) -> Option<String> {
        let inner = self.shared.inner.lock();
        let conn = inner
            .sessions
            .get(&SessionKey::meta(conn_id))?
            .conn
            .clone()?;
        conn.database_name().map(str::to_string)
    }

    /// The session a tab runs on: its own (`Slot::Tab`) while sessions per tab are on, or
    /// while it still has one opened before they were turned off; else the connection's
    /// explorer session.
    pub fn session(&self, conn: &str, tab: Option<u64>) -> SessionKey {
        let per_tab = self.shared.session_per_tab_for(conn);
        let own = |t: u64| SessionKey {
            conn: conn.to_string(),
            slot: Slot::Tab(t),
        };
        match tab {
            Some(t) if per_tab || self.shared.inner.lock().sessions.contains_key(&own(t)) => own(t),
            _ => SessionKey::meta(conn),
        }
    }

    /// Whether each editor tab gets its own session (default on); affects later
    /// [`Engine::session`] calls only, and a tab that has its own session keeps it until
    /// the session is closed.
    pub fn set_session_per_tab(&self, on: bool) {
        self.shared.per_tab.store(on, Ordering::Relaxed);
    }

    /// Closes a tab's session and its connection (an open transaction is rolled back by
    /// the server). The explorer session is left alone.
    pub fn close_session(&self, key: &SessionKey) {
        if key.slot == Slot::Meta {
            return;
        }
        {
            let mut inner = self.shared.inner.lock();
            inner.prefs.remove(key);
            if let Some(old) = inner.sessions.remove(key) {
                self.shared.retire(old);
            }
        }
        self.shared.repaint();
        tracing::info!(
            target: "sqlr_engine::session",
            op = "close_session",
            conn = key.conn,
            slot = ?key.slot,
            "session closed"
        );
    }

    /// The engine session key for an MCP agent (`agent_id` is the MCP session id) on
    /// `conn`.
    pub fn agent_session(&self, conn: &str, agent_id: &str) -> SessionKey {
        SessionKey::agent(conn, agent_id)
    }

    /// Prepares an agent session: `read_only` forces the server-side read-only flag (a
    /// `Read` exposure), and the profile still supplies the commit mode. The session opens
    /// lazily on its first query.
    pub fn prepare_agent_session(&self, key: &SessionKey, read_only: bool) {
        if !matches!(key.slot, Slot::Agent(_)) {
            return;
        }
        let mut inner = self.shared.inner.lock();
        let Some(entry) = inner.conns.get(&key.conn) else {
            return;
        };
        let mode = entry.commit_mode(entry.profile.commit_mode);
        let profile_read_only = entry.profile.read_only;
        inner
            .prefs
            .insert(key.clone(), (mode, read_only || profile_read_only));
    }

    /// Closes every agent session of one MCP session: pending queries are cancelled, their
    /// results closed and the connections retired (open transactions roll back when the
    /// server connection goes away).
    pub fn close_agent_sessions(&self, agent_id: &str) {
        let mut results = Vec::new();
        {
            let mut inner = self.shared.inner.lock();
            let keys: Vec<SessionKey> = inner
                .sessions
                .keys()
                .filter(|k| matches!(&k.slot, Slot::Agent(a) if a == agent_id))
                .cloned()
                .collect();
            results.extend(
                inner
                    .results
                    .iter()
                    .filter(|(_, e)| matches!(&e.key.slot, Slot::Agent(a) if a == agent_id))
                    .map(|(q, _)| *q),
            );
            for key in keys {
                inner.prefs.remove(&key);
                if let Some(old) = inner.sessions.remove(&key) {
                    self.shared.retire(old);
                }
            }
        }
        for q in results {
            self.shared.close_query(q);
        }
        self.shared.close_agent_docs(agent_id);
        self.shared.repaint();
    }

    /// Closes every agent session on one connection (exposure became `None`).
    pub fn close_agent_sessions_for_connection(&self, conn: &str) {
        let mut results = Vec::new();
        {
            let mut inner = self.shared.inner.lock();
            let keys: Vec<SessionKey> = inner
                .sessions
                .keys()
                .filter(|k| k.conn == conn && matches!(k.slot, Slot::Agent(_)))
                .cloned()
                .collect();
            results.extend(
                inner
                    .results
                    .iter()
                    .filter(|(_, e)| e.key.conn == conn && matches!(e.key.slot, Slot::Agent(_)))
                    .map(|(q, _)| *q),
            );
            for key in keys {
                inner.prefs.remove(&key);
                if let Some(old) = inner.sessions.remove(&key) {
                    self.shared.retire(old);
                }
            }
        }
        for q in results {
            self.shared.close_query(q);
        }
        self.shared.repaint();
    }

    /// Whether the connection's metadata session was opened and is live (the explorer
    /// shows the connection).
    pub fn is_connected(&self, conn_id: &str) -> bool {
        self.shared.live_io(conn_id).is_some()
    }

    /// Loads the children of `path` into the explorer cache; a no-op if they are already
    /// loading or loaded. Waits for a session that is still connecting.
    pub fn browse(&self, conn_id: &str, path: NodePath) {
        {
            let mut inner = self.shared.inner.lock();
            let io = inner
                .sessions
                .get(&SessionKey::meta(conn_id))
                .filter(|s| s.is_live())
                .map(|s| s.io.clone());
            let absence = inner.absence(&SessionKey::meta(conn_id));
            let cache = inner.explorer.entry(conn_id.to_string()).or_default();
            if matches!(
                cache.get(&path),
                Some(LoadState::Loading | LoadState::Ready(_))
            ) {
                return;
            }
            match io {
                None => {
                    cache.insert(path, LoadState::Failed(absence));
                }
                Some(io) => {
                    cache.insert(path.clone(), LoadState::Loading);
                    self.send(Command::Browse {
                        conn_id: conn_id.to_string(),
                        path,
                        io,
                        soft: false,
                    });
                }
            }
        }
        self.shared.repaint();
    }

    /// Drops the cached subtree at `path`, then browses it again. Refreshing the root, or
    /// the node that holds the connection's schemas, also invalidates its catalog (§7.8).
    pub fn refresh(&self, conn_id: &str, path: NodePath) {
        let schema_path = {
            let inner = self.shared.inner.lock();
            let conn = inner
                .sessions
                .get(&SessionKey::meta(conn_id))
                .and_then(|s| s.conn.clone());
            conn.map(|c| c.schema_path()).unwrap_or_default()
        };
        if schema_path.segments().starts_with(path.segments()) {
            self.invalidate_catalog(conn_id);
        }
        {
            let mut inner = self.shared.inner.lock();
            if let Some(cache) = inner.explorer.get_mut(conn_id) {
                cache.retain(|p, _| !p.segments().starts_with(path.segments()));
            }
        }
        self.browse(conn_id, path);
    }

    pub fn children(&self, conn_id: &str, path: &NodePath) -> Option<LoadState<Vec<Node>>> {
        let inner = self.shared.inner.lock();
        inner.explorer.get(conn_id)?.get(path).cloned()
    }

    /// SQL that opens `node`'s data, in the connected session's dialect.
    pub fn open_data_sql(
        &self,
        conn_id: &str,
        node: &Node,
        limit: Option<usize>,
    ) -> Option<String> {
        self.open_data_target(conn_id, node, limit)
            .map(|(_, sql)| sql)
    }

    /// The database a node's data must be read from (when it is not the connection's own)
    /// and the SQL that opens it.
    pub fn open_data_target(
        &self,
        conn_id: &str,
        node: &Node,
        limit: Option<usize>,
    ) -> Option<(Option<String>, String)> {
        let conn = {
            let inner = self.shared.inner.lock();
            inner
                .sessions
                .get(&SessionKey::meta(conn_id))?
                .conn
                .clone()?
        };
        let database = conn.database_for_path(&node.path);
        let sql = conn.relational()?.dialect().select_all(node, limit)?;
        Some((database, sql))
    }

    /// Runs `sql` on the explorer session; see [`Engine::execute_in`].
    pub fn execute(&self, conn_id: &str, sql: String, page_size: usize) -> QueryId {
        self.execute_in(&SessionKey::meta(conn_id), None, sql, page_size)
    }

    /// Like [`Engine::execute`], on the server database `database` when given.
    pub fn execute_on(
        &self,
        conn_id: &str,
        database: Option<&str>,
        sql: String,
        page_size: usize,
    ) -> QueryId {
        self.execute_in(&SessionKey::meta(conn_id), database, sql, page_size)
    }

    /// Runs `sql` on the session `key` (on the server database `database` when given) and
    /// fetches its first page. A tab session opens on its first run, and any session whose
    /// connection was lost reconnects. Earlier queries on the session stop fetching and end
    /// `Ready { more: false }` (`cut_short` if rows may remain); executes on one session
    /// start in issue order. The session's commit mode and read-only flag apply (§7.9).
    pub fn execute_in(
        &self,
        key: &SessionKey,
        database: Option<&str>,
        sql: String,
        page_size: usize,
    ) -> QueryId {
        let database = database.map(str::to_string);
        let (q, _) = self
            .shared
            .start_query(key, database, sql, page_size, false);
        q
    }

    /// Like [`Engine::execute_in`], but a read (`StatementClass::Read`) opens no transaction
    /// in Manual mode: an object editor's Data page, whose edits open one when applied. A
    /// read inside an open transaction still runs in it; any other statement follows the
    /// commit mode.
    pub fn read_in(
        &self,
        key: &SessionKey,
        database: Option<&str>,
        sql: String,
        page_size: usize,
    ) -> QueryId {
        let database = database.map(str::to_string);
        let (q, _) = self.shared.start_query(key, database, sql, page_size, true);
        q
    }

    /// Runs `statements` on the explorer session; see [`Engine::execute_script_in`].
    pub fn execute_script(
        &self,
        conn_id: &str,
        statements: Vec<String>,
        page_size: usize,
        on_error: ScriptOnError,
    ) -> ScriptId {
        self.execute_script_in(
            &SessionKey::meta(conn_id),
            None,
            statements,
            page_size,
            on_error,
        )
    }

    /// Like [`Engine::execute_script`], on the server database `database` when given.
    pub fn execute_script_on(
        &self,
        conn_id: &str,
        database: Option<&str>,
        statements: Vec<String>,
        page_size: usize,
        on_error: ScriptOnError,
    ) -> ScriptId {
        self.execute_script_in(
            &SessionKey::meta(conn_id),
            database,
            statements,
            page_size,
            on_error,
        )
    }

    /// Runs `statements` one after another on the session `key`, each as its own query
    /// (with its own result and history entry), stopping at the first failure with `Stop`.
    /// Each statement waits for the previous one's first page or outcome, then takes the
    /// session's stream over, so an earlier rows result with rows left ends `cut_short`.
    pub fn execute_script_in(
        &self,
        key: &SessionKey,
        database: Option<&str>,
        statements: Vec<String>,
        page_size: usize,
        on_error: ScriptOnError,
    ) -> ScriptId {
        let (id, run) = self.shared.start_script(
            key,
            database.map(str::to_string),
            statements,
            page_size,
            on_error,
        );
        self.send(Command::RunScript(run));
        self.shared.repaint();
        id
    }

    /// The script's progress. Do not hold its guard while calling other `Engine` methods.
    pub fn script(&self, id: ScriptId) -> Option<Arc<RwLock<ScriptState>>> {
        self.shared.scripts.state(id)
    }

    /// The result of every statement the script started, in statement order: one per
    /// executed statement, whatever it returned. Empty once the script is closed.
    pub fn script_queries(&self, id: ScriptId) -> Vec<QueryId> {
        self.shared.scripts.queries(id)
    }

    /// Cancels the running statement; the script runs no more.
    pub fn cancel_script(&self, id: ScriptId) {
        self.shared.cancel_script(id);
    }

    /// Closes every result of the script, then forgets it.
    pub fn close_script(&self, id: ScriptId) {
        self.shared.close_script(id);
    }

    /// The session's transaction state: its own once opened, else the state it will open
    /// with. `None` for a connection that is not connected.
    pub fn transaction(&self, key: &SessionKey) -> Option<TxState> {
        let inner = self.shared.inner.lock();
        let timeout = inner
            .conns
            .get(&key.conn)
            .and_then(|c| c.profile.idle_tx_timeout_min);
        match inner.sessions.get(key) {
            Some(s) => {
                let mut tx = s.tx.clone();
                tx.idle_timeout = tx.is_open()
                    && s.active.is_none()
                    && timeout.is_some_and(|min| {
                        now_ms() - tx.last_activity_ms >= i64::from(min) * 60_000
                    });
                Some(tx)
            }
            None => inner.initial_tx(key),
        }
    }

    /// Every session with an open (or failed) transaction, sorted by connection then slot.
    pub fn open_transactions(&self) -> Vec<(SessionKey, TxState)> {
        let mut open: Vec<(SessionKey, TxState)> = {
            let inner = self.shared.inner.lock();
            inner
                .sessions
                .iter()
                .filter(|(_, s)| s.tx.is_open())
                .map(|(k, _)| k.clone())
                .collect::<Vec<_>>()
        }
        .into_iter()
        .filter_map(|k| Some((k.clone(), self.transaction(&k)?)))
        .collect();
        open.sort_by_key(|(k, _)| {
            let slot = match &k.slot {
                Slot::Meta => 0,
                Slot::Tab(t) => t + 1,
                Slot::Agent(_) => 1,
            };
            (k.conn.clone(), slot)
        });
        open
    }

    /// Sets the session's commit mode. Switching to `Auto` while a transaction is open is
    /// refused (the UI asks to commit or roll back first).
    pub fn set_commit_mode(&self, key: &SessionKey, mode: CommitMode) {
        {
            let mut inner = self.shared.inner.lock();
            let mode = inner
                .conns
                .get(&key.conn)
                .map_or(CommitMode::Auto, |entry| entry.commit_mode(mode));
            let Some(mut tx) = inner
                .sessions
                .get(key)
                .map(|s| s.tx.clone())
                .or_else(|| inner.initial_tx(key))
            else {
                return;
            };
            if mode == CommitMode::Auto && tx.is_open() {
                return;
            }
            tx.mode = mode;
            if let Some(s) = inner.sessions.get_mut(key) {
                s.tx.mode = mode;
            }
            inner.prefs.insert(key.clone(), (tx.mode, tx.read_only));
        }
        self.shared.repaint();
    }

    /// Turns the session's read-only mode on or off: the dialect's `read_only_sql` runs in
    /// the session's order (and again after a reconnect), and statements that modify are
    /// refused before they reach the driver. On a live session the flag changes once the
    /// server accepted the switch; a refusal keeps it and becomes a notice.
    pub fn set_read_only(&self, key: &SessionKey, on: bool) {
        {
            let mut inner = self.shared.inner.lock();
            let Some(tx) = inner
                .sessions
                .get(key)
                .map(|s| s.tx.clone())
                .or_else(|| inner.initial_tx(key))
            else {
                return;
            };
            match inner.sessions.get_mut(key) {
                Some(s) if s.is_live() => {
                    let io = s.io.clone();
                    self.send(Command::Tx {
                        key: key.clone(),
                        ticket: io.issue_ticket(),
                        io,
                        op: TxOp::SetReadOnly(on),
                    });
                }
                // Applied when the session (re)connects.
                Some(s) => {
                    s.tx.read_only = on;
                    inner.prefs.insert(key.clone(), (tx.mode, on));
                }
                None => {
                    inner.prefs.insert(key.clone(), (tx.mode, on));
                }
            }
        }
        self.shared.repaint();
    }

    /// Whether the connection's policy (its profile and Safety flags) makes its sessions
    /// read-only. A change reaches the open ones at once; an agent's can only become
    /// read-only, since its access may ask for it.
    pub fn set_read_only_policy(&self, conn_id: &str, on: bool) {
        let keys: Vec<SessionKey> = {
            let mut inner = self.shared.inner.lock();
            let Some(entry) = inner.conns.get_mut(conn_id) else {
                return;
            };
            if entry.profile.read_only == on {
                return;
            }
            entry.profile.read_only = on;
            let mut keys: Vec<SessionKey> = inner
                .sessions
                .keys()
                .chain(inner.prefs.keys())
                .filter(|k| k.conn == conn_id && (on || !matches!(k.slot, Slot::Agent(_))))
                .cloned()
                .collect();
            let mut seen = HashSet::new();
            keys.retain(|k| seen.insert(k.clone()));
            keys
        };
        for key in keys {
            self.set_read_only(&key, on);
        }
    }

    /// Commits the session's open transaction.
    pub fn commit(&self, key: &SessionKey) {
        self.tx_op(key, TxOp::Commit);
    }

    /// Rolls the session's open transaction back, interrupting a running query first.
    pub fn rollback(&self, key: &SessionKey) {
        let active = {
            let inner = self.shared.inner.lock();
            inner.sessions.get(key).and_then(|s| s.active)
        };
        if let Some(q) = active {
            self.shared.cancel_query(q);
        }
        self.tx_op(key, TxOp::Rollback);
    }

    /// Sets a savepoint in the open transaction.
    pub fn savepoint(&self, key: &SessionKey, name: String) {
        self.tx_op(key, TxOp::Savepoint(name));
    }

    /// Rolls the open transaction back to `name`; later savepoints are forgotten.
    pub fn rollback_to(&self, key: &SessionKey, name: String) {
        self.tx_op(key, TxOp::RollbackTo(name));
    }

    /// The driver of a Connection used in this session.
    pub fn driver_of(&self, conn: &str) -> Option<String> {
        self.shared.inner.lock().driver_of(conn)
    }

    /// Fetches one more page; ignored unless the result is `Ready { more: true }`.
    pub fn fetch_more(&self, q: QueryId) {
        self.start_fetch(q, false);
    }

    pub fn set_page_size(&self, q: QueryId, page_size: usize) {
        if let Some(result) = self.result(q) {
            result.write().page_size = page_size.max(1);
            self.shared.repaint();
        }
    }

    /// Caps the rows a `fetch_all` keeps: at the cap the stream is closed and the result
    /// ends `Ready { more: false }` with a warning note. Rows fetched by `fetch_more` count.
    /// `0` means no cap.
    pub fn set_row_cap(&self, cap: usize) {
        let cap = if cap == 0 { usize::MAX } else { cap };
        self.shared.row_cap.store(cap, Ordering::Relaxed);
    }

    /// Memory retained by one SQL result and by all SQL results, in bytes. Zero disables
    /// a limit. Later fetches spill older chunks to temporary storage as needed.
    pub fn set_result_memory_limits(&self, per_result: usize, total: usize) {
        self.shared.result_byte_cap.store(
            if per_result == 0 {
                usize::MAX
            } else {
                per_result
            },
            Ordering::Relaxed,
        );
        self.shared.result_budget.limit.store(
            if total == 0 { usize::MAX } else { total },
            Ordering::Relaxed,
        );
    }

    /// What one connection overrides of the global session, timeout and row-cap settings;
    /// the default (nothing overridden) clears it. A `row_cap` of `0` means no cap.
    pub fn set_connection_settings(&self, conn_id: &str, settings: ConnectionSettings) {
        let mut all = self.shared.conn_settings.lock();
        if settings == ConnectionSettings::default() {
            all.remove(conn_id);
        } else {
            all.insert(conn_id.to_string(), settings);
        }
    }

    /// The display formats text exports (CSV, TSV, Markdown) write with, or `None` for the
    /// raw values.
    pub fn set_export_formats(&self, formats: Option<sqlr_core::DataFormats>) {
        *self.shared.export_formats.lock() = formats;
    }

    /// Deletes the connection's history entries, or every connection's with `None`.
    pub fn clear_history(&self, conn_id: Option<&str>) {
        self.shared.clear_history(conn_id.map(str::to_string));
    }

    /// Fetches page after page until the stream is exhausted.
    pub fn fetch_all(&self, q: QueryId) {
        self.start_fetch(q, true);
    }

    /// Interrupts a running query; a no-op if it is not running.
    pub fn cancel(&self, q: QueryId) {
        self.shared.cancel_query(q);
    }

    /// Forgets the result, interrupting it if running and closing its stream.
    pub fn close_result(&self, q: QueryId) {
        self.shared.close_query(q);
    }

    /// The shared result, updated by the runtime as pages arrive. Do not hold its guard
    /// while calling other `Engine` methods: some of them lock the result too.
    pub fn result(&self, q: QueryId) -> Option<Arc<RwLock<QueryResult>>> {
        self.shared.result(q)
    }

    /// How long the query has been running; `None` when it is not.
    pub fn running_for(&self, q: QueryId) -> Option<Duration> {
        let running = self.result(q)?.read().status == QueryStatus::Running;
        let inner = self.shared.inner.lock();
        running.then(|| inner.results.get(&q).map(|e| e.started.elapsed()))?
    }

    /// `q` and the results that follow it in the same statement, as far as they arrived.
    pub fn results_from(&self, q: QueryId) -> Vec<QueryId> {
        let mut all = vec![q];
        while let Some(next) = all
            .last()
            .and_then(|q| self.result(*q))
            .and_then(|r| r.read().next)
        {
            all.push(next);
        }
        all
    }

    /// A snapshot of the connection's own catalog; cheap to take every frame.
    pub fn catalog(&self, conn_id: &str) -> Option<Arc<ConnCatalog>> {
        self.catalog_in(conn_id, None)
    }

    /// A snapshot of the catalog of `database` on `conn_id` (`None` for the connection's
    /// own database); cheap to take every frame.
    pub fn catalog_in(&self, conn_id: &str, database: Option<&str>) -> Option<Arc<ConnCatalog>> {
        self.shared.catalog.snapshot(conn_id, database)
    }

    /// Every catalog the engine holds, sorted by connection id.
    pub fn all_catalogs(&self) -> Vec<(String, Arc<ConnCatalog>)> {
        self.shared.catalog.all()
    }

    /// Bumps on every catalog change.
    pub fn catalog_revision(&self) -> u64 {
        self.shared.catalog.revision()
    }

    /// Loads `need` into the catalog in the background. Ignored without a live session;
    /// a no-op while it is loading, or once it is loaded and fresh. Waits for a session
    /// that is still connecting.
    pub fn load_catalog(&self, conn_id: &str, need: CatalogNeed) {
        self.load_catalog_in(conn_id, None, need);
    }

    /// Like [`Engine::load_catalog`], for `database` on the same connection (`None` for the
    /// connection's own database). A catalog of another database opens a connection to it
    /// when needed.
    pub fn load_catalog_in(&self, conn_id: &str, database: Option<&str>, need: CatalogNeed) {
        let Some(io) = self.shared.live_io(conn_id) else {
            return;
        };
        if let Some(token) = self
            .shared
            .catalog
            .begin(conn_id, database, &need, &io, false)
        {
            self.send(Command::LoadCatalog {
                conn_id: conn_id.to_string(),
                database: database.map(str::to_string),
                need,
                io,
                token,
            });
            self.shared.repaint();
        }
    }

    /// Forgets the connection's catalog, in memory and in `sqlr.db`.
    pub fn invalidate_catalog(&self, conn_id: &str) {
        self.shared.invalidate_catalog(conn_id);
    }

    /// Replaces the channel's query; its results land in [`Engine::history`].
    pub fn search_history(&self, channel: HistoryChannel, q: HistoryQuery) {
        self.shared.search_history(channel, q);
    }

    /// Searches the history once, outside the History panel's channels, over the entries of
    /// `conns` only: the filter applies before the limit. The answer arrives on the returned
    /// receiver, from the `sqlr.db` worker.
    pub fn find_history(
        &self,
        q: HistoryQuery,
        conns: Vec<String>,
    ) -> tokio::sync::oneshot::Receiver<Result<Vec<sqlr_core::HistoryEntry>, sqlr_store::StoreError>>
    {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.shared.db.push(move |db| {
            let _ = tx.send(db.search_history_in(&q, &conns));
        });
        rx
    }

    /// The channel's query and results; `None` until it is first searched. The results
    /// follow new history entries.
    pub fn history(&self, channel: HistoryChannel) -> Option<HistoryView> {
        self.shared.history(channel)
    }

    /// Every snippet, sorted by `(folder, name)`; empty until loaded at startup.
    pub fn snippets(&self) -> Arc<Vec<Snippet>> {
        self.shared.snippets()
    }

    /// Inserts or replaces (by id) a snippet: in memory at once, in `sqlr.db` behind.
    pub fn save_snippet(&self, s: Snippet) {
        self.shared.save_snippet(s);
    }

    pub fn delete_snippet(&self, id: &str) {
        self.shared.delete_snippet(id);
    }

    /// Saved connections by when they last connected, most recent first: loaded from
    /// `sqlr.db` at startup and updated on every successful connect (not for transient
    /// sessions, whose ids hold a `:`).
    pub fn recent(&self) -> Arc<Vec<(String, i64)>> {
        self.shared.recent()
    }

    /// Relations whose data was opened lately, most recent first, at most
    /// [`sqlr_store::RECENT_OBJECTS_KEEP`]: loaded from `sqlr.db` at startup and updated by
    /// [`Engine::touch_recent_object`].
    pub fn recent_objects(&self) -> Arc<Vec<RecentObject>> {
        self.shared.recent_objects()
    }

    /// Records that `object`'s data was just opened (its time is set to now); ignored for
    /// transient sessions.
    pub fn touch_recent_object(&self, object: RecentObject) {
        self.shared.touch_recent_object(object);
    }

    /// Forgets a deleted connection's recent use and its recently opened relations.
    pub fn forget_recent(&self, conn_id: &str) {
        self.shared.forget_recent(conn_id);
    }

    /// How many children of `path` are loaded, without copying them; `None` until they are.
    pub fn child_count(&self, conn_id: &str, path: &NodePath) -> Option<usize> {
        let inner = self.shared.inner.lock();
        match inner.explorer.get(conn_id)?.get(path)? {
            LoadState::Ready(nodes) => Some(nodes.len()),
            _ => None,
        }
    }

    /// Background failures (persistence, commits and other transaction commands) since the
    /// last call, oldest first.
    pub fn take_notices(&self) -> Vec<String> {
        self.shared.take_notices()
    }

    /// Whether a transaction command failed since the last call. The end-transaction prompt
    /// abandons its action only for this, not for an unrelated persistence notice.
    pub fn take_tx_failure(&self) -> bool {
        self.shared.tx_failure.swap(false, Ordering::Relaxed)
    }

    /// Describes `table` (columns and keys) on the session `key` in the background; the
    /// result lands in [`Engine::table_info`]. A no-op while it is loading.
    pub fn describe(&self, key: &SessionKey, table: TableRef) {
        {
            let mut inner = self.shared.inner.lock();
            let entry = (key.conn.clone(), table.clone());
            if inner.tables.get(&entry) == Some(&LoadState::Loading) {
                return;
            }
            let io = self.shared.live_or_reopen(&mut inner, key);
            match io {
                None => {
                    inner
                        .tables
                        .insert(entry, LoadState::Failed(not_connected()));
                }
                Some(io) => {
                    inner.tables.insert(entry, LoadState::Loading);
                    self.send(Command::Describe {
                        key: key.clone(),
                        io,
                        table,
                    });
                }
            }
        }
        self.shared.repaint();
    }

    /// The description of `table` on connection `conn`, once [`Engine::describe`] ran.
    pub fn table_info(&self, conn: &str, table: &TableRef) -> Option<LoadState<TableInfo>> {
        let inner = self.shared.inner.lock();
        inner
            .tables
            .get(&(conn.to_string(), table.clone()))
            .cloned()
    }

    /// Applies `changeset` on the session `key`, in the session's order: in its own
    /// transaction under auto-commit, else inside the session's transaction (opened when
    /// none is), behind a savepoint. Every `UPDATE` and `DELETE` must affect exactly one
    /// row, or the whole changeset is undone and the row named
    /// ([`ApplyReport::failed`](crate::ApplyReport)). Refused on a read-only session.
    pub fn apply_changeset(&self, key: &SessionKey, changeset: Changeset) -> JobId {
        let job = self.shared.jobs.create(JobKind::Apply);
        let id = job.id;
        let io = {
            let mut inner = self.shared.inner.lock();
            self.shared.live_or_reopen(&mut inner, key)
        };
        match io {
            None => self
                .shared
                .jobs
                .finish(id, JobOutcome::Failed(not_connected())),
            Some(io) => self.send(Command::Apply {
                job,
                key: key.clone(),
                ticket: io.issue_ticket(),
                io,
                changeset,
            }),
        }
        self.shared.repaint();
        id
    }

    /// Writes `source` to `path` in `format` as a job: a re-run streams every row in chunks
    /// on its session (in the session's order); the file appears only once complete.
    pub fn export(&self, source: ExportSource, format: TextFormat, path: PathBuf) -> JobId {
        let job = self.shared.jobs.create(JobKind::Export);
        job.describe(format!("Export to {}", file_name(&path)));
        let id = job.id;
        let work = match source {
            ExportSource::Loaded(q) => Work::ExportLoaded { q, format, path },
            ExportSource::Rerun { key, database, sql } => {
                let io = {
                    let mut inner = self.shared.inner.lock();
                    self.shared.live_or_reopen(&mut inner, &key)
                };
                match io {
                    None => {
                        self.shared
                            .jobs
                            .finish(id, JobOutcome::Failed(not_connected()));
                        return id;
                    }
                    Some(io) => Work::ExportRerun {
                        key,
                        ticket: io.issue_ticket(),
                        io,
                        database,
                        sql,
                        format,
                        path,
                    },
                }
            }
        };
        self.send(Command::Transfer(TransferRun { job, work }));
        self.shared.repaint();
        id
    }

    /// Dumps the whole `database` of `conn` with its native tool to `path` (a file, or a
    /// directory for PostgreSQL's directory format), as a [`JobKind::Dump`] job.
    pub fn run_dump(
        &self,
        conn: &str,
        database: &str,
        options: DumpOptions,
        path: PathBuf,
    ) -> JobId {
        let job = self.shared.jobs.create(JobKind::Dump);
        job.describe(format!("Dump {database} to {}", file_name(&path)));
        let id = job.id;
        self.send(Command::Tool {
            job,
            conn: conn.to_string(),
            database: database.to_string(),
            path,
            work: crate::tools::ToolWork::Dump(options),
        });
        self.shared.repaint();
        id
    }

    /// Restores the archive at `path` into `database` on `conn` with its native tool, as a
    /// [`JobKind::Restore`] job.
    pub fn run_restore(
        &self,
        conn: &str,
        database: &str,
        options: RestoreOptions,
        path: PathBuf,
    ) -> JobId {
        let job = self.shared.jobs.create(JobKind::Restore);
        job.describe(format!("Restore {} into {database}", file_name(&path)));
        let id = job.id;
        self.send(Command::Tool {
            job,
            conn: conn.to_string(),
            database: database.to_string(),
            path,
            work: crate::tools::ToolWork::Restore(options),
        });
        self.shared.repaint();
        id
    }

    /// Reads what the file or directory at `path` holds, as a [`JobKind::ProbeArchive`] job
    /// ending [`JobOutcome::ArchiveProbed`]: the restore dialog's "Detected: …".
    pub fn probe_archive(&self, path: PathBuf) -> JobId {
        let job = self.shared.jobs.create(JobKind::ProbeArchive);
        let id = job.id;
        self.send(Command::ProbeArchive { job, path });
        id
    }

    /// Inserts the rows of the file at `path` into `target` as a job, on the session `key`
    /// in its order: `mapping` pairs each source column with a target column (`None` skips
    /// it); text is converted to the target column's type. One transaction (or one per
    /// batch); refused on a read-only session or with a transaction open.
    pub fn import(
        &self,
        key: &SessionKey,
        path: PathBuf,
        format: TextFormat,
        target: TableRef,
        mapping: Vec<(usize, Option<String>)>,
        options: ImportOptions,
    ) -> JobId {
        let job = self.shared.jobs.create(JobKind::Import);
        job.describe(format!("Import {} into {}", file_name(&path), target.name));
        let id = job.id;
        let io = {
            let mut inner = self.shared.inner.lock();
            self.shared.live_or_reopen(&mut inner, key)
        };
        match io {
            None => self
                .shared
                .jobs
                .finish(id, JobOutcome::Failed(not_connected())),
            Some(io) => self.send(Command::Transfer(TransferRun {
                job,
                work: Work::Import {
                    key: key.clone(),
                    ticket: io.issue_ticket(),
                    io,
                    path,
                    format,
                    target,
                    mapping: mapping.into_iter().map(Into::into).collect(),
                    options,
                },
            })),
        }
        self.shared.repaint();
        id
    }

    /// Reads the column names and the first 100 rows of a file as a job
    /// ([`JobOutcome::Preview`]).
    pub fn preview_file(&self, path: PathBuf, format: TextFormat) -> JobId {
        let job = self.shared.jobs.create(JobKind::Preview);
        let id = job.id;
        self.send(Command::Transfer(TransferRun {
            job,
            work: Work::Preview { path, format },
        }));
        id
    }

    /// Encodes the cells of `rows` × `cols` of a result (in the given orders) as a job
    /// ([`JobOutcome::Copied`]), for clipboard text too large to build on the UI thread.
    pub fn copy_text(
        &self,
        q: QueryId,
        rows: Vec<usize>,
        cols: Vec<usize>,
        format: TextFormat,
    ) -> JobId {
        let job = self.shared.jobs.create(JobKind::Clipboard);
        let id = job.id;
        self.send(Command::Transfer(TransferRun {
            job,
            work: Work::Copy {
                q,
                rows,
                cols,
                format,
            },
        }));
        id
    }

    /// Writes `text` to `path` as a job (an export of text the UI built, such as rejected
    /// import rows); ends `Exported` with its line count.
    pub fn save_text(&self, path: PathBuf, text: String) -> JobId {
        let job = self.shared.jobs.create(JobKind::Export);
        let id = job.id;
        self.send(Command::Transfer(TransferRun {
            job,
            work: Work::SaveText { path, text },
        }));
        id
    }

    /// Copies a file the engine produced (an import's rejected rows) to `to`.
    pub fn copy_file(&self, from: PathBuf, to: PathBuf) -> JobId {
        let job = self.shared.jobs.create(JobKind::Export);
        let id = job.id;
        self.send(Command::Transfer(TransferRun {
            job,
            work: Work::CopyFile { from, to },
        }));
        id
    }

    /// The I/O handle of a live session.
    pub(crate) fn live_io(&self, key: &SessionKey) -> Option<Arc<SessionIo>> {
        let inner = self.shared.inner.lock();
        inner
            .sessions
            .get(key)
            .filter(|s| s.is_live())
            .map(|s| s.io.clone())
    }

    /// The job's progress and outcome; `None` for an unknown or forgotten job.
    pub fn job(&self, id: JobId) -> Option<JobState> {
        self.shared.jobs.state(id)
    }

    /// Stops a running job: an export leaves no file, an import rolls back what it has
    /// not committed. A no-op once the job ended.
    pub fn cancel_job(&self, id: JobId) {
        if let Some(handle) = self.shared.jobs.cancel(id) {
            self.send(Command::Cancel(handle));
        }
        self.shared.repaint();
    }

    /// Forgets a job's state (its outcome may hold preview rows or clipboard text).
    pub fn forget_job(&self, id: JobId) {
        self.shared.jobs.forget(id);
    }

    fn start_fetch(&self, q: QueryId, all: bool) {
        let Some(result) = self.result(q) else {
            return;
        };
        let elapsed = {
            let mut r = result.write();
            if r.status != (QueryStatus::Ready { more: true }) {
                return;
            }
            r.status = QueryStatus::Running;
            r.elapsed
        };
        // The time goes on from where it was: rows waiting to be read took none.
        if let Some(entry) = self.shared.inner.lock().results.get_mut(&q) {
            entry.started = Instant::now().checked_sub(elapsed).unwrap_or(entry.started);
        }
        self.send(Command::Fetch { q, all });
        self.shared.repaint();
    }

    /// Queues `op` behind the session's earlier executes; ignored without a live session.
    fn tx_op(&self, key: &SessionKey, op: TxOp) {
        let io = {
            let inner = self.shared.inner.lock();
            inner
                .sessions
                .get(key)
                .filter(|s| s.is_live())
                .map(|s| s.io.clone())
        };
        if let Some(io) = io {
            self.send(Command::Tx {
                key: key.clone(),
                ticket: io.issue_ticket(),
                io,
                op,
            });
        }
    }

    fn send(&self, cmd: Command) {
        self.shared.send(cmd);
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A path's last part, for a label.
pub(crate) fn file_name(path: &std::path::Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

struct ResultEntry {
    result: Arc<RwLock<QueryResult>>,
    key: SessionKey,
    /// The session the query runs on; `None` if it failed before reaching one.
    io: Option<Arc<SessionIo>>,
    started: Instant,
    /// Wall-clock time of the `execute`, in Unix milliseconds.
    started_at_ms: i64,
    cancel_requested: bool,
    /// The later query that was issued on the same session and will take its stream.
    superseded_by: Option<QueryId>,
    /// The query's history entry was recorded (when its status first left `Running`).
    recorded: bool,
    /// Signalled (once, with a stored permit) when the status first leaves `Running`, or
    /// when the result is closed before that.
    settled: Arc<Notify>,
    /// A read that opens no Manual transaction ([`Engine::read_in`]).
    outside_tx: bool,
    /// The open transaction had written when the statement ran.
    saw_writes: bool,
    /// The query was already run again on a fresh connection after a connection error.
    retried: bool,
    /// The session was replaced under the queued query and it was moved to the new one.
    rebounded: bool,
    /// The connection the statement ran on, which holds what the server said about it.
    ran_on: Option<Weak<dyn Connection>>,
}

/// What a native tool needs from a connection, cloned out of [`Inner`].
pub(crate) struct ToolConn {
    /// What the server calls itself ("MariaDB"); empty while disconnected.
    pub product: String,
    pub cfg: ConnectionConfig,
    pub manifest: DriverManifest,
    pub given: Secrets,
    pub resolved: Option<Secrets>,
    pub tunnel: Arc<TunnelSlot>,
}

/// What `connect` keeps to open (and reopen) the connection's sessions.
pub(crate) struct ConnEntry {
    driver: Arc<dyn Driver>,
    pub(crate) cfg: ConnectionConfig,
    secrets: Secrets,
    profile: ConnectionProfile,
    /// The connection's one SSH tunnel, shared by its sessions.
    tunnel: Arc<TunnelSlot>,
    /// `secrets` completed from the keychain on the first connect.
    resolved: Option<Secrets>,
}

impl ConnEntry {
    fn commit_mode(&self, requested: CommitMode) -> CommitMode {
        if self.driver.manifest().capabilities.transactions {
            requested
        } else {
            CommitMode::Auto
        }
    }
}

#[derive(Default)]
pub(crate) struct Inner {
    pub(crate) sessions: HashMap<SessionKey, Session>,
    pub(crate) conns: HashMap<String, ConnEntry>,
    /// Commit mode and read-only flag the user set per session; they outlive reconnects.
    pub(crate) prefs: HashMap<SessionKey, (CommitMode, bool)>,
    /// The last connect report of each connection's explorer session.
    reports: HashMap<String, ConnectReport>,
    /// What a connection closed only to connect again was opened with, while it is closed.
    reopening: HashMap<String, (ConnectionConfig, ConnectionProfile)>,
    pub(crate) explorer: HashMap<String, HashMap<NodePath, LoadState<Vec<Node>>>>,
    /// Table descriptions by connection id and table.
    pub(crate) tables: HashMap<(String, TableRef), LoadState<TableInfo>>,
    results: HashMap<QueryId, ResultEntry>,
    next_query: u64,
}

impl Inner {
    /// Why the session `key` has no connection: the error its connect, or the connection it
    /// lost, failed with, else that it is not connected.
    pub(crate) fn absence(&self, key: &SessionKey) -> DriverError {
        match self.sessions.get(key).map(|s| &s.status) {
            Some(SessionStatus::Failed(e)) => e.clone(),
            _ => not_connected(),
        }
    }

    pub(crate) fn supports_transactions(&self, conn: &str) -> bool {
        self.conns
            .get(conn)
            .is_some_and(|entry| entry.driver.manifest().capabilities.transactions)
    }

    /// The session for `key`, if it is still the one `io` belongs to.
    pub(crate) fn session(
        &mut self,
        key: &SessionKey,
        io: &Arc<SessionIo>,
    ) -> Option<&mut Session> {
        self.sessions
            .get_mut(key)
            .filter(|s| Arc::ptr_eq(&s.io, io))
    }

    /// The driver id of a connection, whether or not it is connected.
    pub(crate) fn driver_of(&self, conn: &str) -> Option<String> {
        self.conns.get(conn).map(|e| e.cfg.driver.clone())
    }

    /// The connection's configuration and secrets for a native tool, when it was connected
    /// at least once.
    pub(crate) fn tool_conn(&self, conn: &str) -> Option<ToolConn> {
        let entry = self.conns.get(conn)?;
        let product = match self
            .sessions
            .get(&SessionKey::meta(conn))
            .map(|s| &s.status)
        {
            Some(SessionStatus::Connected(info)) => info.product.clone(),
            _ => String::new(),
        };
        Some(ToolConn {
            product,
            cfg: entry.cfg.clone(),
            manifest: entry.driver.manifest().clone(),
            given: entry.secrets.clone(),
            resolved: entry.resolved.clone(),
            tunnel: entry.tunnel.clone(),
        })
    }

    /// The transaction state a session opens with: the user's settings for it, else the
    /// connection profile's. `None` when the connection is not connected.
    fn initial_tx(&self, key: &SessionKey) -> Option<TxState> {
        let entry = self.conns.get(&key.conn)?;
        let profile = &entry.profile;
        let (mode, read_only) = self
            .prefs
            .get(key)
            .copied()
            .unwrap_or((profile.commit_mode, profile.read_only));
        Some(TxState::new(entry.commit_mode(mode), read_only, now_ms()))
    }
}

/// How one page fetch ended.
enum PageEnd {
    /// `page_size` rows arrived; the stream may hold more.
    More,
    Exhausted,
    /// Cancel requested or result closed.
    Stopped,
    /// A later query on the session takes the stream over, or the stream was closed under
    /// this result.
    CutShort,
    Failed(DriverError),
}

/// The context a command task's span and an `engine_panic` incident carry.
#[derive(Clone, Default)]
struct CommandContext {
    op: &'static str,
    conn: Option<String>,
    driver: Option<String>,
    database: Option<String>,
    query_id: Option<u64>,
    job_id: Option<u64>,
    job_kind: Option<JobKind>,
    connect: Option<(SessionKey, Arc<SessionIo>)>,
}

impl CommandContext {
    fn of(shared: &Shared, cmd: &Command) -> Self {
        let (op, conn, query_id, job_id, job_kind) = match cmd {
            Command::Connect { cfg, .. } => ("connect", Some(cfg.id.clone()), None, None, None),
            Command::Browse { conn_id, .. } => ("browse", Some(conn_id.clone()), None, None, None),
            Command::Spawn(_) => ("object", None, None, None, None),
            Command::JobTask { id, conn, .. } => (
                "job",
                conn.clone(),
                None,
                Some(id.0),
                shared.jobs.state(*id).map(|state| state.kind),
            ),
            Command::DocTask { q, conn, .. } => {
                ("document", Some(conn.clone()), Some(q.0), None, None)
            }
            Command::Execute { q, .. } | Command::Fetch { q, .. } => {
                let conn = shared
                    .inner
                    .lock()
                    .results
                    .get(q)
                    .map(|entry| entry.key.conn.clone());
                (
                    if matches!(cmd, Command::Fetch { .. }) {
                        "fetch"
                    } else {
                        "query"
                    },
                    conn,
                    Some(q.0),
                    None,
                    None,
                )
            }
            Command::Cancel(_) => ("cancel", None, None, None, None),
            Command::WatchCancel { key, q, .. } => {
                ("cancel", Some(key.conn.clone()), Some(q.0), None, None)
            }
            Command::CloseStream { .. } => ("close_stream", None, None, None, None),
            Command::LoadCatalog { conn_id, .. } => {
                ("browse", Some(conn_id.clone()), None, None, None)
            }
            Command::RunScript(run) => ("script", Some(run.key.conn.clone()), None, None, None),
            Command::Tx { key, .. } => ("transaction", Some(key.conn.clone()), None, None, None),
            Command::Apply { job, key, .. } => (
                "job",
                Some(key.conn.clone()),
                None,
                Some(job.id.0),
                Some(JobKind::Apply),
            ),
            Command::Describe { key, .. } => ("describe", Some(key.conn.clone()), None, None, None),
            Command::Transfer(run) => ("job", None, None, Some(run.job.id.0), None),
            Command::Tool { job, conn, .. } => {
                ("job", Some(conn.clone()), None, Some(job.id.0), None)
            }
            Command::ProbeArchive { job, .. } => ("job", None, None, Some(job.id.0), None),
        };
        let driver = conn
            .as_deref()
            .and_then(|conn| shared.inner.lock().driver_of(conn));
        Self {
            op,
            conn,
            driver,
            database: match cmd {
                Command::Execute { database, .. } | Command::LoadCatalog { database, .. } => {
                    database.clone()
                }
                Command::Fetch { q, .. } => {
                    shared.result(*q).and_then(|r| r.read().database.clone())
                }
                Command::Tool { database, .. } => Some(database.clone()),
                Command::Connect { cfg, .. } => cfg.values.get("database").cloned(),
                _ => None,
            },
            query_id,
            job_id,
            job_kind,
            connect: match cmd {
                Command::Connect { key, io, .. } => Some((key.clone(), io.clone())),
                _ => None,
            },
        }
    }
}

/// The text of a caught panic payload.
fn panic_payload(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_string()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "non-string panic payload".to_string()
    }
}

pub(crate) struct Shared {
    pub(crate) operations: crate::operations::Operations,
    pub(crate) drivers_hub: crate::drivers::DriverHub,
    pub(crate) inner: Mutex<Inner>,
    pub(crate) catalog: CatalogCache,
    pub(crate) library: Library,
    pub(crate) scripts: Scripts,
    pub(crate) jobs: Jobs,
    pub(crate) db: DbQueue,
    /// Weak, so the engine's own sender alone keeps the runtime alive.
    commands: WeakUnboundedSender<Command>,
    repaint: Repaint,
    per_tab: AtomicBool,
    connect_timeout_s: AtomicU64,
    /// How long a cancelled query may keep its session before the connection is given up.
    cancel_grace_ms: AtomicU64,
    /// Failed SQL is recorded in failure lines (the app's privacy setting).
    include_sql: AtomicBool,
    /// Statements sent with the values of their parameters, and as they were written.
    hidden_values: Mutex<Vec<(String, String)>>,
    /// Rows a `fetch_all` may keep before it truncates the result.
    row_cap: AtomicUsize,
    result_byte_cap: AtomicUsize,
    /// A transaction command (commit, rollback, savepoint) failed since the app last asked.
    pub(crate) tx_failure: AtomicBool,
    result_budget: Arc<crate::result_memory::ResultBudget>,
    spill_lock: tokio::sync::Mutex<()>,
    /// Per-connection overrides of the settings above.
    conn_settings: Mutex<HashMap<String, ConnectionSettings>>,
    /// Display formats for text exports; `None` writes the raw values.
    pub(crate) export_formats: Mutex<Option<sqlr_core::DataFormats>>,
    pub(crate) ssh: SshContext,
    pub(crate) secret_store: Mutex<Option<SharedSecretStore>>,
    pub(crate) profiles: Mutex<ProfilesState>,
    /// Key-value state per connection: scans, values and consoles.
    pub(crate) kv: crate::kv::KvStates,
    /// Document results (`crate::docs`).
    pub(crate) docs: crate::docs::DocStates,
}

impl Shared {
    /// See [`Engine::without_values`]. A sort or a filter wraps the statement it was sent as.
    fn without_values(&self, sql: &str) -> String {
        let hidden = self.hidden_values.lock();
        match hidden.iter().rev().find(|(sent, _)| sql.contains(sent)) {
            Some((sent, written)) => sql.replace(sent, written),
            None => sql.to_string(),
        }
    }

    pub(crate) fn diagnostics_include_sql(&self) -> bool {
        self.include_sql.load(Ordering::Relaxed)
    }

    pub(crate) fn repaint(&self) {
        (self.repaint)();
    }

    /// Converts a panic caught in a command task into a failed query/job, failed operations
    /// and one `engine_panic` incident. Other commands keep running.
    fn report_command_panic(
        self: &Arc<Self>,
        run: u64,
        context: &CommandContext,
        payload: &(dyn std::any::Any + Send),
    ) {
        let panic = panic_payload(payload);
        let message = format!("internal panic: {panic}");
        if let Some(q) = context.query_id {
            let q = QueryId(q);
            let running = self
                .result(q)
                .is_some_and(|result| result.read().status == QueryStatus::Running);
            if context.op == "document" {
                self.settle_docs(
                    q,
                    QueryStatus::Failed(DriverError::new(ErrorKind::Other, message.clone())),
                    Vec::new(),
                );
            } else if running {
                self.finish(
                    q,
                    QueryStatus::Failed(DriverError::new(ErrorKind::Other, message.clone())),
                );
            }
        }
        if let Some(job) = context.job_id {
            self.jobs.finish(
                JobId(job),
                JobOutcome::Failed(DriverError::new(ErrorKind::Other, message.clone())),
            );
        }
        let jobs = self.jobs.fail_run(run, &message);
        let operations = self.operations.fail_run(run, &message);
        if let Some((key, io)) = &context.connect {
            let mut inner = self.inner.lock();
            if let Some(session) = inner.session(key, io) {
                session.status =
                    SessionStatus::Failed(DriverError::new(ErrorKind::Other, message.clone()));
            }
            io.finish_connect();
        }
        self.repaint();
        tracing::error!(
            target: "sqlr_engine::panic",
            incident = "engine_panic",
            op = context.op,
            conn = context.conn.as_deref(),
            driver = context.driver.as_deref(),
            query_id = context.query_id,
            operation_id = operations.first().map(|operation| operation.id.0),
            job = ?context.job_kind,
            failed_jobs = jobs.len(),
            failed_operations = operations.len(),
            "engine command task panicked: {message}"
        );
    }

    /// The I/O handle of the connection's explorer session, if it is connecting or
    /// connected.
    pub(crate) fn live_io(&self, conn_id: &str) -> Option<Arc<SessionIo>> {
        let inner = self.inner.lock();
        inner
            .sessions
            .get(&SessionKey::meta(conn_id))
            .filter(|s| s.is_live())
            .map(|s| s.io.clone())
    }

    /// The I/O handle of the connection's explorer session, reopening it when it failed
    /// (a lost connection the idle ping noticed reconnects on the next job). A refused
    /// login is not tried again: these jobs also run on their own (an administration tab
    /// refreshing itself), and a server locks an account that keeps failing.
    pub(crate) fn live_io_or_reopen(&self, conn_id: &str) -> Option<Arc<SessionIo>> {
        let mut inner = self.inner.lock();
        let key = SessionKey::meta(conn_id);
        let refused = inner.sessions.get(&key).is_some_and(|s| {
            s.connect_failed
                && matches!(&s.status, SessionStatus::Failed(e) if e.kind == ErrorKind::Auth)
        });
        if refused {
            return None;
        }
        self.live_or_reopen(&mut inner, &key)
    }

    /// Whether the session `key` failed to connect, rather than losing a connection it had.
    pub(crate) fn connect_failed(&self, key: &SessionKey) -> bool {
        let inner = self.inner.lock();
        inner.sessions.get(key).is_some_and(|s| s.connect_failed)
    }

    /// The name the user gave the connection, for messages; its id when it is not connected.
    pub(crate) fn conn_name(&self, conn_id: &str) -> String {
        let inner = self.inner.lock();
        inner
            .conns
            .get(conn_id)
            .map_or_else(|| conn_id.to_string(), |c| c.cfg.name.clone())
    }

    /// Why the session `key` has no connection (see [`Inner::absence`]).
    pub(crate) fn absence(&self, key: &SessionKey) -> DriverError {
        self.inner.lock().absence(key)
    }

    /// The session a result runs on.
    pub(crate) fn result_key(&self, q: QueryId) -> Option<SessionKey> {
        let inner = self.inner.lock();
        inner.results.get(&q).map(|e| e.key.clone())
    }

    pub(crate) fn result(&self, q: QueryId) -> Option<Arc<RwLock<QueryResult>>> {
        let inner = self.inner.lock();
        inner.results.get(&q).map(|e| e.result.clone())
    }

    pub(crate) fn send(&self, cmd: Command) {
        if let Some(tx) = self.commands.upgrade() {
            // Fails only once the runtime is gone, when there is nothing left to do.
            let _ = tx.send(cmd);
        }
    }

    /// Opens (or reopens) the session `key` from what `connect` kept, replacing (and
    /// retiring) the session it had. `None` when the connection is not connected.
    fn open_session(&self, inner: &mut Inner, key: &SessionKey) -> Option<Arc<SessionIo>> {
        let tx = inner.initial_tx(key)?;
        let entry = inner.conns.get(&key.conn)?;
        let io = SessionIo::new();
        let cmd = Command::Connect {
            key: key.clone(),
            driver: entry.driver.clone(),
            cfg: entry.cfg.clone(),
            secrets: entry.secrets.clone(),
            io: io.clone(),
            read_only: tx.read_only,
            tunnel: entry.tunnel.clone(),
        };
        let mut session = Session::new(SessionStatus::Connecting, io.clone(), tx);
        if key.slot != crate::session::Slot::Meta {
            // A statement may have left something on it, such as a temporary table.
            session.databases = sqlr_core::OtherDatabases::keeping(usize::MAX);
        }
        if let Some(old) = inner.sessions.insert(key.clone(), session) {
            self.retire(old);
        }
        self.send(cmd);
        Some(io)
    }

    /// The I/O of the session `key` when it is live; a tab session that does not exist yet,
    /// or any session that failed, is (re)opened.
    pub(crate) fn live_or_reopen(
        &self,
        inner: &mut Inner,
        key: &SessionKey,
    ) -> Option<Arc<SessionIo>> {
        let live = inner
            .sessions
            .get(key)
            .filter(|s| s.is_live())
            .map(|s| s.io.clone());
        let reopen = match inner.sessions.get(key) {
            None => key.slot != Slot::Meta,
            Some(s) => matches!(s.status, SessionStatus::Failed(_)),
        };
        match live {
            Some(io) => Some(io),
            None if reopen => self.open_session(inner, key),
            None => None,
        }
    }

    /// A new query id and the session `key`'s I/O (see `live_or_reopen`), for a document
    /// run (`crate::docs`).
    pub(crate) fn start_doc_query(&self, key: &SessionKey) -> (QueryId, Option<Arc<SessionIo>>) {
        let mut inner = self.inner.lock();
        inner.next_query += 1;
        let q = QueryId(inner.next_query);
        let io = self.live_or_reopen(&mut inner, key);
        (q, io)
    }

    /// Makes `stream` the rows result `q` of a document run on the session (its tabular
    /// results, such as `distinct` or ES|QL, are ordinary rows results: `Engine::result(q)`,
    /// fetched and closed like any other), then fetches its first page.
    #[expect(
        clippy::too_many_arguments,
        reason = "the engine, query id, session, I/O, text, page size, stream and slot are independent borrows of different owners; grouping them would need a struct built at the single call site"
    )]
    pub(crate) async fn adopt_rows(
        self: &Arc<Self>,
        q: QueryId,
        key: &SessionKey,
        io: &Arc<SessionIo>,
        text: String,
        page_size: usize,
        stream: Box<dyn sqlr_core::RowStream>,
        slot: &mut StreamSlot,
    ) {
        let result = QueryResult {
            memory: crate::result_memory::Reservation::new(self.result_budget.clone()),
            spill: Arc::new(crate::result_spill::SpillStore::default()),
            sql: text,
            database: None,
            status: QueryStatus::Running,
            rows: RowBuffer::new(stream.columns()),
            affected: None,
            elapsed: Duration::ZERO,
            page_size: page_size.max(1),
            cut_short: false,
            capped: false,
            undone: false,
            next: None,
            nth: 0,
            messages: Vec::new(),
        };
        // The time of the whole run, the request included.
        let (started, started_at_ms) = self
            .doc_started(q)
            .unwrap_or_else(|| (Instant::now(), now_ms()));
        {
            let mut inner = self.inner.lock();
            inner.results.insert(
                q,
                ResultEntry {
                    result: Arc::new(RwLock::new(result)),
                    key: key.clone(),
                    io: Some(io.clone()),
                    started,
                    started_at_ms,
                    cancel_requested: false,
                    superseded_by: None,
                    recorded: false,
                    settled: Arc::new(Notify::new()),
                    outside_tx: false,
                    saw_writes: false,
                    retried: false,
                    rebounded: false,
                    ran_on: None,
                },
            );
        }
        *slot = Some((q, stream));
        self.fetch_pages(q, slot, key, io, false, Vec::new()).await;
    }

    /// Interrupts and closes whatever a replaced or closed session still runs.
    pub(crate) fn retire(&self, old: Session) {
        old.io.connect_cancel.notify_one();
        if old.active.is_some()
            && let Some(handle) = old.cancel
        {
            self.send(Command::Cancel(handle));
        }
        self.send(Command::CloseStream {
            io: old.io,
            only: None,
        });
    }

    /// The secrets the connection's last `connect` resolved, when `cfg` and the given
    /// secrets are still the ones it kept.
    pub(crate) fn cached_secrets(
        &self,
        cfg: &ConnectionConfig,
        given: &Secrets,
    ) -> Option<Secrets> {
        let inner = self.inner.lock();
        let entry = inner.conns.get(&cfg.id)?;
        (entry.cfg == *cfg && entry.secrets == *given)
            .then(|| entry.resolved.clone())
            .flatten()
    }

    /// Keeps `resolved` for the connection's next sessions, if it still has `cfg`/`given`.
    pub(crate) fn cache_secrets(
        &self,
        cfg: &ConnectionConfig,
        given: &Secrets,
        resolved: &Secrets,
    ) {
        let mut inner = self.inner.lock();
        if let Some(entry) = inner.conns.get_mut(&cfg.id)
            && entry.cfg == *cfg
            && entry.secrets == *given
        {
            entry.resolved = Some(resolved.clone());
        }
    }

    fn connect_timeout(&self, conn: &str) -> Duration {
        let own = self
            .conn_settings
            .lock()
            .get(conn)
            .and_then(|s| s.connect_timeout_s);
        Duration::from_secs(
            own.map_or_else(|| self.connect_timeout_s.load(Ordering::Relaxed), u64::from),
        )
    }

    fn session_per_tab_for(&self, conn: &str) -> bool {
        let own = self
            .conn_settings
            .lock()
            .get(conn)
            .and_then(|s| s.session_per_tab);
        own.unwrap_or_else(|| self.per_tab.load(Ordering::Relaxed))
    }

    fn row_cap_for(&self, conn: &str) -> usize {
        match self.conn_settings.lock().get(conn).and_then(|s| s.row_cap) {
            Some(0) => usize::MAX,
            Some(cap) => cap,
            None => self.row_cap.load(Ordering::Relaxed),
        }
    }

    /// Creates the query's result and starts it on the session (`Failed` at once when
    /// there is no live session to run it on). A tab session opens on its first query, and
    /// a failed session reconnects. Executes on one session start in issue order. Returns
    /// the query and its signal for when the status first leaves `Running`.
    pub(crate) fn start_query(
        self: &Arc<Self>,
        key: &SessionKey,
        database: Option<String>,
        sql: String,
        page_size: usize,
        outside_tx: bool,
    ) -> (QueryId, Arc<Notify>) {
        let settled = Arc::new(Notify::new());
        let (q, connected) = {
            let mut inner = self.inner.lock();
            inner.next_query += 1;
            let q = QueryId(inner.next_query);
            let io = self.live_or_reopen(&mut inner, key);
            let status = match io {
                Some(_) => QueryStatus::Running,
                None => QueryStatus::Failed(not_connected()),
            };
            let result = QueryResult {
                memory: crate::result_memory::Reservation::new(self.result_budget.clone()),
                spill: Arc::new(crate::result_spill::SpillStore::default()),
                sql,
                database: database.clone(),
                status,
                rows: RowBuffer::default(),
                affected: None,
                elapsed: Duration::ZERO,
                page_size: page_size.max(1),
                cut_short: false,
                capped: false,
                undone: false,
                next: None,
                nth: 0,
                messages: Vec::new(),
            };
            let connected = io.is_some();
            if let Some(io) = &io {
                // Review Focus 1: an in-flight fetch of an earlier query (even `fetch_all`)
                // gives the stream up at its next chunk boundary.
                for entry in inner.results.values_mut() {
                    if entry.io.as_ref().is_some_and(|i| Arc::ptr_eq(i, io)) {
                        entry.superseded_by = Some(q);
                    }
                }
                self.send(Command::Execute {
                    q,
                    ticket: io.issue_ticket(),
                    database,
                    io: io.clone(),
                    resumed: false,
                });
            }
            inner.results.insert(
                q,
                ResultEntry {
                    result: Arc::new(RwLock::new(result)),
                    key: key.clone(),
                    io,
                    started: Instant::now(),
                    started_at_ms: now_ms(),
                    cancel_requested: false,
                    superseded_by: None,
                    recorded: false,
                    settled: settled.clone(),
                    outside_tx,
                    saw_writes: false,
                    retried: false,
                    rebounded: false,
                    ran_on: None,
                },
            );
            (q, connected)
        };
        if !connected {
            // Already `Failed`; this records it in the history.
            self.finish(q, QueryStatus::Failed(not_connected()));
        }
        self.repaint();
        (q, settled)
    }

    /// Interrupts a running query; a no-op if it is not running. A query still waiting for
    /// its turn ends Cancelled at once; one the server does not stop within the cancel grace
    /// gives its connection up.
    pub(crate) fn cancel_query(self: &Arc<Self>, q: QueryId) {
        let queued = {
            let mut guard = self.inner.lock();
            let inner = &mut *guard;
            let Some(entry) = inner.results.get_mut(&q) else {
                return;
            };
            if entry.result.read_recursive().status != QueryStatus::Running {
                return;
            }
            // A task that has not started the query yet sees this flag and skips it.
            entry.cancel_requested = true;
            let key = entry.key.clone();
            // The first page of a later result of the statement is read while this one waits.
            let mut next = entry.result.read_recursive().next;
            while let Some(entry) = next.and_then(|id| inner.results.get_mut(&id)) {
                let r = entry.result.read_recursive();
                entry.cancel_requested |= r.status == QueryStatus::Running;
                next = r.next;
            }
            match inner.sessions.get(&key).filter(|s| s.active == Some(q)) {
                Some(session) => {
                    if let Some(handle) = session.cancel.clone() {
                        self.send(Command::Cancel(handle));
                        self.send(Command::WatchCancel {
                            key,
                            io: session.io.clone(),
                            q,
                        });
                    }
                    false
                }
                None => true,
            }
        };
        self.operations.cancelling_query(q);
        if queued {
            // Behind a statement that may never end: waiting for its turn would keep the
            // result Running until then.
            self.finish(q, QueryStatus::Cancelled);
        }
    }

    /// Forgets the result and the ones that follow it, interrupting it if running and
    /// closing its stream.
    pub(crate) fn close_query(&self, q: QueryId) {
        let next = {
            let mut inner = self.inner.lock();
            let Some(entry) = inner.results.remove(&q) else {
                return;
            };
            if let Some(session) = inner.sessions.get(&entry.key)
                && session.active == Some(q)
                && let Some(handle) = &session.cancel
            {
                self.send(Command::Cancel(handle.clone()));
                self.send(Command::WatchCancel {
                    key: entry.key.clone(),
                    io: session.io.clone(),
                    q,
                });
            }
            if !entry.recorded {
                // Its status will never leave `Running` now: wake whoever waits for it.
                entry.settled.notify_one();
            }
            if let Some(io) = entry.io {
                self.send(Command::CloseStream { io, only: Some(q) });
            }
            entry.result.read_recursive().next
        };
        // The other results of the statement go with it.
        if let Some(next) = next {
            self.close_query(next);
        }
        self.repaint();
    }

    /// Whether fetching `q` must stop: cancelled or closed (`Stopped`), or a later query
    /// that is still going to take the stream (`CutShort`). A later query that was
    /// cancelled or closed before it started must not cut the earlier result short.
    fn stop(&self, q: QueryId) -> Option<PageEnd> {
        let mut inner = self.inner.lock();
        if let Some(superseder) = inner.results.get(&q).and_then(|e| e.superseded_by) {
            // A later query that was cancelled, closed, or settled without reaching the
            // connection (a refused statement) is not coming: the next one still queued is.
            let still_coming = inner.results.get(&superseder).is_some_and(|e| {
                !e.cancel_requested && e.result.read().status == QueryStatus::Running
            });
            if !still_coming {
                let io = inner.results.get(&q).and_then(|entry| entry.io.as_ref());
                let next = inner
                    .results
                    .iter()
                    .filter(|(id, entry)| {
                        **id > q
                            && !entry.cancel_requested
                            && entry
                                .io
                                .as_ref()
                                .zip(io)
                                .is_some_and(|(a, b)| Arc::ptr_eq(a, b))
                            && entry.result.read().status == QueryStatus::Running
                    })
                    .map(|(id, _)| *id)
                    .min();
                if let Some(entry) = inner.results.get_mut(&q) {
                    entry.superseded_by = next;
                }
            }
        }
        match inner.results.get_mut(&q) {
            None => Some(PageEnd::Stopped),
            Some(e) if e.cancel_requested => Some(PageEnd::Stopped),
            Some(e) if e.superseded_by.is_some() => Some(PageEnd::CutShort),
            Some(_) => None,
        }
    }

    async fn handle(self: Arc<Self>, cmd: Command) {
        use crate::operations::Target;
        use crate::{OperationKind as K, OperationState as S};
        let description = match &cmd {
            Command::Execute { q, .. } | Command::Fetch { q, .. } => self.result(*q).map(|r| {
                let r = r.read();
                let kind = if matches!(cmd, Command::Fetch { .. }) {
                    K::Fetch
                } else {
                    K::Query
                };
                (
                    kind,
                    r.sql.chars().take(80).collect(),
                    self.result_key(*q).map(|k| k.conn),
                    Target::Query(*q),
                )
            }),
            Command::RunScript(run) => Some((
                K::Script,
                "Run script".into(),
                Some(run.key.conn.clone()),
                Target::Script(run.id),
            )),
            _ => None,
        };
        // An Execute the engine moved to another connection continues the operation of
        // the attempt that was interrupted, instead of adding a second entry.
        let resumed = matches!(cmd, Command::Execute { resumed: true, .. });
        let tracked = description.map(|(kind, label, conn, target)| {
            let existing = if resumed {
                match &target {
                    Target::Query(q) => self.operations.resume_query(*q),
                    _ => None,
                }
            } else {
                None
            };
            let id = existing
                .unwrap_or_else(|| self.operations.start(kind, label, conn, target.clone()));
            (id, target)
        });
        let shared = self.clone();
        self.handle_command(cmd).await;
        if let Some((id, target)) = tracked {
            let state = match target {
                Target::Query(q) => {
                    let status = shared.result(q).map(|r| r.read().status.clone());
                    match status {
                        // The command handed the query to another connection: the
                        // operation stays Running until that attempt settles it.
                        Some(QueryStatus::Running) => None,
                        Some(QueryStatus::Cancelled) | None => Some(S::Cancelled),
                        Some(QueryStatus::Failed(e)) => Some(S::Failed(e.to_string())),
                        Some(QueryStatus::Ready { .. }) => Some(S::Done { ok: true }),
                    }
                }
                Target::Script(id) => Some(shared.scripts.state(id).map_or(S::Cancelled, |s| {
                    let s = s.read();
                    if s.cancelled {
                        S::Cancelled
                    } else if s.output.iter().any(|o| o.error.is_some()) {
                        S::Done { ok: false }
                    } else {
                        S::Done { ok: true }
                    }
                })),
                _ => Some(S::Done { ok: true }),
            };
            if let Some(state) = state {
                shared.operations.finish(id, state);
            }
            shared.repaint();
        }
    }

    async fn handle_command(self: Arc<Self>, cmd: Command) {
        match cmd {
            Command::Connect {
                key,
                driver,
                cfg,
                secrets,
                io,
                read_only,
                tunnel,
            } => {
                self.connect(key, driver, cfg, secrets, io, read_only, tunnel)
                    .await
            }
            Command::Browse {
                conn_id,
                path,
                io,
                soft,
            } => self.browse(conn_id, path, io, soft).await,
            Command::Spawn(task)
            | Command::JobTask { task, .. }
            | Command::DocTask { task, .. } => task.await,
            Command::Execute {
                q,
                ticket,
                database,
                io,
                resumed: _,
            } => self.execute(q, ticket, database, io).await,
            Command::Fetch { q, all } => self.fetch(q, all).await,
            Command::Cancel(handle) => {
                // A failed cancel leaves the query running; there is no one to report it to.
                let _ = handle.cancel().await;
            }
            Command::WatchCancel { key, io, q } => self.watch_cancel(key, io, q).await,
            Command::CloseStream { io, only } => self.close_stream(io, only).await,
            Command::LoadCatalog {
                conn_id,
                database,
                need,
                io,
                token,
            } => {
                self.run_catalog_load(conn_id, database, need, io, token)
                    .await
            }
            Command::RunScript(run) => self.run_script(run).await,
            Command::Tx {
                key,
                io,
                ticket,
                op,
            } => self.run_tx_op(key, io, ticket, op).await,
            Command::Apply {
                job,
                key,
                io,
                ticket,
                changeset,
            } => self.run_apply(job, key, io, ticket, changeset).await,
            Command::Describe { key, io, table } => self.run_describe(key, io, table).await,
            Command::Transfer(run) => self.run_transfer(run).await,
            Command::Tool {
                job,
                conn,
                database,
                path,
                work,
            } => {
                self.run_database_tool(job, conn, database, path, work)
                    .await;
            }
            Command::ProbeArchive { job, path } => {
                let outcome = match crate::tools::probe_archive(path).await {
                    Ok(info) => JobOutcome::ArchiveProbed(info),
                    Err(e) => JobOutcome::Failed(DriverError::new(
                        ErrorKind::Other,
                        format!("Could not read the backup: {e}"),
                    )),
                };
                self.jobs.finish(job.id, outcome);
                self.repaint();
            }
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the spawned connect task owns the engine, key, driver, configuration, secrets, I/O, read-only flag and tunnel slot it was started with; a parameter struct would only be built to be unpacked on the first line"
    )]
    async fn connect(
        self: Arc<Self>,
        key: SessionKey,
        driver: Arc<dyn Driver>,
        cfg: ConnectionConfig,
        secrets: Secrets,
        io: Arc<SessionIo>,
        read_only: bool,
        tunnel_slot: Arc<TunnelSlot>,
    ) {
        let started = Instant::now();
        let cancel = io.connect_cancel.clone();
        let operation = self.operations.start(
            crate::OperationKind::Connect,
            "Connect".into(),
            Some(cfg.id.clone()),
            crate::operations::Target::Connect(cancel.clone()),
        );
        let limit = self.connect_timeout(&cfg.id);
        let attempt = async {
            // The driver may have been removed or installed again since the connection was
            // opened: its old version must not start a process beside the new one.
            let driver = self.drivers_hub.current(&cfg.driver).ok_or_else(|| {
                let name = &driver.manifest().name;
                DriverError::new(
                    ErrorKind::Connection,
                    format!("the {name} driver is not installed"),
                )
            })?;
            let secrets = self.connect_secrets(&cfg, driver.manifest(), secrets).await;
            let (cfg, tunnel) = self
                .tunnel_for(&cfg, &secrets, driver.manifest(), &tunnel_slot)
                .await?;
            let explain = |e| match &tunnel {
                Some(tunnel) => tunnel.explain(e),
                None => e,
            };
            let conn = driver.connect(&cfg, &secrets).await.map_err(explain)?;
            let info = conn.ping().await.map_err(explain)?;
            if read_only {
                apply_read_only(&conn, true).await?;
            }
            Ok((conn, info, tunnel))
        };
        let outcome: Result<_, DriverError> = match tokio::select! { biased; _=cancel.notified()=>Ok(Err(DriverError::new(ErrorKind::Cancelled,"Cancelled"))), result=tokio::time::timeout(limit,attempt)=>result }
        {
            Ok(outcome) => outcome,
            Err(_) => Err(DriverError::new(
                ErrorKind::Timeout,
                format!("Connecting timed out after {} s", limit.as_secs()),
            )),
        }
        .map_err(|e| crate::connect_error::explain(&cfg, e));
        let op_state = match &outcome {
            Ok(_) => crate::OperationState::Done { ok: true },
            Err(e) if e.kind == ErrorKind::Cancelled => crate::OperationState::Cancelled,
            Err(e) => crate::OperationState::Failed(e.to_string()),
        };
        let failure = match &outcome {
            Ok(_) => None,
            Err(e) => Some((e.kind, e.message.clone())),
        };
        let database = cfg.values.get("database").cloned();
        let address = cfg
            .values
            .get("host")
            .map(|host| match cfg.values.get("port") {
                Some(port) => format!("{host}:{port}"),
                None => host.clone(),
            });
        let mut connected = false;
        {
            let mut inner = self.inner.lock();
            // A disconnect or a newer connect may have replaced this attempt meanwhile.
            let mut report = None;
            if let Some(session) = inner.session(&key, &io)
                && session.status == SessionStatus::Connecting
            {
                match outcome {
                    Ok((conn, info, tunnel)) => {
                        session.cancel = Some(conn.cancel_handle());
                        session.conn = Some(conn);
                        session.status = SessionStatus::Connected(info);
                        report = Some(ConnectReport {
                            ms: started.elapsed().as_millis() as u64,
                            host_key: tunnel.as_ref().map(|t| t.host_key.clone()),
                            tunnel_port: tunnel.as_ref().map(|t| t.port),
                        });
                        session.tunnel = tunnel;
                        connected = true;
                    }
                    Err(e) => {
                        session.status = SessionStatus::Failed(e);
                        session.connect_failed = true;
                    }
                }
            }
            if let Some(report) = report.filter(|_| key.slot == Slot::Meta) {
                inner.reports.insert(key.conn.clone(), report);
            }
        }
        if let Some((ErrorKind::Connection | ErrorKind::Timeout, _)) = &failure {
            self.check_other_sessions(&key.conn);
        }
        if connected && key.slot != Slot::Meta {
            self.revive_explorer(&key.conn);
        }
        if connected && key.slot == Slot::Meta {
            self.touch_recent(&key.conn);
            // Register the refresh before releasing the session's waiting loads. Otherwise a
            // schema loaded between the two can already be `Ready` when this runs, and the
            // refresh fetches it a second time.
            self.refresh_catalog(&key.conn, &io);
        }
        let elapsed_ms = started.elapsed().as_millis() as u64;
        match failure {
            Some((kind, message)) => {
                crate::log::log_at!(
                    crate::log::failure_level(kind),
                    target: "sqlr_engine::operation",
                    op = "connect",
                    conn = cfg.id,
                    driver = cfg.driver,
                    database = database.as_deref(),
                    address = address.as_deref(),
                    elapsed_ms,
                    error_kind = crate::log::kind_name(kind),
                    error = message,
                    "connect failed"
                );
            }
            None => tracing::info!(
                target: "sqlr_engine::operation",
                op = "connect",
                conn = cfg.id,
                driver = cfg.driver,
                database = database.as_deref(),
                address = address.as_deref(),
                elapsed_ms,
                "connected"
            ),
        }
        io.finish_connect();
        self.operations.finish(operation, op_state);
        self.repaint();
    }

    /// The session's connection once its connect attempt finished, if it is `Connected`.
    pub(crate) async fn connected(
        &self,
        key: &SessionKey,
        io: &Arc<SessionIo>,
    ) -> Result<Arc<dyn Connection>, DriverError> {
        io.connect_finished().await;
        let mut inner = self.inner.lock();
        let conn = inner
            .session(key, io)
            .filter(|s| s.is_connected())
            .and_then(|s| s.conn.clone());
        conn.ok_or_else(|| inner.absence(key))
    }

    /// Whether the session no longer uses `io`, because an earlier statement found its
    /// connection lost. A connection that could not be opened is not tried again.
    pub(crate) fn io_retired(&self, key: &SessionKey, io: &Arc<SessionIo>) -> bool {
        match self.inner.lock().sessions.get(key) {
            Some(s) if s.is_live() => !Arc::ptr_eq(&s.io, io),
            Some(s) => matches!(s.status, SessionStatus::Failed(_)) && !s.connect_failed,
            None => false,
        }
    }

    /// The connection of the connection's explorer session, which reconnects first when it
    /// lost the one it had.
    pub(crate) async fn meta_connected(
        &self,
        conn_id: &str,
    ) -> Result<Arc<dyn Connection>, DriverError> {
        let key = SessionKey::meta(conn_id);
        let io = self
            .live_io_or_reopen(conn_id)
            .ok_or_else(|| self.absence(&key))?;
        self.connected(&key, &io).await
    }

    /// Reads the children of `path`, as an operation that can be cancelled.
    async fn read_nodes(
        self: &Arc<Self>,
        key: &SessionKey,
        path: &NodePath,
        io: &Arc<SessionIo>,
        conn: &dyn Connection,
    ) -> LoadState<Vec<Node>> {
        let cancel = Arc::new(Notify::new());
        let operation = self.operations.start(
            crate::OperationKind::Browse,
            match path.segments().last() {
                Some(name) => format!("Read {name}"),
                None => "Read objects".into(),
            },
            Some(key.conn.clone()),
            crate::operations::Target::Read(cancel.clone()),
        );
        let read = tokio::select! {
            biased;
            _ = cancel.notified() => Err(DriverError::new(ErrorKind::Cancelled, "Cancelled")),
            read = conn.browse(path) => read.inspect_err(|e| {
                self.on_error(key, io, e);
            }),
        };
        let (state, outcome) = match read {
            Ok(nodes) => (
                LoadState::Ready(nodes),
                crate::OperationState::Done { ok: true },
            ),
            Err(e) if e.kind == ErrorKind::Cancelled => {
                (LoadState::Failed(e), crate::OperationState::Cancelled)
            }
            Err(e) => {
                let outcome = crate::OperationState::Failed(e.to_string());
                (LoadState::Failed(e), outcome)
            }
        };
        self.operations.finish(operation, outcome);
        state
    }

    async fn browse(
        self: Arc<Self>,
        conn_id: String,
        path: NodePath,
        io: Arc<SessionIo>,
        soft: bool,
    ) {
        let key = SessionKey::meta(&conn_id);
        // Until then there is only the connect, an operation of its own.
        let state = match self.connected(&key, &io).await {
            Err(e) => LoadState::Failed(e),
            Ok(conn) => self.read_nodes(&key, &path, &io, &*conn).await,
        };

        {
            let mut inner = self.inner.lock();
            if inner.session(&key, &io).is_none() {
                return;
            }
            // Disconnect and refresh drop entries; only the load still awaited is filled in.
            if let Some(entry) = inner
                .explorer
                .get_mut(&conn_id)
                .and_then(|cache| cache.get_mut(&path))
            {
                match (&*entry, &state) {
                    (LoadState::Loading, _) => *entry = state,
                    // A soft refresh replaces what is shown only by a successful load.
                    (LoadState::Ready(_), LoadState::Ready(_)) if soft => *entry = state,
                    _ => {}
                }
            }
        }
        self.repaint();
    }

    async fn execute(
        self: Arc<Self>,
        q: QueryId,
        ticket: u64,
        database: Option<String>,
        io: Arc<SessionIo>,
    ) {
        let turn = tokio::select! {
            biased;
            how = io.abandoned() => {
                self.after_abandon(q, how, database);
                // Later tickets of the session still wait for this one.
                let _turn = io.wait_turn(ticket).await;
                return;
            }
            turn = async {
                io.connect_finished().await;
                io.wait_turn(ticket).await
            } => turn,
        };
        let slot = tokio::select! {
            biased;
            how = io.abandoned() => {
                drop(turn);
                self.after_abandon(q, how, database);
                return;
            }
            slot = io.stream.lock() => slot,
        };
        // The next execute may now queue on the stream lock, behind this one.
        drop(turn);
        // A statement the server never answers (a dropped network) is dropped here once its
        // connection is given up, which releases the session's stream.
        tokio::select! {
            biased;
            how = io.abandoned() => self.after_abandon(q, how, database),
            () = self.clone().execute_locked(q, database.clone(), &io, slot) => {}
        }
    }

    /// Runs `q` holding the session's stream lock (`slot`).
    async fn execute_locked(
        self: Arc<Self>,
        q: QueryId,
        database: Option<String>,
        io: &Arc<SessionIo>,
        mut slot: tokio::sync::MutexGuard<'_, StreamSlot>,
    ) {
        let io = io.clone();
        let (key, sql, cancelled) = {
            let inner = self.inner.lock();
            let Some(entry) = inner.results.get(&q) else {
                return;
            };
            (
                entry.key.clone(),
                entry.result.read().sql.clone(),
                entry.cancel_requested,
            )
        };
        if cancelled {
            // The query was stopped before it got its turn: leave the previous result's
            // stream alone, it is still the one the session shows.
            self.finish(q, QueryStatus::Cancelled);
            return;
        }
        // An earlier statement on the session may have lost the connection and made the
        // engine replace it; this command still carries the retired I/O. Move the queued
        // statement to the session's current connection instead of failing "not
        // connected": it keeps its place in the issue order. A statement queued inside a
        // transaction the lost connection took with it is not moved: on a new connection it
        // would run outside that transaction (and commit on its own in Auto mode).
        if io.lost_transaction() {
            self.finish(q, QueryStatus::Failed(lost_with_transaction()));
            return;
        }
        let rebound = {
            let mut inner = self.inner.lock();
            let stale = match inner.sessions.get(&key) {
                Some(s) if s.is_connected() && Arc::ptr_eq(&s.io, &io) => false,
                Some(s) if s.is_live() => true,
                // A connect that failed is reported, not tried again: the server would only
                // refuse the same login twice (and lock the account).
                Some(s) => matches!(s.status, SessionStatus::Failed(_)) && !s.connect_failed,
                None => false,
            };
            if !stale {
                None
            } else {
                let first = match inner.results.get_mut(&q) {
                    Some(entry) if !entry.rebounded => {
                        entry.rebounded = true;
                        true
                    }
                    _ => false,
                };
                if first {
                    let io = self.live_or_reopen(&mut inner, &key);
                    if let (Some(io), Some(entry)) = (&io, inner.results.get_mut(&q)) {
                        entry.io = Some(io.clone());
                    }
                    io
                } else {
                    None
                }
            }
        };
        if let Some(io) = rebound {
            self.send(Command::Execute {
                q,
                ticket: io.issue_ticket(),
                database,
                io,
                resumed: true,
            });
            return;
        }
        let conn = match self
            .query_connection(&key, &io, q, database.as_deref())
            .await
        {
            Ok(conn) => conn,
            Err(status) => {
                if let Some(result) = self.result(q) {
                    drop_rerun_note(&mut result.write().messages);
                }
                self.finish(q, status);
                return;
            }
        };
        let active = {
            let mut inner = self.inner.lock();
            let inner = &mut *inner;
            let Some(entry) = inner.results.get(&q) else {
                return;
            };
            let session = inner
                .sessions
                .get_mut(&key)
                .filter(|s| Arc::ptr_eq(&s.io, &io) && s.is_connected());
            if entry.cancel_requested {
                Err(QueryStatus::Cancelled)
            } else if let Some(session) = session {
                // The connection that runs the query is the one to cancel; for the
                // session's own database that is `session.conn`, otherwise a sibling.
                session.cancel = Some(conn.cancel_handle());
                session.active = Some(q);
                Ok(())
            } else {
                Err(QueryStatus::Failed(inner.absence(&key)))
            }
        };
        if let Err(status) = active {
            self.finish(q, status);
            return;
        }
        let retry = self
            .run_statement(q, &key, &io, &conn, &sql, &mut slot)
            .await;
        self.clear_active(&key, &io, q);
        if retry {
            // Dispatch the rerun before releasing the old stream: a statement queued
            // behind this one must not get to the new connection first.
            self.rerun_on_new_connection(q, &key, database, RERUN_NOTE);
            drop(slot);
        }
    }

    /// Ends `q` after its session's connection was given up before (or while) it ran: a
    /// cancelled query ends Cancelled; one still waiting for its turn runs on a new
    /// connection when no transaction was open, else fails with the connection error.
    fn after_abandon(self: &Arc<Self>, q: QueryId, how: Abandoned, database: Option<String>) {
        let state = {
            let inner = self.inner.lock();
            inner.results.get(&q).map(|e| {
                (
                    e.key.clone(),
                    e.cancel_requested,
                    e.result.read().status == QueryStatus::Running,
                )
            })
        };
        match state {
            Some((_, true, _)) => self.finish(q, QueryStatus::Cancelled),
            Some((key, false, true)) if how.rerun && self.may_retry(q) => {
                self.rerun_on_new_connection(q, &key, database, QUEUED_RERUN_NOTE);
            }
            Some((_, false, true)) => self.finish(q, QueryStatus::Failed(unanswered_cancel())),
            _ => {}
        }
    }

    /// Gives the session's connection up when `q` still runs on it once the cancel grace
    /// has passed: the server never answered the cancel (typically a network that dropped
    /// without closing the socket). The session fails like a lost connection, `q` ends
    /// Cancelled, and the statements waiting behind it move to a new connection.
    async fn watch_cancel(self: Arc<Self>, key: SessionKey, io: Arc<SessionIo>, q: QueryId) {
        let grace = Duration::from_millis(self.cancel_grace_ms.load(Ordering::Relaxed));
        tokio::time::sleep(grace).await;
        let rerun = {
            let mut inner = self.inner.lock();
            match inner.session(&key, &io) {
                Some(s) if s.active == Some(q) && s.is_connected() => !s.tx.is_open(),
                _ => return,
            }
        };
        let e = unanswered_cancel();
        let mut notes = vec![RunMessage::new(MessageLevel::Warning, ABANDONED_NOTE)];
        notes.extend(self.on_error(&key, &io, &e));
        self.finish_with(q, QueryStatus::Cancelled, notes);
        self.operations.abandoned_query(q);
        io.abandon(Abandoned { rerun });
    }

    /// Whether `q` may still be run again after a connection error: not twice, and never
    /// once the user cancelled it (a driver may cancel by closing the connection).
    fn may_retry(&self, q: QueryId) -> bool {
        self.inner
            .lock()
            .results
            .get(&q)
            .is_some_and(|e| !e.retried && !e.cancel_requested)
    }

    /// The status `q` ends with after `e`: a lost connection after a cancel is how some
    /// drivers stop a statement (SQL Server ends the server session, a sidecar driver that
    /// ignores the cancel is killed), so the query ends Cancelled.
    fn failure_status(&self, q: QueryId, e: DriverError) -> QueryStatus {
        let cancelled = e.kind == ErrorKind::Connection
            && self
                .inner
                .lock()
                .results
                .get(&q)
                .is_some_and(|e| e.cancel_requested);
        if cancelled {
            QueryStatus::Cancelled
        } else {
            let conn = self.result_key(q).map(|key| key.conn);
            error_status(self.explain_lost(conn.as_deref().unwrap_or_default(), e))
        }
    }

    /// `e` of a statement in the words of a failed connect when the server was gone: a driver
    /// that speaks HTTP connects at each request.
    pub(crate) fn explain_lost(&self, conn: &str, e: DriverError) -> DriverError {
        if e.kind != ErrorKind::Connection {
            return e;
        }
        let cfg = self.inner.lock().conns.get(conn).map(|c| c.cfg.clone());
        match cfg {
            // Still a lost connection, which the tab offers to open again.
            Some(cfg) => DriverError {
                kind: ErrorKind::Connection,
                ..crate::connect_error::explain(&cfg, e)
            },
            None => e,
        }
    }

    /// Runs `q` again on a fresh connection of its session: the one it started on was
    /// closed by the server while idle, and the statement never took effect.
    fn rerun_on_new_connection(
        self: &Arc<Self>,
        q: QueryId,
        key: &SessionKey,
        database: Option<String>,
        note: &str,
    ) {
        let io = {
            let mut inner = self.inner.lock();
            let io = self.live_or_reopen(&mut inner, key);
            if let (Some(io), Some(entry)) = (&io, inner.results.get_mut(&q)) {
                entry.io = Some(io.clone());
                entry.retried = true;
            }
            io
        };
        let Some(io) = io else {
            self.finish(q, QueryStatus::Failed(not_connected()));
            return;
        };
        self.add_message(q, RunMessage::new(MessageLevel::Warning, note));
        self.send(Command::Execute {
            q,
            ticket: io.issue_ticket(),
            database,
            io,
            resumed: true,
        });
    }

    /// Runs `sql` under the session's transaction rules: refused when the session is
    /// read-only and it modifies, preceded by `begin_sql()` when the commit mode asks for a
    /// transaction, and followed by the transaction state's update.
    async fn run_statement(
        self: &Arc<Self>,
        q: QueryId,
        key: &SessionKey,
        io: &Arc<SessionIo>,
        conn: &Arc<dyn Connection>,
        sql: &str,
        slot: &mut StreamSlot,
    ) -> bool {
        let Some(rel) = conn.relational() else {
            let e = DriverError::new(ErrorKind::Unsupported, "this connection does not run SQL");
            self.finish(q, QueryStatus::Failed(e));
            return false;
        };
        let dialect = rel.dialect();
        let syntax = dialect.syntax();
        let mut stmt = Stmt::of(&syntax, sql);
        if dialect.begin_is_plsql()
            && matches!(
                stmt.class,
                sqlr_core::StatementClass::Transaction(sqlr_core::TxVerb::Begin)
            )
        {
            // Oracle's `BEGIN … END` is a block, not a transaction start: what it does is
            // what its body does.
            stmt.class = syntax.classify_script(sql);
        }
        if let Some(class) = dialect.statement_class(sql) {
            stmt.class = class;
        }
        // The Dialect decides which statements make the server commit before they run
        // (MySQL's DDL and administrative statements, `SET autocommit`).
        stmt.impact = dialect.transaction_impact(sql);
        if matches!(stmt.class, sqlr_core::StatementClass::Transaction(_))
            && !self.inner.lock().supports_transactions(&key.conn)
        {
            self.finish(
                q,
                QueryStatus::Failed(DriverError::new(
                    ErrorKind::Unsupported,
                    "This driver does not support transaction controls",
                )),
            );
            return false;
        }
        let script_class = syntax.classify_script(sql);
        let rules = TxRules::from_dialect(dialect);
        // The server refuses this statement inside a transaction (PostgreSQL's `CREATE
        // DATABASE`, `VACUUM`).
        let outside = stmt.impact == sqlr_core::TransactionImpact::Outside;
        let (read_only, begin, elsewhere, was_open, pending, mode) = {
            let mut inner = self.inner.lock();
            let outside_tx = inner.results.get(&q).is_some_and(|e| e.outside_tx)
                && stmt.class == sqlr_core::StatementClass::Read;
            match inner.session(key, io) {
                Some(s) => {
                    // The open transaction lives on one connection; a statement for another
                    // database would run outside it.
                    let elsewhere = s
                        .tx_conn
                        .as_ref()
                        .filter(|c| s.tx.is_open() && !same_connection(c, conn))
                        .map(|c| c.database_name().unwrap_or("another database").to_string());
                    (
                        s.tx.read_only,
                        !outside_tx && s.tx.needs_begin(&stmt, rules),
                        elsewhere,
                        s.tx.is_open(),
                        s.tx.needs_decision(),
                        s.tx.mode,
                    )
                }
                None => (
                    false,
                    false,
                    None,
                    false,
                    false,
                    sqlr_core::CommitMode::Auto,
                ),
            }
        };
        if read_only && (script_class.modifies() || syntax.begins_read_write(sql)) {
            let e = DriverError::new(ErrorKind::Permission, READ_ONLY)
                .with_hint("Turn read-only off for this session to run it.");
            self.finish(q, QueryStatus::Failed(e));
            return false;
        }
        if let Some(db) = elsewhere {
            let e = DriverError::new(
                ErrorKind::Other,
                format!("A transaction is open on {db}; commit or roll back first"),
            );
            self.finish(q, QueryStatus::Failed(e));
            return false;
        }
        // Running it would need the person's decision on the pending writes first.
        if outside && pending {
            let e = DriverError::new(ErrorKind::Other, OUTSIDE_REFUSED);
            self.finish(q, QueryStatus::Failed(e));
            return false;
        }
        // Every local refusal above leaves the previous Result streaming: only a statement
        // that actually reaches the connection takes its stream over. A session holds one
        // open stream, so close the previous one now, before the first SQL runs.
        if let Some((prev, mut stream)) = slot.take() {
            let closed = stream.close().await;
            self.mark_complete(prev);
            self.repaint();
            // The server ended the connection while the result sat open (an idle timeout
            // ends a PostgreSQL cursor's transaction). This statement has not reached it:
            // without an open transaction it runs on a new connection, whatever it does.
            if let Err(e) = closed
                && e.kind == ErrorKind::Connection
            {
                let lost = self.on_error(key, io, &e);
                if !was_open && self.may_retry(q) {
                    return true;
                }
                let status = self.failure_status(q, e);
                self.finish_with(q, status, lost.into_iter().collect());
                return false;
            }
        }
        // A Clean or Failed transaction ends silently, as it does before a switch of
        // Connection: nothing in it needs a decision.
        if outside && was_open {
            let failed = self
                .inner
                .lock()
                .session(key, io)
                .is_some_and(|s| s.tx.phase == TxPhase::Failed);
            if let Err(e) = roll_back(conn).await {
                let lost = self.on_error(key, io, &e);
                let status = self.failure_status(q, e);
                self.finish_with(q, status, lost.into_iter().collect());
                return false;
            }
            if let Some(s) = self.inner.lock().session(key, io) {
                s.tx.close(now_ms());
                s.tx_conn = None;
            }
            let note = if failed {
                RunMessage::new(MessageLevel::Warning, FAILED_COMMIT_NOTE)
            } else {
                RunMessage::new(MessageLevel::Info, CLEAN_ROLLBACK_NOTE)
            };
            self.add_message(q, note);
        }
        if begin {
            match run_sql(conn, dialect.begin_sql()).await {
                Ok(()) => {
                    {
                        let mut inner = self.inner.lock();
                        if let Some(s) = inner.session(key, io) {
                            s.tx.open(now_ms());
                            s.tx_conn = Some(conn.clone());
                        }
                    }
                    self.add_message(
                        q,
                        RunMessage::new(MessageLevel::Info, "Transaction started"),
                    );
                }
                Err(e) => {
                    let lost = self.on_error(key, io, &e);
                    // Nothing ran: a connection the server closed while idle is replaced.
                    if e.kind == ErrorKind::Connection && self.may_retry(q) {
                        return true;
                    }
                    let status = self.failure_status(q, e);
                    self.finish_with(q, status, lost.into_iter().collect());
                    return false;
                }
            }
        }
        // Where an error aborts the transaction, each user statement runs inside a statement
        // savepoint so a failure is undone alone and the transaction stays open.
        let first = begin && rules.error_aborts;
        let guard = self
            .set_statement_savepoint(key, io, conn, &stmt, rules, first)
            .await;
        if let Some(entry) = self.inner.lock().results.get_mut(&q) {
            entry.ran_on = Some(Arc::downgrade(conn));
        }
        if changes_schema(&stmt.class, dialect.syntax().is_ddl(sql)) {
            self.release_readers(key).await;
        }
        let outcome = rel.execute(sql).await;
        // A read on a connection the server closed while idle is run again on a new one.
        // The whole script must be a read: a batch whose first statement reads but which
        // also writes may have taken effect before the link dropped, so it is never rerun.
        if let Err(e) = &outcome
            && e.kind == ErrorKind::Connection
            && matches!(script_class, sqlr_core::StatementClass::Read)
            && !was_open
            && self.may_retry(q)
        {
            self.on_error(key, io, e);
            return true;
        }
        // §7.8: a DDL statement makes the cached catalog stale, and the explorer tree too.
        if outcome.is_ok() && dialect.syntax().is_ddl(sql) {
            self.invalidate_catalog(&key.conn);
            self.refresh_loaded_nodes(&key.conn);
        }
        let mut notes = Vec::new();
        if outside && outcome.is_ok() && mode != sqlr_core::CommitMode::Auto {
            notes.push(RunMessage::new(MessageLevel::Info, OUTSIDE_NOTE));
        }
        let undone = match &outcome {
            Err(e) if e.kind != ErrorKind::Connection && (guard || first) => {
                self.undo_failed_statement(key, io, conn, guard).await
            }
            Ok(Execution::Affected(_)) if guard => {
                self.release_statement_savepoint(key, io, conn).await;
                false
            }
            _ => false,
        };
        let mut ended = None;
        let mut undone_by_server = false;
        let by_server = !undone
            && matches!(&outcome, Err(e) if e.kind != ErrorKind::Connection)
            && self.has_open_tx(key, io)
            && server_ended_tx(conn).await;
        let survived = !undone
            && matches!(&outcome, Err(e) if e.kind != ErrorKind::Connection)
            && self.has_open_tx(key, io)
            && tx_survived(conn).await;
        {
            let mut inner = self.inner.lock();
            let mut saw_writes = false;
            if let Some(s) = inner.session(key, io) {
                let before = s.tx.clone();
                let note = match &outcome {
                    Ok(_) => s.tx.after_success(&stmt, rules, now_ms()),
                    Err(e) if e.kind == ErrorKind::Connection => None,
                    Err(_) if by_server => {
                        undone_by_server = before.wrote;
                        s.tx.close(now_ms());
                        Some(RunMessage::new(MessageLevel::Warning, SERVER_ROLLBACK_NOTE))
                    }
                    Err(_) if undone && first => {
                        s.tx.close(now_ms());
                        Some(RunMessage::new(
                            MessageLevel::Warning,
                            "The statement failed and the transaction it opened was rolled back",
                        ))
                    }
                    Err(_) if undone || survived => Some(s.tx.statement_undone(now_ms())),
                    Err(e) => s.tx.after_failure(
                        &stmt,
                        rules,
                        dialect.refused_before_running(e),
                        now_ms(),
                    ),
                };
                notes.extend(note);
                ended = if by_server {
                    Some(WritesEnded::Undone)
                } else {
                    s.tx.ended_since(&before, &stmt, outcome.is_ok())
                };
                saw_writes = s.tx.is_open() && s.tx.wrote;
                if !s.tx.is_open() {
                    s.tx_conn = None;
                } else if s.tx_conn.is_none() {
                    s.tx_conn = Some(conn.clone());
                }
            }
            if let Some(entry) = inner.results.get_mut(&q) {
                entry.saw_writes = saw_writes;
            }
        }
        if let Some(ended) = ended {
            self.writes_ended(key, ended);
        }
        // Earlier changes are gone with it: more than a line under Messages.
        if undone_by_server {
            self.server_undid_changes(key);
        }
        // Rows are produced as they are read: `fetch_pages` takes their notices.
        if !matches!(outcome, Ok(Execution::Rows(_))) {
            notes.extend(self.notices_of(q).await);
        }
        match outcome {
            Ok(Execution::Affected(n)) => {
                if let Some(result) = self.result(q) {
                    result.write().affected = Some(n);
                }
                // A statement the driver ran to the end despite a cancel (Oracle has no
                // server cancel) still ends Cancelled when the user pressed Stop.
                let cancelled = self
                    .inner
                    .lock()
                    .results
                    .get(&q)
                    .is_some_and(|entry| entry.cancel_requested);
                if cancelled {
                    // Its changes happened: saying only "cancelled" invites running it again.
                    notes.insert(
                        0,
                        RunMessage::new(
                            MessageLevel::Warning,
                            format!(
                                "The statement finished before it could be stopped: {} affected",
                                sqlr_core::counted(n, "row")
                            ),
                        ),
                    );
                }
                self.finish_with(
                    q,
                    if cancelled {
                        QueryStatus::Cancelled
                    } else {
                        QueryStatus::Ready { more: false }
                    },
                    notes,
                );
            }
            Ok(Execution::Rows(stream)) => {
                let stream = sqlr_core::stream_with_origins(stream, sql, dialect);
                if let Some(result) = self.result(q) {
                    result.write().rows = RowBuffer::new(stream.columns());
                }
                *slot = Some((q, stream));
                self.fetch_pages(q, slot, key, io, false, notes).await;
            }
            Err(mut e) => {
                let lost = self.on_error(key, io, &e);
                // The error card is what the user reads: the note is under Messages.
                if lost.is_some() && e.hint.is_none() {
                    e = e.with_hint(LOST_TRANSACTION_HINT);
                }
                notes.extend(lost);
                let status = self.failure_status(q, e);
                self.finish_with(q, status, notes);
            }
        }
        false
    }

    /// Sets the statement savepoint before a user statement in an open transaction on a
    /// server where an error aborts it; releases the one a streaming statement left. True
    /// when a savepoint is set.
    async fn set_statement_savepoint(
        &self,
        key: &SessionKey,
        io: &Arc<SessionIo>,
        conn: &Arc<dyn Connection>,
        stmt: &Stmt,
        rules: TxRules,
        first: bool,
    ) -> bool {
        let Some(rel) = conn.relational() else {
            return false;
        };
        if first
            || !rules.error_aborts
            || !rel.dialect().has_savepoints()
            || matches!(stmt.class, sqlr_core::StatementClass::Transaction(_))
        {
            return false;
        }
        let leftover = {
            let mut inner = self.inner.lock();
            match inner.session(key, io) {
                Some(s) if s.tx.phase == TxPhase::Open => std::mem::take(&mut s.tx.stmt_savepoint),
                _ => return false,
            }
        };
        let dialect = rel.dialect();
        if leftover && let Some(sql) = dialect.release_savepoint_sql(STMT_SAVEPOINT) {
            let _ = run_sql(conn, &sql).await;
        }
        if run_sql(conn, &dialect.savepoint_sql(STMT_SAVEPOINT))
            .await
            .is_err()
        {
            return false;
        }
        if let Some(s) = self.inner.lock().session(key, io) {
            s.tx.stmt_savepoint = true;
        }
        true
    }

    /// Releases the statement savepoint of a statement that has no stream to keep open.
    async fn release_statement_savepoint(
        &self,
        key: &SessionKey,
        io: &Arc<SessionIo>,
        conn: &Arc<dyn Connection>,
    ) {
        let Some(rel) = conn.relational() else {
            return;
        };
        if let Some(sql) = rel.dialect().release_savepoint_sql(STMT_SAVEPOINT) {
            let _ = run_sql(conn, &sql).await;
        }
        if let Some(s) = self.inner.lock().session(key, io) {
            s.tx.stmt_savepoint = false;
        }
    }

    /// Undoes a statement that failed in an open transaction: rolls back to its statement
    /// savepoint, or (when it was the statement that opened the transaction) rolls the
    /// transaction back. False when the server refused, so the transaction stays Failed.
    async fn undo_failed_statement(
        &self,
        key: &SessionKey,
        io: &Arc<SessionIo>,
        conn: &Arc<dyn Connection>,
        savepoint: bool,
    ) -> bool {
        let Some(rel) = conn.relational() else {
            return false;
        };
        let dialect = rel.dialect();
        if !savepoint {
            return roll_back(conn).await.is_ok();
        }
        if run_sql(conn, &dialect.rollback_to_sql(STMT_SAVEPOINT))
            .await
            .is_err()
        {
            return false;
        }
        if let Some(sql) = dialect.release_savepoint_sql(STMT_SAVEPOINT) {
            let _ = run_sql(conn, &sql).await;
        }
        if let Some(s) = self.inner.lock().session(key, io) {
            s.tx.stmt_savepoint = false;
        }
        true
    }

    /// The session's connection, or (when `database` names another database of the same
    /// server) a connection to it, opened on first use (read-only when the session is).
    async fn query_connection(
        &self,
        key: &SessionKey,
        io: &Arc<SessionIo>,
        q: QueryId,
        database: Option<&str>,
    ) -> Result<Arc<dyn Connection>, QueryStatus> {
        if !self.inner.lock().results.contains_key(&q) {
            return Err(QueryStatus::Cancelled);
        }
        self.session_connection(key, io, database)
            .await
            .map_err(QueryStatus::Failed)
    }

    /// The connected session's connection, or (when `database` names another database of
    /// the same server) a connection to it, opened on first use (read-only when the session
    /// is).
    pub(crate) async fn session_connection(
        &self,
        key: &SessionKey,
        io: &Arc<SessionIo>,
        database: Option<&str>,
    ) -> Result<Arc<dyn Connection>, DriverError> {
        let (base, existing, read_only) = {
            let inner = self.inner.lock();
            let Some(session) = inner
                .sessions
                .get(key)
                .filter(|s| Arc::ptr_eq(&s.io, io) && s.is_connected())
            else {
                return Err(inner.absence(key));
            };
            let Some(base) = session.conn.clone() else {
                return Err(inner.absence(key));
            };
            let existing = database.and_then(|db| session.databases.get(db));
            (base, existing, session.tx.read_only)
        };
        let Some(db) = database else {
            return Ok(base);
        };
        if base.database_name() == Some(db) {
            return Ok(base);
        }
        if let Some(conn) = existing {
            return Ok(conn);
        }
        let conn = base.connect_database(db).await?;
        if read_only {
            apply_read_only(&conn, true).await?;
        }
        let mut inner = self.inner.lock();
        if let Some(session) = inner.session(key, io) {
            session.databases.insert(db, conn.clone());
        }
        Ok(conn)
    }

    async fn fetch(self: Arc<Self>, q: QueryId, all: bool) {
        let (key, io) = {
            let inner = self.inner.lock();
            let Some(entry) = inner.results.get(&q) else {
                return;
            };
            let Some(io) = entry.io.clone() else {
                return;
            };
            (entry.key.clone(), io)
        };
        let slot = tokio::select! {
            biased;
            _ = io.abandoned() => {
                self.fetch_abandoned(q);
                return;
            }
            slot = io.stream.lock() => slot,
        };
        tokio::select! {
            biased;
            _ = io.abandoned() => self.fetch_abandoned(q),
            () = self.clone().fetch_locked(q, all, &key, &io, slot) => {}
        }
    }

    /// A fetch of `q` whose session's connection was given up: its stream is gone.
    fn fetch_abandoned(self: &Arc<Self>, q: QueryId) {
        let cancelled = self
            .inner
            .lock()
            .results
            .get(&q)
            .is_some_and(|e| e.cancel_requested);
        if cancelled {
            self.finish(q, QueryStatus::Cancelled);
        } else {
            self.mark_cut_short(q);
            self.finish(q, QueryStatus::Ready { more: false });
        }
    }

    /// Fetches `q` holding the session's stream lock (`slot`).
    async fn fetch_locked(
        self: Arc<Self>,
        q: QueryId,
        all: bool,
        key: &SessionKey,
        io: &Arc<SessionIo>,
        mut slot: tokio::sync::MutexGuard<'_, StreamSlot>,
    ) {
        let (key, io) = (key.clone(), io.clone());
        let connected = {
            let mut inner = self.inner.lock();
            match inner.session(&key, &io).filter(|s| s.is_connected()) {
                Some(session) => {
                    session.active = Some(q);
                    true
                }
                None => false,
            }
        };
        if connected {
            self.fetch_pages(q, &mut slot, &key, &io, all, Vec::new())
                .await;
            self.clear_active(&key, &io, q);
        } else {
            close_if_owned(&mut slot, q).await;
            self.mark_cut_short(q);
            self.finish(q, QueryStatus::Ready { more: false });
        }
    }

    /// Fetches one page (or, with `all`, every page) of `q` and sets the final status;
    /// `notes` join the messages when the status first leaves `Running`. The stream is
    /// closed once it will not be read again.
    async fn fetch_pages(
        self: &Arc<Self>,
        q: QueryId,
        slot: &mut StreamSlot,
        key: &SessionKey,
        io: &Arc<SessionIo>,
        all: bool,
        mut notes: Vec<RunMessage>,
    ) {
        let cap = self.row_cap_for(&key.conn);
        loop {
            let mut truncated = false;
            let mut end = if !all {
                self.fetch_page(q, slot, None).await
            } else {
                let remaining = cap.saturating_sub(self.row_count(q));
                if remaining > 0 {
                    self.fetch_page(q, slot, Some(remaining)).await
                } else if let Some(end) = self.stop(q) {
                    end
                } else {
                    // At the cap: one row tells whether the stream had more.
                    match slot.as_mut().filter(|(owner, _)| *owner == q) {
                        None => PageEnd::CutShort,
                        Some((_, stream)) => match stream.next_chunk(1).await {
                            Ok(Some(chunk)) if !chunk.is_empty() => {
                                truncated = true;
                                PageEnd::Exhausted
                            }
                            Ok(_) => PageEnd::Exhausted,
                            Err(e) => PageEnd::Failed(e),
                        },
                    }
                }
            };
            if matches!(end, PageEnd::Exhausted) && !truncated {
                match self.next_result(q, slot, &mut notes).await {
                    // `q` settles last, so whoever waits for the statement sees them all.
                    Ok(Some(next)) => {
                        Box::pin(self.fetch_pages(next, slot, key, io, false, Vec::new())).await;
                    }
                    Ok(None) => {}
                    Err(e) => end = PageEnd::Failed(e),
                }
            }
            let more = matches!(end, PageEnd::More);
            let said = if more {
                let stream = slot.as_mut().filter(|(owner, _)| *owner == q);
                stream.map(|(_, s)| s.take_notices()).unwrap_or_default()
            } else {
                close_if_owned(slot, q).await
            };
            notes.extend(notices(said));
            let status = match end {
                PageEnd::More if all => QueryStatus::Running,
                PageEnd::More => QueryStatus::Ready { more: true },
                PageEnd::Exhausted => QueryStatus::Ready { more: false },
                PageEnd::CutShort => {
                    self.mark_cut_short(q);
                    QueryStatus::Ready { more: false }
                }
                PageEnd::Stopped => {
                    notes.extend(self.after_fetch_cancelled(key, io));
                    QueryStatus::Cancelled
                }
                PageEnd::Failed(e) => {
                    notes.extend(self.on_error(key, io, &e));
                    if e.kind == ErrorKind::Cancelled {
                        notes.extend(self.after_fetch_cancelled(key, io));
                    } else if e.kind != ErrorKind::Connection {
                        notes.extend(self.after_fetch_failure(key, io).await);
                    }
                    self.failure_status(q, e)
                }
            };
            let running = status == QueryStatus::Running;
            if truncated && let Some(result) = self.result(q) {
                result.write().capped = true;
            }
            if !running {
                notes.extend(self.notices_of(q).await);
            }
            self.finish_with(
                q,
                status,
                if running {
                    Vec::new()
                } else {
                    std::mem::take(&mut notes)
                },
            );
            if truncated {
                self.add_message(
                    q,
                    RunMessage::new(
                        MessageLevel::Warning,
                        format!("Stopped at the row limit of {cap}: there are more rows"),
                    ),
                );
            }
            if !(more && all) {
                return;
            }
        }
    }

    /// Hands the stream of `q`, read to its end, to the next result of the statement, when
    /// there is one. What the server said until then goes to `notes`.
    async fn next_result(
        &self,
        q: QueryId,
        slot: &mut StreamSlot,
        notes: &mut Vec<RunMessage>,
    ) -> Result<Option<QueryId>, DriverError> {
        let nth = self.result(q).map_or(0, |r| r.read().nth + 1);
        if nth >= MAX_STATEMENT_RESULTS || self.stop(q).is_some() {
            return Ok(None);
        }
        let Some((owner, stream)) = slot.as_mut().filter(|(owner, _)| *owner == q) else {
            return Ok(None);
        };
        notes.extend(notices(stream.take_notices()));
        if !stream.next_result().await? {
            return Ok(None);
        }
        let mut inner = self.inner.lock();
        // Closed meanwhile: the stream is closed with it.
        if !inner.results.contains_key(&q) {
            return Ok(None);
        }
        inner.next_query += 1;
        let next = QueryId(inner.next_query);
        let Some(first) = inner.results.get(&q) else {
            return Ok(None);
        };
        let result = {
            let mut r = first.result.write();
            r.next = Some(next);
            QueryResult {
                memory: crate::result_memory::Reservation::new(self.result_budget.clone()),
                spill: Arc::new(crate::result_spill::SpillStore::default()),
                sql: r.sql.clone(),
                database: r.database.clone(),
                status: QueryStatus::Running,
                rows: RowBuffer::new(stream.columns()),
                affected: None,
                elapsed: Duration::ZERO,
                page_size: r.page_size,
                cut_short: false,
                capped: false,
                undone: false,
                next: None,
                nth,
                messages: Vec::new(),
            }
        };
        let entry = ResultEntry {
            result: Arc::new(RwLock::new(result)),
            key: first.key.clone(),
            io: first.io.clone(),
            started: Instant::now(),
            started_at_ms: now_ms(),
            cancel_requested: first.cancel_requested,
            superseded_by: first.superseded_by,
            recorded: false,
            settled: Arc::new(Notify::new()),
            outside_tx: first.outside_tx,
            saw_writes: first.saw_writes,
            retried: true,
            rebounded: true,
            ran_on: first.ran_on.clone(),
        };
        inner.results.insert(next, entry);
        *owner = next;
        Ok(Some(next))
    }

    /// A fetch was cancelled inside a user transaction. On a server where an error aborts
    /// the transaction, the cancellation did too: only a rollback is possible now.
    fn after_fetch_cancelled(&self, key: &SessionKey, io: &Arc<SessionIo>) -> Option<RunMessage> {
        let mut inner = self.inner.lock();
        let s = inner.session(key, io)?;
        if s.tx.phase != TxPhase::Open {
            return None;
        }
        let conn = s.tx_conn.clone()?;
        let rules = TxRules::from_dialect(conn.relational()?.dialect());
        s.tx.stmt_savepoint = false;
        s.tx.fetch_failed(rules, now_ms())
    }

    /// A fetch failed inside a user transaction: undo the statement through its savepoint,
    /// or mark the transaction Failed when nothing could.
    async fn after_fetch_failure(
        self: &Arc<Self>,
        key: &SessionKey,
        io: &Arc<SessionIo>,
    ) -> Option<RunMessage> {
        let (conn, savepoint) = {
            let mut inner = self.inner.lock();
            let s = inner.session(key, io)?;
            if s.tx.phase != TxPhase::Open {
                return None;
            }
            (s.tx_conn.clone()?, s.tx.stmt_savepoint)
        };
        let rules = TxRules::from_dialect(conn.relational()?.dialect());
        if (savepoint && self.undo_failed_statement(key, io, &conn, true).await)
            || tx_survived(&conn).await
        {
            return self
                .inner
                .lock()
                .session(key, io)
                .map(|s| s.tx.statement_undone(now_ms()));
        }
        if server_ended_tx(&conn).await {
            let wrote = self.inner.lock().session(key, io).is_some_and(|s| {
                let wrote = s.tx.wrote;
                s.tx.close(now_ms());
                s.tx_conn = None;
                wrote
            });
            if wrote {
                self.server_undid_changes(key);
            }
            self.writes_ended(key, WritesEnded::Undone);
            return Some(RunMessage::new(MessageLevel::Warning, SERVER_ROLLBACK_NOTE));
        }
        self.inner
            .lock()
            .session(key, io)
            .and_then(|s| s.tx.fetch_failed(rules, now_ms()))
    }

    fn server_undid_changes(&self, key: &SessionKey) {
        self.notice(format!(
            "{SERVER_ROLLBACK_NOTE} on {}",
            self.conn_name(&key.conn)
        ));
    }

    fn has_open_tx(&self, key: &SessionKey, io: &Arc<SessionIo>) -> bool {
        let mut inner = self.inner.lock();
        inner.session(key, io).is_some_and(|s| s.tx.is_open())
    }

    /// Rows `q` holds now.
    fn row_count(&self, q: QueryId) -> usize {
        self.result(q).map_or(0, |r| r.read().rows.row_count())
    }

    /// Publishes a chunk only after reserving its heap bytes or completing its spill.
    /// File work holds neither the engine lock nor a result lock.
    async fn retain_chunk(
        &self,
        q: QueryId,
        result: &Arc<RwLock<QueryResult>>,
        chunk: sqlr_core::ResultChunk,
    ) -> Result<(), PageEnd> {
        let bytes = chunk.resident_byte_size();
        let try_keep = |chunk: sqlr_core::ResultChunk| {
            let mut r = result.write();
            let cap = self.result_byte_cap.load(Ordering::Relaxed);
            if bytes <= cap.saturating_sub(r.memory.bytes())
                && let Some(lease) = r.memory.reserve(bytes)
            {
                r.rows.push_chunk(chunk.with_memory_owner(lease));
                Ok(())
            } else {
                Err(chunk)
            }
        };
        let mut chunk = match try_keep(chunk) {
            Ok(()) => return Ok(()),
            Err(chunk) => chunk,
        };
        // Serialize slow paths, including spills in other results, so two fetches
        // cannot select and write the same victim. Normal in-memory fetches stay fast.
        let _spill = self.spill_lock.lock().await;
        loop {
            if let Some(end) = self.stop(q) {
                return Err(end);
            }
            chunk = match try_keep(chunk) {
                Ok(()) => return Ok(()),
                Err(chunk) => chunk,
            };
            let cap = self.result_byte_cap.load(Ordering::Relaxed);
            let global = self.result_budget.limit.load(Ordering::Relaxed);
            let victim = if bytes > cap || bytes > global {
                // One oversize chunk goes straight to disk, without evicting others.
                None
            } else if bytes > cap.saturating_sub(result.read().memory.bytes()) {
                result
                    .read()
                    .rows
                    .oldest_resident_chunk()
                    .map(|(index, chunk)| (result.clone(), index, chunk))
            } else {
                // Under global pressure, spill older results first, then their
                // oldest resident chunks. Snapshot leases stay charged until dropped.
                let mut results: Vec<_> = self
                    .inner
                    .lock()
                    .results
                    .iter()
                    .map(|(id, entry)| (*id, entry.result.clone()))
                    .collect();
                results.sort_by_key(|(id, _)| *id);
                results.into_iter().find_map(|(_, result)| {
                    let oldest = result.read().rows.oldest_resident_chunk();
                    oldest.map(|(index, chunk)| (result, index, chunk))
                })
            };
            let Some((victim, index, original)) = victim else {
                // Older snapshots may pin all remaining heap allocations. Store
                // the incoming chunk directly rather than overbook their memory.
                let store = result.read().spill.clone();
                let mapped = store
                    .store(Arc::new(chunk))
                    .await
                    .map_err(PageEnd::Failed)?;
                if let Some(end) = self.stop(q) {
                    return Err(end);
                }
                result.write().rows.push_chunk(mapped);
                return Ok(());
            };
            let store = victim.read().spill.clone();
            let mapped = store
                .store(original.clone())
                .await
                .map_err(PageEnd::Failed)?;
            victim
                .write()
                .rows
                .replace_chunk_storage(index, &original, mapped);
            // Drop the old chunk and its lease before trying to reserve again.
            drop(original);
        }
    }

    async fn fetch_page(&self, q: QueryId, slot: &mut StreamSlot, limit: Option<usize>) -> PageEnd {
        // The stream may have been closed meanwhile (new query, disconnect).
        let Some((_, stream)) = slot.as_mut().filter(|(owner, _)| *owner == q) else {
            return PageEnd::CutShort;
        };
        let (result, started) = {
            let inner = self.inner.lock();
            let Some(entry) = inner.results.get(&q) else {
                return PageEnd::Stopped;
            };
            (entry.result.clone(), entry.started)
        };
        let page_size = match limit {
            Some(limit) => result.read().page_size.min(limit),
            None => result.read().page_size,
        };
        let mut fetched = 0;
        while fetched < page_size {
            if let Some(end) = self.stop(q) {
                return end;
            }
            match stream
                .next_chunk((page_size - fetched).min(MAX_FETCH_CHUNK_ROWS))
                .await
            {
                Ok(Some(chunk)) => {
                    if chunk.is_empty() {
                        break;
                    }
                    fetched += chunk.len();
                    if let Err(end) = self.retain_chunk(q, &result, chunk).await {
                        return end;
                    }
                    let mut r = result.write();
                    r.elapsed = started.elapsed();
                }
                Ok(None) => return PageEnd::Exhausted,
                Err(e) => return PageEnd::Failed(e),
            }
        }
        // A cancel (or a later query) that arrived after the last chunk still ends this one.
        self.stop(q).unwrap_or(PageEnd::More)
    }

    /// Lets go of what the Connection's other sessions hold only because they read: a DDL
    /// statement of `key` would wait for them without end. A Result with rows still to come
    /// keeps its table locked (PostgreSQL's cursor, MySQL's metadata lock), and so does a
    /// transaction that only read. The Result ends cut short and the transaction is rolled
    /// back, as when a Clean transaction ends elsewhere. A session that is running, or whose
    /// transaction needs a decision, is left alone.
    pub(crate) async fn release_readers(self: &Arc<Self>, key: &SessionKey) {
        let others: Vec<_> = {
            let inner = self.inner.lock();
            inner
                .sessions
                .iter()
                .filter(|(k, s)| k.conn == key.conn && *k != key && s.is_connected())
                .map(|(k, s)| (k.clone(), s.io.clone()))
                .collect()
        };
        for (other, io) in others {
            // Held while something runs there: that is not ours to stop.
            let Ok(mut slot) = io.stream.try_lock() else {
                continue;
            };
            let open = {
                let mut inner = self.inner.lock();
                inner
                    .session(&other, &io)
                    .filter(|s| s.active.is_none())
                    .map(|s| {
                        let conn = s.tx_conn.clone().or_else(|| s.conn.clone());
                        (s.tx.is_open(), s.tx.needs_decision(), conn)
                    })
            };
            let Some((in_transaction, undecided, conn)) = open else {
                continue;
            };
            if undecided {
                continue;
            }
            if let Some((owner, mut stream)) = slot.take() {
                let _ = tokio::time::timeout(RELEASE_TIMEOUT, stream.close()).await;
                self.mark_complete(owner);
            }
            if in_transaction && let Some(conn) = conn {
                match tokio::time::timeout(RELEASE_TIMEOUT, run_sql(&conn, "ROLLBACK")).await {
                    Ok(Ok(())) => {
                        if let Some(s) = self.inner.lock().session(&other, &io) {
                            s.tx.close(now_ms());
                            s.tx_conn = None;
                        }
                        self.writes_ended(&other, WritesEnded::Undone);
                    }
                    Ok(Err(e)) => {
                        self.on_error(&other, &io, &e);
                    }
                    Err(_) => {}
                }
            }
        }
        self.repaint();
    }

    pub(crate) async fn close_stream(&self, io: Arc<SessionIo>, only: Option<QueryId>) {
        let mut slot = io.stream.lock().await;
        let Some(owner) = slot.as_ref().map(|(owner, _)| *owner) else {
            return;
        };
        if only.is_some_and(|q| q != owner) {
            return;
        }
        if io.is_abandoned() {
            // Closing would talk to a server that stopped answering: the stream is dropped.
            slot.take();
        } else {
            close_if_owned(&mut slot, owner).await;
        }
        self.mark_complete(owner);
        self.repaint();
    }

    /// Review Focus 2: a `Connection` error fails the session and closes its stream; an
    /// open transaction is gone with it, and the note saying so is returned.
    pub(crate) fn on_error(
        self: &Arc<Self>,
        key: &SessionKey,
        io: &Arc<SessionIo>,
        e: &DriverError,
    ) -> Option<RunMessage> {
        if e.kind != ErrorKind::Connection {
            return None;
        }
        let (lost, driver, database) = {
            let mut inner = self.inner.lock();
            let driver = inner.conns.get(&key.conn).map(|c| c.cfg.driver.clone());
            let session = inner.session(key, io).filter(|s| s.is_connected())?;
            let database = session
                .conn
                .as_ref()
                .and_then(|conn| conn.database_name().map(str::to_string));
            session.status = SessionStatus::Failed(e.clone());
            session.conn = None;
            session.cancel = None;
            session.databases.clear();
            session.tx_conn = None;
            // A tunnel that died with the connection must not be reused on reconnect.
            session.tunnel = None;
            (session.tx.lost(&e.message, now_ms()), driver, database)
        };
        if lost.is_some() {
            self.writes_ended(key, WritesEnded::Undone);
            io.mark_lost_transaction();
        }
        // An expected failure (architecture spec: Connection logs at warn), not an incident.
        tracing::warn!(
            target: "sqlr_engine::operation",
            op = "connection_lost",
            conn = key.conn,
            driver = driver.as_deref(),
            database = database.as_deref(),
            error_kind = crate::log::kind_name(e.kind),
            error = %e.message,
            "connection lost"
        );
        // The caller may hold the stream lock, so the close runs as its own task.
        let this = self.clone();
        let io = io.clone();
        tokio::spawn(async move { this.close_stream(io, None).await });
        self.check_other_sessions(&key.conn);
        self.repaint();
        lost
    }

    /// A session of `conn` could not reach the server: the others are asked at once whether
    /// theirs is still there, so the explorer does not go on saying "Connected".
    fn check_other_sessions(self: &Arc<Self>, conn: &str) {
        let (this, conn) = (self.clone(), conn.to_string());
        tokio::spawn(async move { this.ping_idle_sessions(Some(&conn)).await });
    }

    /// A tab reached the server again: the explorer session that lost it reconnects too.
    fn revive_explorer(&self, conn: &str) {
        let lost = self
            .inner
            .lock()
            .sessions
            .get(&SessionKey::meta(conn))
            .is_some_and(
                |s| matches!(&s.status, SessionStatus::Failed(e) if e.kind == ErrorKind::Connection),
            );
        if lost {
            self.live_io_or_reopen(conn);
        }
    }

    /// What the session's transaction wrote was kept or undone: the results that were read
    /// after those writes are marked when they show values that are gone.
    pub(crate) fn writes_ended(&self, key: &SessionKey, ended: WritesEnded) {
        let read: Vec<_> = {
            let mut inner = self.inner.lock();
            inner
                .results
                .values_mut()
                .filter_map(|e| {
                    (e.key == *key && std::mem::take(&mut e.saw_writes)).then(|| e.result.clone())
                })
                .collect()
        };
        if ended == WritesEnded::Undone {
            for result in read {
                result.write().undone = true;
            }
        }
    }

    pub(crate) fn add_message(&self, q: QueryId, message: RunMessage) {
        if let Some(result) = self.result(q) {
            result.write().messages.push(message);
        }
    }

    /// Sets the final status of a fetch or execute and the elapsed time. The first time
    /// the status leaves `Running`, the query is recorded in the history.
    pub(crate) fn finish(self: &Arc<Self>, q: QueryId, status: QueryStatus) {
        self.finish_with(q, status, Vec::new());
    }

    /// Takes what the server said since the last time on the connection that ran `q`.
    async fn notices_of(&self, q: QueryId) -> Vec<RunMessage> {
        let conn = {
            let inner = self.inner.lock();
            let entry = inner.results.get(&q);
            entry
                .and_then(|e| e.ran_on.as_ref())
                .and_then(Weak::upgrade)
        };
        let Some(rel) = conn.as_ref().and_then(|c| c.relational()) else {
            return Vec::new();
        };
        let notices = rel.take_notices().await.into_iter();
        notices.map(RunMessage::from_server).collect()
    }

    /// Like [`Shared::finish`]; the first time the status leaves `Running` the outcome
    /// message is added, then `notes` are added to the result's messages.
    fn finish_with(self: &Arc<Self>, q: QueryId, status: QueryStatus, notes: Vec<RunMessage>) {
        let terminal = status != QueryStatus::Running;
        let entry = {
            let mut inner = self.inner.lock();
            let conn = inner.results.get(&q).map(|e| e.key.conn.clone());
            let driver = conn.as_deref().and_then(|conn| inner.driver_of(conn));
            inner.results.get_mut(&q).map(|e| {
                let first = !e.recorded && terminal;
                e.recorded |= first;
                let first = first.then(|| (e.key.conn.clone(), e.started_at_ms, e.settled.clone()));
                (e.result.clone(), e.started, first, driver, conn)
            })
        };
        if let Some((result, started, first, driver, conn)) = entry {
            let mut failure = None;
            let history = {
                let mut r = result.write();
                let settled = r.status == QueryStatus::Running && status != QueryStatus::Running;
                r.status = status;
                r.elapsed = started.elapsed();
                // The outcome and the notes belong to the Result the first time it leaves
                // Running, and again when a later fetch settles it for good (its error,
                // its cancellation, or its final row count).
                let report = first.is_some()
                    || (settled && !matches!(r.status, QueryStatus::Ready { more: true }));
                if report {
                    let outcome = outcome_message(&r);
                    r.messages.push(outcome);
                }
                r.messages.extend(notes);
                if settled {
                    failure = match &r.status {
                        QueryStatus::Failed(e) => Some((
                            conn.unwrap_or_default(),
                            e.kind,
                            e.message.clone(),
                            r.sql.clone(),
                            r.database.clone(),
                            r.elapsed.as_millis() as u64,
                        )),
                        QueryStatus::Cancelled => Some((
                            conn.unwrap_or_default(),
                            ErrorKind::Cancelled,
                            "cancelled".to_string(),
                            r.sql.clone(),
                            r.database.clone(),
                            r.elapsed.as_millis() as u64,
                        )),
                        _ => None,
                    };
                }
                first.map(|(conn_id, at, settled)| {
                    // The statement is one entry, whatever number of results it returned.
                    let entry = (r.nth == 0).then(|| history_entry(conn_id, at, &r));
                    (entry.flatten(), settled)
                })
            };
            if let Some((conn, kind, message, sql, database, elapsed_ms)) = failure {
                let sql = self
                    .include_sql
                    .load(Ordering::Relaxed)
                    .then(|| crate::log::truncate_sql(&self.without_values(&sql)).0);
                log_query_settled(
                    crate::log::failure_level(kind),
                    if history.is_some() { "query" } else { "fetch" },
                    &conn,
                    driver.as_deref(),
                    database.as_deref(),
                    q.0,
                    elapsed_ms,
                    kind,
                    &message,
                    sql.as_deref(),
                );
            }
            // The status first left `Running`: record it, then wake a waiting script.
            if let Some((history, settled)) = history {
                if let Some(history) = history {
                    self.record_history(history);
                }
                settled.notify_one();
            }
        }
        self.repaint();
    }

    /// A result whose stream was closed under it is complete with no more rows, cut short.
    pub(crate) fn mark_complete(&self, q: QueryId) {
        if let Some(result) = self.result(q) {
            let mut r = result.write();
            if r.status == (QueryStatus::Ready { more: true }) {
                r.status = QueryStatus::Ready { more: false };
                r.cut_short = true;
            }
        }
    }

    /// Records that `q`'s stream ended before it was exhausted; `finish` sets the status.
    fn mark_cut_short(&self, q: QueryId) {
        if let Some(result) = self.result(q) {
            result.write().cut_short = true;
        }
    }

    fn clear_active(&self, key: &SessionKey, io: &Arc<SessionIo>, q: QueryId) {
        let mut inner = self.inner.lock();
        if let Some(session) = inner.session(key, io)
            && session.active == Some(q)
        {
            session.active = None;
            session.last_used = Instant::now();
        }
    }

    /// Browses again the explorer nodes of `conn_id` that are loaded (the shallowest
    /// [`REFRESH_NODES`] of them), keeping what they show until the new children arrive.
    pub(crate) fn refresh_loaded_nodes(self: &Arc<Self>, conn_id: &str) {
        let Some(io) = self.live_io(conn_id) else {
            return;
        };
        let mut paths: Vec<NodePath> = {
            let inner = self.inner.lock();
            inner.explorer.get(conn_id).map_or_else(Vec::new, |cache| {
                cache
                    .iter()
                    .filter(|(_, state)| matches!(state, LoadState::Ready(_)))
                    .map(|(path, _)| path.clone())
                    .collect()
            })
        };
        paths.sort_by_key(|p| p.segments().len());
        paths.truncate(REFRESH_NODES);
        for path in paths {
            self.send(Command::Browse {
                conn_id: conn_id.to_string(),
                path,
                io: io.clone(),
                soft: true,
            });
        }
    }

    /// The engine closes: cancels every job and lets it remove what it had half written,
    /// such as an export's partial file.
    async fn stop_jobs(&self) {
        const GRACE: Duration = Duration::from_secs(2);
        for handle in self.jobs.cancel_all() {
            tokio::spawn(async move {
                let _ = handle.cancel().await;
            });
        }
        let ended = async {
            while self.jobs.any_running() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let _ = tokio::time::timeout(GRACE, ended).await;
    }

    /// Pings every connected session that has been quiet for [`IDLE_PING`] and holds
    /// neither a transaction nor an open stream; a dead connection fails the session now,
    /// so the next statement reconnects instead of failing on it. With `conn`, every such
    /// session of that connection, however recently it was used.
    pub(crate) async fn ping_idle_sessions(self: &Arc<Self>, conn: Option<&str>) {
        let due: Vec<_> = {
            let inner = self.inner.lock();
            inner
                .sessions
                .iter()
                .filter(|(k, s)| {
                    s.is_connected()
                        && s.active.is_none()
                        && !s.tx.is_open()
                        && conn.map_or(s.last_used.elapsed() >= IDLE_PING, |c| k.conn == c)
                })
                .filter_map(|(k, s)| Some((k.clone(), s.io.clone(), s.conn.clone()?)))
                .collect()
        };
        for (key, io, conn) in due {
            let Ok(slot) = io.stream.try_lock() else {
                continue;
            };
            if slot.is_some() {
                continue;
            }
            let ping = tokio::time::timeout(Duration::from_secs(5), conn.ping()).await;
            drop(slot);
            match ping {
                Ok(Ok(_)) => {
                    if let Some(s) = self.inner.lock().session(&key, &io) {
                        s.last_used = Instant::now();
                    }
                }
                Ok(Err(e)) if e.kind == ErrorKind::Connection => {
                    self.ping_failed(&key, &io, &e);
                }
                // A driver with a shorter limit of its own says so before this one does.
                Ok(Err(e)) if e.kind == ErrorKind::Timeout => {
                    let e = DriverError::new(ErrorKind::Connection, e.message);
                    self.ping_failed(&key, &io, &e);
                }
                Err(_) => {
                    let e = DriverError::new(ErrorKind::Connection, "the server did not answer");
                    self.ping_failed(&key, &io, &e);
                }
                Ok(Err(_)) => {}
            }
        }
    }
}

impl Shared {
    /// A ping found the session's connection dead. The explorer session, whose state is the
    /// connection's, tries once to connect again: it stays failed when the server is gone.
    fn ping_failed(self: &Arc<Self>, key: &SessionKey, io: &Arc<SessionIo>, e: &DriverError) {
        self.on_error(key, io, e);
        if key.slot == Slot::Meta {
            self.live_or_reopen(&mut self.inner.lock(), key);
        }
    }
}

/// How many loaded explorer nodes a DDL statement browses again.
const REFRESH_NODES: usize = 50;

/// How long a cancelled query may keep its session before the engine gives the connection
/// up ([`Engine::set_cancel_grace`]).
const DEFAULT_CANCEL_GRACE: Duration = Duration::from_secs(5);

/// The Messages line of a read run again after its connection was lost.
pub(crate) const RERUN_NOTE: &str = "Connection restored";

/// Takes the rerun's line back: no new connection could be opened.
pub(crate) fn drop_rerun_note(messages: &mut Vec<RunMessage>) {
    messages.retain(|m| m.text != RERUN_NOTE && m.text != QUEUED_RERUN_NOTE);
}

/// The Messages line of a statement that waited behind one whose connection was given up.
const QUEUED_RERUN_NOTE: &str =
    "The connection was given up before this statement ran; it ran on a new connection";

/// The Messages line of a query whose connection was given up after an unanswered cancel.
const ABANDONED_NOTE: &str = "The server did not answer the cancel: the connection was closed, and the next statement reconnects";

/// The error of a statement queued inside a transaction its connection lost.
fn lost_with_transaction() -> DriverError {
    DriverError::new(
        ErrorKind::Connection,
        "the connection was lost with the open transaction this statement belonged to; it did not run",
    )
}

/// The error of a session whose connection was given up after an unanswered cancel.
fn unanswered_cancel() -> DriverError {
    DriverError::new(
        ErrorKind::Connection,
        "the server did not answer the cancel; the connection was closed",
    )
}

/// How long a session stays quiet before the engine pings its connection.
const IDLE_PING: Duration = Duration::from_secs(60);

/// Whether `a` and `b` are the same connection object.
pub(crate) fn same_connection(a: &Arc<dyn Connection>, b: &Arc<dyn Connection>) -> bool {
    std::ptr::addr_eq(Arc::as_ptr(a), Arc::as_ptr(b))
}

/// Turns the session's read-only mode on `conn` on or off: the dialect's statement for a
/// relational connection (when it has one), the driver's own switch for a document one.
pub(crate) async fn apply_read_only(
    conn: &Arc<dyn Connection>,
    on: bool,
) -> Result<(), DriverError> {
    if let Some(doc) = conn.document() {
        doc.set_read_only(on);
        return Ok(());
    }
    if let Some(kv) = conn.key_value() {
        kv.set_read_only(on);
        return Ok(());
    }
    let sql = conn
        .relational()
        .and_then(|rel| rel.dialect().read_only_sql(on));
    match sql {
        Some(sql) => run_sql(conn, &sql).await,
        None => Ok(()),
    }
}

/// The Messages line of a result whose status just left `Running`.
fn outcome_message(r: &QueryResult) -> RunMessage {
    let line = sqlr_core::statement_line(&r.sql);
    let line = match line.char_indices().nth(MESSAGE_SQL_CHARS) {
        Some((cut, _)) => format!("{}…", &line[..cut]),
        None => line.to_string(),
    };
    let took = sqlr_core::format_duration(r.elapsed.as_millis() as u64);
    match (&r.status, r.affected) {
        (QueryStatus::Failed(e), _) => {
            RunMessage::new(MessageLevel::Error, format!("{line} · {}", e.message))
        }
        (QueryStatus::Cancelled, _) => {
            RunMessage::new(MessageLevel::Warning, format!("{line} · cancelled"))
        }
        (_, Some(n)) => RunMessage::new(
            MessageLevel::Info,
            format!(
                "{line} · {} · {took}",
                crate::result::outcome_text(&r.sql, n)
            ),
        ),
        (status, None) => {
            let more = if *status == (QueryStatus::Ready { more: true }) {
                " (more available)"
            } else {
                ""
            };
            RunMessage::new(
                MessageLevel::Info,
                format!(
                    "{line} · {}{more} · {took}",
                    sqlr_core::counted(r.rows.row_count(), "row")
                ),
            )
        }
    }
}

/// The status a failed execute or fetch ends with.
fn error_status(e: DriverError) -> QueryStatus {
    if e.kind == ErrorKind::Cancelled {
        QueryStatus::Cancelled
    } else {
        QueryStatus::Failed(e)
    }
}

/// The one failure line a query or fetch writes when it settles.
#[expect(
    clippy::too_many_arguments,
    reason = "one structured log call whose arguments are the event fields (level, op, connection, driver, database, query id, elapsed, kind, message, sql); grouping them would just rename the fields"
)]
pub(crate) fn log_query_settled(
    level: tracing::Level,
    op: &str,
    conn: &str,
    driver: Option<&str>,
    database: Option<&str>,
    query_id: u64,
    elapsed_ms: u64,
    kind: ErrorKind,
    message: &str,
    sql: Option<&str>,
) {
    match sql {
        Some(sql) => crate::log::log_at!(
            level,
            target: "sqlr_engine::operation",
            op,
            conn,
            driver,
            database,
            query_id,
            elapsed_ms,
            error_kind = crate::log::kind_name(kind),
            error = message,
            sql,
            "query failed"
        ),
        None => crate::log::log_at!(
            level,
            target: "sqlr_engine::operation",
            op,
            conn,
            driver,
            database,
            query_id,
            elapsed_ms,
            error_kind = crate::log::kind_name(kind),
            error = message,
            "query failed"
        ),
    }
}

/// Closes and drops the slot's stream if it belongs to `q`: what the server said last.
/// How long a session may take to give up what it read before a DDL statement goes on.
const RELEASE_TIMEOUT: Duration = Duration::from_secs(3);

/// Whether a statement needs its tables to itself: DDL, and a `DROP` or `TRUNCATE`.
fn changes_schema(class: &sqlr_core::StatementClass, ddl: bool) -> bool {
    use sqlr_core::StatementClass;
    match class {
        StatementClass::Ddl => true,
        StatementClass::Destructive(reason) => ddl || reason.starts_with("TRUNCATE"),
        _ => ddl,
    }
}

async fn close_if_owned(slot: &mut StreamSlot, q: QueryId) -> Vec<String> {
    if slot.as_ref().is_some_and(|(owner, _)| *owner == q)
        && let Some((_, mut stream)) = slot.take()
    {
        // Close errors are not actionable: the stream is dropped either way.
        let _ = stream.close().await;
        return stream.take_notices();
    }
    Vec::new()
}

/// What the server said, as messages of a run.
fn notices(said: Vec<String>) -> impl Iterator<Item = RunMessage> {
    said.into_iter().map(RunMessage::from_server)
}
