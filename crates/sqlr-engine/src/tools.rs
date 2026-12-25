//! Native dump and restore jobs (spec §8.5): tool discovery, child processes, their logs
//! and progress.
//!
//! The command lines come from [`sqlr_core::tools`]; this module resolves the connection's
//! real endpoint (secrets and SSH tunnel included), finds the tool and runs it off the UI
//! thread. A dump writes a hidden partial file and renames it only when the tool succeeds;
//! a cancelled or failed dump leaves nothing behind.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use sqlr_core::{
    ARCHIVE_SNIFF_BYTES, ArchiveInfo, ArchiveKind, DriverError, DumpFormat, DumpOptions, ErrorKind,
    RestoreInput, RestoreOptions, ToolCommand, ToolConnection, ToolFeatures, ToolInput, ToolJob,
    archive_info, archive_list_command, count_archive_entries, diagnose_tool_failure,
    directory_archive_info, dump_command, is_gzip, is_restore_item_line, mysql_client_programs,
    mysql_dump_programs, parse_tool_version, prepare_restore_command, restore_command,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::mpsc;

use crate::engine::{Shared, not_connected};
use crate::job::{JobControl, JobOutcome, JobProgress};
use crate::ssh::Tunnel;

const CANCEL_TICK: Duration = Duration::from_millis(100);
const LOG_CHANNEL: usize = 512;

/// A dump or restore the engine runs.
pub(crate) enum ToolWork {
    Dump(DumpOptions),
    Restore(RestoreOptions),
}

impl ToolWork {
    fn kind(&self) -> &'static str {
        match self {
            ToolWork::Dump(_) => "Dump",
            ToolWork::Restore(_) => "Restore",
        }
    }
}

/// What the connection's tool needs, kept apart from the session.
struct Endpoint {
    driver: String,
    conn: ToolConnection,
    /// Kept alive for the tool's lifetime, so an SSH tunnel stays open.
    _tunnel: Option<Arc<Tunnel>>,
}

/// A line of a child process's output.
struct OutputLine {
    text: String,
}

impl Shared {
    pub(crate) async fn run_database_tool(
        self: Arc<Self>,
        job: JobControl,
        conn: String,
        database: String,
        path: PathBuf,
        work: ToolWork,
    ) {
        let outcome = self
            .database_tool(&job, &conn, &database, &path, &work)
            .await;
        self.jobs.finish(job.id, outcome);
        self.repaint();
    }

    async fn database_tool(
        &self,
        job: &JobControl,
        conn: &str,
        database: &str,
        path: &Path,
        work: &ToolWork,
    ) -> JobOutcome {
        job.log(format!("{} started", work.kind()));
        let endpoint = match self.tool_endpoint(conn, database).await {
            Ok(endpoint) => endpoint,
            Err(e) => return JobOutcome::Failed(e),
        };
        let temp = match tempfile::Builder::new().prefix("sqlr-tool-").tempdir() {
            Ok(temp) => temp,
            Err(e) => return JobOutcome::Failed(io_error("create a temporary directory", &e)),
        };
        match work {
            ToolWork::Dump(opts) => self.dump(job, &endpoint, path, opts, temp.path()).await,
            ToolWork::Restore(opts) => self.restore(job, &endpoint, path, opts, temp.path()).await,
        }
    }

    async fn dump(
        &self,
        job: &JobControl,
        endpoint: &Endpoint,
        target: &Path,
        opts: &DumpOptions,
        temp_dir: &Path,
    ) -> JobOutcome {
        if opts.schema_only && opts.data_only {
            return JobOutcome::Failed(config_error(
                "Schema only and data only cannot both be selected",
            ));
        }
        if endpoint.driver == "sqlite" && endpoint.conn.path.as_deref() == Some(target) {
            return JobOutcome::Failed(config_error(
                "The dump's target is the connection's own database file",
            ));
        }
        if let Ok(meta) = tokio::fs::symlink_metadata(target).await {
            if opts.format.is_directory() {
                if !meta.is_dir() {
                    return JobOutcome::Failed(config_error(
                        "The dump's target exists and is not a directory",
                    ));
                }
                match tokio::fs::read_dir(target).await {
                    Ok(mut entries) => match entries.next_entry().await {
                        Ok(Some(_)) => {
                            return JobOutcome::Failed(config_error(
                                "The dump's target directory is not empty",
                            ));
                        }
                        Ok(None) => {}
                        Err(e) => {
                            return JobOutcome::Failed(io_error(
                                "read the dump's target directory",
                                &e,
                            ));
                        }
                    },
                    Err(e) => {
                        return JobOutcome::Failed(io_error(
                            "read the dump's target directory",
                            &e,
                        ));
                    }
                }
            } else if meta.is_dir() {
                return JobOutcome::Failed(config_error("The dump's target is a directory"));
            } else if !opts.replace {
                return JobOutcome::TargetExists {
                    path: target.to_path_buf(),
                };
            }
        }
        if let Some(parent) = target.parent()
            && !parent.as_os_str().is_empty()
            && let Err(e) = tokio::fs::create_dir_all(parent).await
        {
            return JobOutcome::Failed(io_error("create the dump's directory", &e));
        }
        let partial = partial_path(target);
        remove_path(&partial).await;
        if endpoint.driver == "sqlite" && opts.format == DumpFormat::SqliteBinary {
            return self.sqlite_backup(job, endpoint, target, &partial).await;
        }
        let mut conn = endpoint.conn.clone();
        let mut opts = opts.clone();
        let mut features = ToolFeatures::default();
        if endpoint.driver == "mysql" {
            let client = mysql_client(&opts.executable, mysql_dump_programs(conn.mariadb)).await;
            conn.mariadb_client = client.mariadb;
            features = mysqldump_features(&client.executable).await;
            opts.executable = client.executable;
        }
        let command = match dump_command(
            &endpoint.driver,
            &conn,
            &opts,
            &partial,
            temp_dir,
            &features,
        ) {
            Ok(command) => command,
            Err(e) => return JobOutcome::Failed(config_error(e.to_string())),
        };
        let names = (partial.display().to_string(), target.display().to_string());
        let shown = command.display().replace(&names.0, &names.1);
        job.log(format!("$ {shown}"));
        job.log(format!("Writing {}", target.display()));
        let executed = self.run_command(job, &command, Some(&names)).await;
        match executed {
            Ok(()) => {
                if !partial.exists() {
                    return JobOutcome::Failed(config_error(format!(
                        "{} produced no output",
                        endpoint.driver
                    )));
                }
                if let Err(e) = clear_target(target, opts.format.is_directory()).await {
                    remove_path(&partial).await;
                    return JobOutcome::Failed(io_error("replace the dump's target", &e));
                }
                if let Err(e) = tokio::fs::rename(&partial, target).await {
                    remove_path(&partial).await;
                    return JobOutcome::Failed(io_error("move the dump into place", &e));
                }
                job.log(format!("Dump written to {}", target.display()));
                JobOutcome::Dumped {
                    path: target.to_path_buf(),
                }
            }
            Err(ToolEnd::Cancelled) => {
                remove_path(&partial).await;
                JobOutcome::Cancelled
            }
            Err(end) => {
                remove_path(&partial).await;
                self.ended(job, &endpoint.driver, ToolJob::Dump, end)
            }
        }
    }

    /// The outcome of a tool that did not succeed: a non-zero exit becomes the Tool
    /// diagnosis of the Job's log, when the log shows an error.
    fn ended(&self, job: &JobControl, driver: &str, kind: ToolJob, end: ToolEnd) -> JobOutcome {
        match end {
            ToolEnd::Cancelled => JobOutcome::Cancelled,
            ToolEnd::Failed(e) => JobOutcome::Failed(e),
            ToolEnd::Exited(e) => {
                let log = self.jobs.state(job.id).map(|s| s.log).unwrap_or_default();
                match diagnose_tool_failure(driver, kind, &log) {
                    Some(diagnosis) => {
                        let mut error = config_error(diagnosis.message);
                        error.hint = diagnosis.hint;
                        JobOutcome::Failed(error)
                    }
                    None => JobOutcome::Failed(e),
                }
            }
        }
    }

    async fn restore(
        &self,
        job: &JobControl,
        endpoint: &Endpoint,
        input: &Path,
        opts: &RestoreOptions,
        temp_dir: &Path,
    ) -> JobOutcome {
        if opts.schema_only && opts.data_only {
            return JobOutcome::Failed(config_error(
                "Schema only and data only cannot both be selected",
            ));
        }
        if !input.exists() {
            return JobOutcome::Failed(config_error(format!("{} does not exist", input.display())));
        }
        let info = match probe_archive(input.to_path_buf()).await {
            Ok(info) => info,
            Err(e) => return JobOutcome::Failed(io_error("read the backup", &e)),
        };
        job.log(format!("Detected: {}", info.describe()));
        if endpoint.driver == "sqlite"
            && info.kind == ArchiveKind::SqliteDatabase
            && !info.compressed
        {
            return self.sqlite_restore(job, endpoint, input).await;
        }
        let input = RestoreInput {
            path: input,
            kind: info.kind,
            compressed: info.compressed,
        };
        let kind = ToolJob::Restore(info.kind);
        let mut conn = endpoint.conn.clone();
        let mut opts = opts.clone();
        if endpoint.driver == "mysql" {
            let client = mysql_client(&opts.executable, mysql_client_programs(conn.mariadb)).await;
            conn.mariadb_client = client.mariadb;
            opts.executable = client.executable;
        }
        let opts = &opts;
        let command = match restore_command(&endpoint.driver, &conn, opts, &input, temp_dir) {
            Ok(command) => command,
            Err(e) => return JobOutcome::Failed(config_error(e.to_string())),
        };
        if let Some(prepare) =
            prepare_restore_command(&endpoint.driver, &conn, opts, &input, temp_dir)
        {
            job.log(format!("$ {}", prepare.display()));
            job.log(format!("Recreating {}", endpoint.conn.database));
            if let Err(end) = self.run_command(job, &prepare, None).await {
                return self.ended(job, &endpoint.driver, kind, end);
            }
        }
        if let Some(list) = archive_list_command(opts, &input) {
            // Best effort: without a total the restore still reports its items.
            if let Ok(listing) = capture_output(&list).await {
                job.set_total(count_archive_entries(&listing));
            }
        }
        job.log(format!("$ {}", command.display()));
        job.log(format!("Restoring from {}", input.path.display()));
        match self.run_command(job, &command, None).await {
            Ok(()) => {
                job.log("Restore complete");
                JobOutcome::Restored {
                    path: input.path.to_path_buf(),
                }
            }
            Err(end) => self.ended(job, &endpoint.driver, kind, end),
        }
    }

    /// Copies the SQLite file with the online backup API, while the database stays in use,
    /// into `partial` and then over `target`.
    async fn sqlite_backup(
        &self,
        job: &JobControl,
        endpoint: &Endpoint,
        target: &Path,
        partial: &Path,
    ) -> JobOutcome {
        let Some(db) = endpoint.conn.path.clone() else {
            return JobOutcome::Failed(config_error("The SQLite connection has no database file"));
        };
        job.log(format!("Backing up {} (online backup API)", db.display()));
        let ran = self.sqlite_copy(job, db, partial.to_path_buf()).await;
        match ran {
            Ok(()) => {
                if let Err(e) = clear_target(target, false).await {
                    remove_path(partial).await;
                    return JobOutcome::Failed(io_error("replace the dump's target", &e));
                }
                if let Err(e) = tokio::fs::rename(partial, target).await {
                    remove_path(partial).await;
                    return JobOutcome::Failed(io_error("move the dump into place", &e));
                }
                job.log(format!("Dump written to {}", target.display()));
                JobOutcome::Dumped {
                    path: target.to_path_buf(),
                }
            }
            Err(ToolEnd::Cancelled) => {
                remove_path(partial).await;
                JobOutcome::Cancelled
            }
            Err(ToolEnd::Failed(e) | ToolEnd::Exited(e)) => {
                remove_path(partial).await;
                JobOutcome::Failed(e)
            }
        }
    }

    /// Runs [`copy_sqlite`] on a blocking thread, repainting while it progresses.
    async fn sqlite_copy(
        &self,
        job: &JobControl,
        src: PathBuf,
        dst: PathBuf,
    ) -> Result<(), ToolEnd> {
        let worker = {
            let job = job.clone();
            tokio::task::spawn_blocking(move || copy_sqlite(&job, &src, &dst))
        };
        tokio::pin!(worker);
        let mut ticker = tokio::time::interval(CANCEL_TICK);
        loop {
            tokio::select! {
                done = &mut worker => {
                    self.repaint();
                    return done.unwrap_or_else(|e| {
                        Err(ToolEnd::Failed(config_error(format!("The backup stopped: {e}"))))
                    });
                }
                _ = ticker.tick() => self.repaint(),
            }
        }
    }

    /// Copies a SQLite database file over the connection's file with the online backup API.
    async fn sqlite_restore(
        &self,
        job: &JobControl,
        endpoint: &Endpoint,
        input: &Path,
    ) -> JobOutcome {
        let Some(db) = endpoint.conn.path.clone() else {
            return JobOutcome::Failed(config_error("The SQLite connection has no database file"));
        };
        if input == db {
            return JobOutcome::Failed(config_error(
                "The archive is the connection's own database file",
            ));
        }
        job.log(format!("Restoring {} (online backup API)", input.display()));
        match self.sqlite_copy(job, input.to_path_buf(), db).await {
            Ok(()) => {
                job.log("Restore complete");
                JobOutcome::Restored {
                    path: input.to_path_buf(),
                }
            }
            Err(ToolEnd::Cancelled) => JobOutcome::Cancelled,
            Err(ToolEnd::Failed(e) | ToolEnd::Exited(e)) => JobOutcome::Failed(e),
        }
    }

    /// The connection's values for its native tool, through the SSH tunnel when it has one.
    async fn tool_endpoint(&self, conn: &str, database: &str) -> Result<Endpoint, DriverError> {
        let entry = {
            let inner = self.inner.lock();
            inner.tool_conn(conn).ok_or_else(not_connected)?
        };
        let secrets = match entry.resolved.clone() {
            Some(secrets) => secrets,
            None => {
                self.connect_secrets(&entry.cfg, &entry.manifest, entry.given.clone())
                    .await
            }
        };
        let (via, tunnel) = self
            .tunnel_for(&entry.cfg, &secrets, &entry.manifest, &entry.tunnel)
            .await?;
        let manifest = &entry.manifest;
        let dialed_host = via
            .value(manifest, "host")
            .unwrap_or("localhost")
            .trim()
            .to_string();
        // Through a tunnel the tool dials 127.0.0.1 but TLS must still verify the host the
        // user named; libpq takes the two separately (`--host` and `--hostaddr`).
        let (host, host_addr) = if tunnel.is_some() && entry.cfg.driver == "postgres" {
            let named = entry
                .cfg
                .value(manifest, "host")
                .unwrap_or(&dialed_host)
                .trim()
                .to_string();
            (named, Some(dialed_host))
        } else {
            (dialed_host, None)
        };
        let port = via
            .value(manifest, "port")
            .and_then(|p| p.trim().parse().ok())
            .or(manifest.default_port)
            .unwrap_or(0);
        let field = |key: &str| {
            via.value(manifest, key)
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_string)
        };
        let conn = ToolConnection {
            host,
            host_addr,
            port,
            user: field("user"),
            database: database.to_string(),
            password: secrets.0.get("password").cloned(),
            mariadb: entry.product == "MariaDB",
            mariadb_client: false,
            ssl_mode: field("ssl_mode").or_else(|| field("tls")),
            ssl_ca: field("ssl_root_cert")
                .or_else(|| field("ssl_ca"))
                .or_else(|| field("tls_ca")),
            ssl_cert: field("ssl_cert"),
            ssl_key: field("ssl_key"),
            path: field("path").map(PathBuf::from),
            auth_source: field("auth_source"),
            replica_set: field("replica_set"),
            direct_connection: field("direct_connection").as_deref() != Some("false"),
        };
        Ok(Endpoint {
            driver: entry.cfg.driver.clone(),
            conn,
            _tunnel: tunnel,
        })
    }

    /// Runs an external command, streaming its output into the job's log and killing it
    /// when the job is cancelled. `names` is a path of the command and the one the log shows
    /// instead (a partial file and its target).
    async fn run_command(
        &self,
        job: &JobControl,
        command: &ToolCommand,
        names: Option<&(String, String)>,
    ) -> Result<(), ToolEnd> {
        let said = |text: String| match names {
            Some((from, to)) => text.replace(from, to),
            None => text,
        };
        let (program, version) = resolve_tool(&command.program).await?;
        job.log(match &version {
            Some(version) => format!("Using {} ({version})", program.display()),
            None => format!("Using {}", program.display()),
        });
        write_tool_files(command)?;
        let mut child = Command::new(&program);
        child
            .kill_on_drop(true)
            .args(&command.args)
            .stdin(if command.stdin.is_some() {
                std::process::Stdio::piped()
            } else {
                std::process::Stdio::null()
            })
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        english_messages(&mut child);
        child.envs(command.env.iter().map(|(k, v)| (k, v)));
        // Its own process group, so a cancel takes the tool's children down with it.
        #[cfg(unix)]
        child.process_group(0);
        let mut child = child.spawn().map_err(|e| {
            ToolEnd::Failed(if e.kind() == io::ErrorKind::NotFound {
                missing_tool(&program)
            } else {
                io_error("start the tool", &e)
            })
        })?;

        // Bytes read from the file streamed to standard input, against its size.
        let fed = Arc::new(AtomicU64::new(0));
        if let Some(input) = &command.stdin {
            if let Ok(meta) = tokio::fs::metadata(&input.path).await {
                job.set_total(meta.len());
            }
            let stdin = child.stdin.take().expect("piped stdin");
            tokio::spawn(feed_stdin(input.clone(), stdin, fed.clone(), job.clone()));
        }

        let (tx, mut rx) = mpsc::channel::<OutputLine>(LOG_CHANNEL);
        let bytes = Arc::new(AtomicU64::new(0));
        let mut stdout_task = None;
        if let Some(stdout) = child.stdout.take() {
            if let Some(target) = &command.stdout_file {
                if let Some(parent) = target.parent()
                    && !parent.as_os_str().is_empty()
                    && let Err(e) = tokio::fs::create_dir_all(parent).await
                {
                    let _ = child.kill().await;
                    return Err(ToolEnd::Failed(io_error(
                        "create the tool's output directory",
                        &e,
                    )));
                }
                match tokio::fs::File::create(target).await {
                    Ok(mut file) => {
                        let bytes = bytes.clone();
                        stdout_task = Some(tokio::spawn(async move {
                            let mut buf = vec![0u8; 64 * 1024];
                            let mut reader = stdout;
                            loop {
                                let n = reader.read(&mut buf).await?;
                                if n == 0 {
                                    break;
                                }
                                file.write_all(&buf[..n]).await?;
                                bytes.fetch_add(n as u64, Ordering::Relaxed);
                            }
                            file.flush().await
                        }));
                    }
                    Err(e) => {
                        let _ = child.kill().await;
                        return Err(ToolEnd::Failed(io_error(
                            "create the tool's output file",
                            &e,
                        )));
                    }
                }
            } else {
                let tx = tx.clone();
                tokio::spawn(async move {
                    read_lines(stdout, tx).await;
                });
            }
        }
        if let Some(stderr) = child.stderr.take() {
            let tx = tx.clone();
            tokio::spawn(async move {
                read_lines(stderr, tx).await;
            });
        }
        drop(tx);

        let mut ticker = tokio::time::interval(CANCEL_TICK);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut lines = 0u64;
        // Lines that count as progress: every line, or pg_restore's item lines.
        let counts = |line: &str| !command.counts_restore_items || is_restore_item_line(line);
        let measured = |bytes: &AtomicU64| {
            if command.stdin.is_some() {
                fed.load(Ordering::Relaxed)
            } else if command.stdout_file.is_some() {
                bytes.load(Ordering::Relaxed)
            } else {
                output_bytes(&command.args)
            }
        };
        loop {
            tokio::select! {
                status = child.wait() => {
                    let status = match status {
                        Ok(status) => status,
                        Err(e) => return Err(ToolEnd::Failed(io_error("wait for the tool", &e))),
                    };
                    while let Some(line) = rx.recv().await {
                        lines += u64::from(counts(&line.text));
                        job.log(said(line.text));
                    }
                    if let Some(task) = stdout_task.take()
                        && let Ok(Err(e)) = task.await
                    {
                        return Err(ToolEnd::Failed(io_error(
                            "write the tool's output",
                            &e,
                        )));
                    }
                    job.progress(JobProgress { rows: lines, bytes: measured(&bytes) });
                    self.repaint();
                    return if status.success() {
                        Ok(())
                    } else {
                        let code = status
                            .code()
                            .map_or_else(|| "a signal".to_string(), |c| format!("code {c}"));
                        Err(ToolEnd::Exited(config_error(format!(
                            "The tool exited with {code}; see the log for its output"
                        ))))
                    };
                }
                Some(line) = rx.recv() => {
                    lines += u64::from(counts(&line.text));
                    job.log(said(line.text));
                    job.progress(JobProgress { rows: lines, bytes: measured(&bytes) });
                    self.repaint();
                }
                _ = ticker.tick() => {
                    if job.is_cancelled() {
                        kill_group(&mut child);
                        let _ = child.wait().await;
                        if let Some(task) = stdout_task.take() {
                            task.abort();
                        }
                        return Err(ToolEnd::Cancelled);
                    }
                    job.progress(JobProgress { rows: lines, bytes: measured(&bytes) });
                    self.repaint();
                }
            }
        }
    }
}

/// Kills the tool and every process in its group.
fn kill_group(child: &mut tokio::process::Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        // SAFETY: killpg only signals; the group id is the child's own (process_group(0)).
        unsafe {
            libc::killpg(pid as libc::pid_t, libc::SIGKILL);
        }
    }
    let _ = child.start_kill();
}

/// Pages copied per backup step; between steps the job's cancel flag is checked.
const BACKUP_PAGES_PER_STEP: std::os::raw::c_int = 128;

/// SQLite's online backup API: copies `src` into `dst`, reporting pages copied against the
/// total, stopping between steps when the job is cancelled. Readers and writers of either
/// file keep working; SQLite restarts the copy when a writer touches the source.
fn copy_sqlite(job: &JobControl, src: &Path, dst: &Path) -> Result<(), ToolEnd> {
    use rusqlite::backup::{Backup, StepResult};
    use rusqlite::{Connection, OpenFlags};
    let fail = |what: &str, e: rusqlite::Error| {
        ToolEnd::Failed(DriverError::new(ErrorKind::Other, format!("{what}: {e}")))
    };
    let source = Connection::open_with_flags(src, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| fail("Could not open the source database", e))?;
    let mut target =
        Connection::open(dst).map_err(|e| fail("Could not open the target database", e))?;
    let backup =
        Backup::new(&source, &mut target).map_err(|e| fail("Could not start the backup", e))?;
    loop {
        if job.is_cancelled() {
            return Err(ToolEnd::Cancelled);
        }
        let result = backup
            .step(BACKUP_PAGES_PER_STEP)
            .map_err(|e| fail("The backup failed", e))?;
        let progress = backup.progress();
        let total = progress.pagecount.max(0) as u64;
        job.set_total(total);
        job.progress(JobProgress {
            rows: total.saturating_sub(progress.remaining.max(0) as u64),
            bytes: 0,
        });
        match result {
            StepResult::Done => return Ok(()),
            StepResult::More => {}
            // The other side is busy: wait and retry.
            StepResult::Busy | StepResult::Locked => std::thread::sleep(CANCEL_TICK),
            _ => {}
        }
    }
}

/// How a child process ended, from [`Shared::run_command`]'s point of view.
enum ToolEnd {
    Cancelled,
    /// It could not run.
    Failed(DriverError),
    /// It ran and exited with a failure; its log tells why.
    Exited(DriverError),
}

/// The bytes written so far, from a tool's `--result-file`/`--file` argument.
fn output_bytes(args: &[String]) -> u64 {
    for (i, arg) in args.iter().enumerate() {
        let path = if let Some(path) = arg.strip_prefix("--file=") {
            Some(path)
        } else if let Some(path) = arg.strip_prefix("--result-file=") {
            Some(path)
        } else if let Some(path) = arg
            .strip_prefix("--archive=")
            .or_else(|| arg.strip_prefix("--out="))
        {
            Some(path)
        } else if arg == "--file" || arg == "--result-file" {
            args.get(i + 1).map(String::as_str)
        } else if let Some(path) = arg
            .strip_prefix(".backup '")
            .and_then(|rest| rest.strip_suffix('\''))
        {
            return path_bytes(Path::new(&path.replace("''", "'")));
        } else {
            None
        };
        if let Some(path) = path {
            return path_bytes(Path::new(path));
        }
    }
    0
}

fn path_bytes(path: &Path) -> u64 {
    let Ok(meta) = std::fs::metadata(path) else {
        return 0;
    };
    if meta.is_file() {
        return meta.len();
    }
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| path_bytes(&entry.path()))
        .sum()
}

async fn read_lines<R>(reader: R, tx: mpsc::Sender<OutputLine>)
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut lines = tokio::io::BufReader::new(reader).lines();
    while let Ok(Some(text)) = lines.next_line().await {
        if tx.send(OutputLine { text }).await.is_err() {
            break;
        }
    }
}

fn write_tool_files(command: &ToolCommand) -> Result<(), ToolEnd> {
    for file in &command.files {
        if let Some(parent) = file.path.parent()
            && !parent.as_os_str().is_empty()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            return Err(ToolEnd::Failed(io_error(
                "create the tool's temporary directory",
                &e,
            )));
        }
        std::fs::write(&file.path, &file.content)
            .map_err(|e| ToolEnd::Failed(io_error("write the tool's temporary file", &e)))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&file.path, std::fs::Permissions::from_mode(0o600));
        }
    }
    Ok(())
}

/// How long a program may take to answer `--version` or `--help`.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// The program to run and, for a PostgreSQL program, its version line. An explicit path is
/// used as it is; a bare name is searched (PATH, then the usual install locations), and for
/// PostgreSQL the newest installed version wins, since a newer client reads older servers
/// and archives while an older one refuses newer ones.
async fn resolve_tool(program: &Path) -> Result<(PathBuf, Option<String>), ToolEnd> {
    let name = program.to_string_lossy().into_owned();
    if program.components().count() > 1 || program.is_absolute() {
        return if program.is_file() {
            let version = if is_postgres_tool(program) {
                tool_version(program).await
            } else {
                None
            };
            Ok((program.to_path_buf(), version))
        } else {
            Err(ToolEnd::Failed(config_error(format!(
                "{} does not exist",
                program.display()
            ))))
        };
    }
    let candidates = tool_candidates(&name);
    let Some(first) = candidates.first().cloned() else {
        return Err(ToolEnd::Failed(missing_tool(program)));
    };
    if !is_postgres_tool(program) {
        return Ok((first, None));
    }
    Ok(newest_tool(candidates)
        .await
        .map_or((first, None), |(path, line)| (path, Some(line))))
}

/// The candidate with the newest `--version`, with its version line; equal versions keep
/// the search order. `None` when no candidate answers with a version.
async fn newest_tool(candidates: Vec<PathBuf>) -> Option<(PathBuf, String)> {
    let mut best: Option<(Vec<u32>, PathBuf, String)> = None;
    for candidate in candidates {
        let Some(line) = tool_version(&candidate).await else {
            continue;
        };
        let Some(version) = parse_tool_version(&line) else {
            continue;
        };
        if best.as_ref().is_none_or(|(newest, _, _)| version > *newest) {
            best = Some((version, candidate, line));
        }
    }
    best.map(|(_, path, line)| (path, line))
}

fn is_postgres_tool(program: &Path) -> bool {
    let stem = program
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    matches!(stem.as_str(), "pg_dump" | "pg_restore" | "psql")
}

/// What a program prints for `--version` or `--help`, cached by path and modification time
/// so each installed program is asked once. One that did not answer is asked again: it may
/// have been a slow start.
async fn program_answer(program: &Path, arg: &'static str) -> Option<String> {
    type Answers = parking_lot::Mutex<
        std::collections::HashMap<(PathBuf, Option<std::time::SystemTime>, &'static str), String>,
    >;
    static ANSWERS: std::sync::OnceLock<Answers> = std::sync::OnceLock::new();
    let modified = std::fs::metadata(program).and_then(|m| m.modified()).ok();
    let key = (program.to_path_buf(), modified, arg);
    let answers = ANSWERS.get_or_init(Default::default);
    if let Some(answer) = answers.lock().get(&key) {
        return Some(answer.clone());
    }
    let mut command = Command::new(program);
    command
        .arg(arg)
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    english_messages(&mut command);
    let Ok(Ok(output)) = tokio::time::timeout(PROBE_TIMEOUT, command.output()).await else {
        return None;
    };
    let answer = String::from_utf8_lossy(&output.stdout).into_owned();
    if output.status.success() {
        answers.lock().insert(key, answer.clone());
    }
    Some(answer)
}

/// The first line of a program's `--version` answer.
async fn tool_version(program: &Path) -> Option<String> {
    let answer = program_answer(program, "--version").await?;
    let line = answer.lines().next()?.trim();
    (!line.is_empty()).then(|| line.to_string())
}

/// The MySQL client program a job runs.
struct MysqlClient {
    executable: String,
    /// It is MariaDB's: it takes other TLS options.
    mariadb: bool,
}

/// The program at `explicit`, else the first of `programs` that is installed, else the
/// first one, whose absence the run reports.
async fn mysql_client(explicit: &str, programs: [&'static str; 2]) -> MysqlClient {
    let explicit = explicit.trim();
    let executable = if explicit.is_empty() {
        programs
            .into_iter()
            .find(|name| !tool_candidates(name).is_empty())
            .unwrap_or(programs[0])
            .to_string()
    } else {
        explicit.to_string()
    };
    let mariadb = match resolve_tool(Path::new(&executable)).await {
        Ok((program, _)) => tool_version(&program)
            .await
            .is_some_and(|line| line.contains("MariaDB")),
        Err(_) => false,
    };
    MysqlClient {
        executable,
        mariadb,
    }
}

/// What the `mysqldump` a dump will use supports.
async fn mysqldump_features(executable: &str) -> ToolFeatures {
    let program = if executable.trim().is_empty() {
        PathBuf::from("mysqldump")
    } else {
        PathBuf::from(executable.trim())
    };
    let Ok((program, _)) = resolve_tool(&program).await else {
        return ToolFeatures::default();
    };
    match program_answer(&program, "--help").await {
        Some(help) => ToolFeatures::from_mysqldump_help(&help),
        None => ToolFeatures::default(),
    }
}

/// Client messages in English, so the Tool diagnosis can read them; an inherited
/// `LC_ALL` would override that, so its value moves to `LC_CTYPE` and keeps the encoding.
fn english_messages(command: &mut Command) {
    if let Ok(all) = std::env::var("LC_ALL")
        && !all.is_empty()
    {
        command.env("LC_CTYPE", all);
    }
    command.env_remove("LC_ALL").env("LC_MESSAGES", "C");
}

/// Every installed copy of `name`, in search order: PATH, then the usual install locations.
pub(crate) fn tool_candidates(name: &str) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    dirs.extend(known_tool_dirs());
    let mut found: Vec<PathBuf> = Vec::new();
    for dir in dirs {
        if let Some(candidate) = in_dir(&dir, name) {
            let real = std::fs::canonicalize(&candidate).unwrap_or_else(|_| candidate.clone());
            let seen = found
                .iter()
                .any(|f| std::fs::canonicalize(f).unwrap_or_else(|_| f.clone()) == real);
            if !seen {
                found.push(candidate);
            }
        }
    }
    found
}

fn in_dir(dir: &Path, name: &str) -> Option<PathBuf> {
    let candidate = dir.join(name);
    if candidate.is_file() {
        return Some(candidate);
    }
    #[cfg(windows)]
    for extension in ["exe", "cmd", "bat"] {
        let candidate = dir.join(format!("{name}.{extension}"));
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn known_tool_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/usr/bin"),
        PathBuf::from("/bin"),
        PathBuf::from("/opt/homebrew/opt/libpq/bin"),
        PathBuf::from("/usr/local/opt/libpq/bin"),
        PathBuf::from("/opt/homebrew/opt/mysql-client/bin"),
        PathBuf::from("/usr/local/opt/mysql-client/bin"),
        PathBuf::from("/opt/homebrew/opt/mariadb/bin"),
        PathBuf::from("/usr/local/opt/mariadb/bin"),
        PathBuf::from("/Applications/Postgres.app/Contents/Versions/latest/bin"),
    ];
    // Versioned installs, newest first: Postgres.app, Homebrew kegs, Linux packages.
    dirs.extend(versioned_dirs(
        Path::new("/Applications/Postgres.app/Contents/Versions"),
        "",
        "bin",
    ));
    for root in ["/opt/homebrew/opt", "/usr/local/opt"] {
        dirs.extend(versioned_dirs(Path::new(root), "postgresql@", "bin"));
        dirs.extend(versioned_dirs(Path::new(root), "mysql-client@", "bin"));
        dirs.extend(versioned_dirs(Path::new(root), "mariadb@", "bin"));
    }
    dirs.extend(versioned_dirs(Path::new("/usr/lib/postgresql"), "", "bin"));
    dirs.extend(versioned_dirs(Path::new("/usr"), "pgsql-", "bin"));
    #[cfg(windows)]
    for root in [r"C:\Program Files\PostgreSQL", r"C:\Program Files\MySQL"] {
        dirs.extend(versioned_dirs(Path::new(root), "", "bin"));
    }
    dirs
}

/// The `bin` folders of `root/<prefix><version>`, newest version first, compared as
/// numbers so 17 comes before 9.6.
fn versioned_dirs(root: &Path, prefix: &str, bin: &str) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut found: Vec<(Vec<u32>, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let version = parse_tool_version(name.strip_prefix(prefix)?)?;
            let dir = entry.path().join(bin);
            dir.is_dir().then_some((version, dir))
        })
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().map(|(_, dir)| dir).collect()
}

/// Runs a short command and returns its standard output (`pg_restore --list`).
async fn capture_output(command: &ToolCommand) -> Result<String, ToolEnd> {
    let (program, _) = resolve_tool(&command.program).await?;
    let mut child = Command::new(&program);
    child
        .args(&command.args)
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    english_messages(&mut child);
    match tokio::time::timeout(Duration::from_secs(60), child.output()).await {
        Ok(Ok(output)) if output.status.success() => {
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        }
        Ok(Ok(_)) => Err(ToolEnd::Failed(config_error("the listing failed"))),
        Ok(Err(e)) => Err(ToolEnd::Failed(io_error("list the archive", &e))),
        Err(_) => Err(ToolEnd::Failed(config_error("the listing timed out"))),
    }
}

/// The Archive info of a file or directory to restore, read on a blocking thread.
pub(crate) async fn probe_archive(path: PathBuf) -> io::Result<ArchiveInfo> {
    tokio::task::spawn_blocking(move || probe_archive_blocking(&path))
        .await
        .map_err(io::Error::other)?
}

fn probe_archive_blocking(path: &Path) -> io::Result<ArchiveInfo> {
    use std::io::Read;
    let meta = std::fs::metadata(path)?;
    if meta.is_dir() {
        if path.join("toc.dat").is_file() {
            return Ok(directory_archive_info(ArchiveKind::PgDirectory, false));
        }
        return mongo_directory(path).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "the directory holds neither a PostgreSQL archive (toc.dat) nor MongoDB \
                 BSON files",
            )
        });
    }
    let read_start = |reader: &mut dyn Read| -> io::Result<Vec<u8>> {
        let mut buf = Vec::with_capacity(ARCHIVE_SNIFF_BYTES);
        reader
            .take(ARCHIVE_SNIFF_BYTES as u64)
            .read_to_end(&mut buf)?;
        Ok(buf)
    };
    let start = read_start(&mut std::fs::File::open(path)?)?;
    if is_gzip(&start) {
        let mut decoder = flate2::read::MultiGzDecoder::new(std::fs::File::open(path)?);
        let inner = read_start(&mut decoder)?;
        return Ok(archive_info(&inner, true, meta.len()));
    }
    Ok(archive_info(&start, false, meta.len()))
}

/// A `mongodump --out` directory: `.bson` files directly (one database's folder) or in
/// one level of database folders; compressed when they are `.bson.gz`.
fn mongo_directory(path: &Path) -> Option<ArchiveInfo> {
    let bson_in = |dir: &Path| -> Option<bool> {
        let mut found = None;
        for entry in std::fs::read_dir(dir).ok()?.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(".bson.gz") {
                return Some(true);
            }
            if name.ends_with(".bson") {
                found = Some(false);
            }
        }
        found
    };
    if let Some(compressed) = bson_in(path) {
        return Some(directory_archive_info(
            ArchiveKind::MongoDatabaseDirectory,
            compressed,
        ));
    }
    let mut found = None;
    for entry in std::fs::read_dir(path).ok()?.flatten() {
        if entry.path().is_dir()
            && let Some(compressed) = bson_in(&entry.path())
        {
            found = Some(found.unwrap_or(false) || compressed);
        }
    }
    found.map(|compressed| directory_archive_info(ArchiveKind::MongoDirectory, compressed))
}

/// Streams `input` into a tool's standard input: decompressed when gzip, filtered line by
/// line, counting the bytes read from disk in `fed`. A tool that stops reading (it failed
/// and exited) ends the stream quietly; its own output says why.
async fn feed_stdin(
    input: ToolInput,
    mut stdin: tokio::process::ChildStdin,
    fed: Arc<AtomicU64>,
    job: JobControl,
) {
    const CHUNK: usize = 256 * 1024;
    let (tx, mut rx) = mpsc::channel::<io::Result<Vec<u8>>>(4);
    let path = input.path.clone();
    let reader = tokio::task::spawn_blocking(move || {
        use std::io::BufRead;
        let file = match std::fs::File::open(&input.path) {
            Ok(file) => file,
            Err(e) => {
                let _ = tx.blocking_send(Err(e));
                return;
            }
        };
        let counted = CountingReader {
            inner: file,
            count: fed,
        };
        let mut lines: Box<dyn BufRead> = if input.gzip {
            Box::new(std::io::BufReader::with_capacity(
                CHUNK,
                flate2::read::MultiGzDecoder::new(counted),
            ))
        } else {
            Box::new(std::io::BufReader::with_capacity(CHUNK, counted))
        };
        let mut run = input.filter.start();
        let mut line = Vec::new();
        let mut out = Vec::with_capacity(CHUNK);
        loop {
            line.clear();
            match lines.read_until(b'\n', &mut line) {
                Ok(0) => break,
                Ok(_) => {
                    if let Some(kept) = run.apply(&line) {
                        out.extend_from_slice(&kept);
                    }
                    if out.len() >= CHUNK
                        && tx
                            .blocking_send(Ok(std::mem::replace(
                                &mut out,
                                Vec::with_capacity(CHUNK),
                            )))
                            .is_err()
                    {
                        return;
                    }
                }
                Err(e) => {
                    let _ = tx.blocking_send(Err(e));
                    return;
                }
            }
        }
        if !out.is_empty() {
            let _ = tx.blocking_send(Ok(out));
        }
    });
    let mut failed = None;
    while let Some(chunk) = rx.recv().await {
        let written = match chunk {
            Ok(chunk) => stdin.write_all(&chunk).await,
            Err(e) => Err(e),
        };
        if let Err(e) = written {
            failed = Some(e);
            break;
        }
    }
    drop(rx);
    let _ = reader.await;
    match failed {
        None => {
            let _ = stdin.shutdown().await;
        }
        Some(e) if e.kind() == io::ErrorKind::BrokenPipe => {}
        Some(e) => job.log(format!("Could not feed {}: {e}", path.display())),
    }
}

/// A reader that counts the bytes it reads.
struct CountingReader<R> {
    inner: R,
    count: Arc<AtomicU64>,
}

impl<R: std::io::Read> std::io::Read for CountingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.count.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

fn partial_path(target: &Path) -> PathBuf {
    let name = target
        .file_name()
        .map_or_else(|| "dump".into(), |n| n.to_string_lossy().into_owned());
    target.with_file_name(format!(".{name}.sqlr-partial"))
}

/// Removes a partial dump (a file, or the directory PostgreSQL's directory format made).
async fn remove_path(path: &Path) {
    let Ok(meta) = tokio::fs::symlink_metadata(path).await else {
        return;
    };
    if meta.is_dir() {
        let _ = tokio::fs::remove_dir_all(path).await;
    } else {
        let _ = tokio::fs::remove_file(path).await;
    }
}

/// Removes the target of a finished dump: only an empty directory for the directory
/// format, only a file for every other format. The pre-flight check refuses anything else.
async fn clear_target(target: &Path, directory: bool) -> io::Result<()> {
    let Ok(meta) = tokio::fs::symlink_metadata(target).await else {
        return Ok(());
    };
    if directory {
        if meta.is_dir() {
            tokio::fs::remove_dir(target).await?;
        }
    } else if !meta.is_dir() {
        tokio::fs::remove_file(target).await?;
    }
    Ok(())
}

fn config_error(message: impl Into<String>) -> DriverError {
    DriverError::new(ErrorKind::Other, message)
}

fn io_error(what: &str, e: &io::Error) -> DriverError {
    DriverError::new(ErrorKind::Other, format!("Could not {what}: {e}"))
}

fn missing_tool(program: &Path) -> DriverError {
    let name = program.file_name().map_or_else(
        || program.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    let hint = match name.as_str() {
        "pg_dump" | "pg_restore" | "psql" => {
            "Install the PostgreSQL client tools (macOS: brew install libpq or Postgres.app; \
             Debian/Ubuntu: apt install postgresql-client) or give the executable's path in \
             the dialog."
        }
        "mysqldump" | "mysql" => {
            "Install the MySQL client tools (macOS: brew install mysql-client; \
             Debian/Ubuntu: apt install mysql-client) or give the executable's path in the \
             dialog."
        }
        "mariadb-dump" | "mariadb" => {
            "Install MariaDB's client tools (macOS: brew install mariadb; Debian/Ubuntu: apt \
             install mariadb-client) or give the executable's path in the dialog."
        }
        "sqlite3" => "Install the sqlite3 command-line tool or give its path in the dialog.",
        "mongodump" | "mongorestore" => {
            "Install the MongoDB Database Tools (macOS: brew install \
             mongodb-database-tools; Debian/Ubuntu: the mongodb-database-tools package) or \
             give the executable's path in the dialog."
        }
        _ => "Install the tool or give its path in the dialog.",
    };
    DriverError::new(ErrorKind::Other, format!("{name} was not found. {hint}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn fake_version(dir: &Path, name: &str, answer: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\necho '{answer}'\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_newest_postgres_client_wins_and_ties_keep_the_search_order() {
        let dir = tempfile::tempdir().unwrap();
        let old = fake_version(dir.path(), "old", "pg_dump (PostgreSQL) 9.6.24");
        let new = fake_version(dir.path(), "new", "pg_dump (PostgreSQL) 17.2");
        let same = fake_version(dir.path(), "same", "pg_dump (PostgreSQL) 17.2");
        let broken = fake_version(dir.path(), "broken", "not a version");
        let (path, line) = newest_tool(vec![old, broken, new.clone(), same])
            .await
            .unwrap();
        assert_eq!(path, new);
        assert_eq!(line, "pg_dump (PostgreSQL) 17.2");
        let lone = fake_version(dir.path(), "lone", "nothing");
        assert_eq!(newest_tool(vec![lone]).await, None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_program_that_did_not_answer_is_asked_again() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("mariadb");
        let ready = dir.path().join("ready");
        let script = format!(
            "#!/bin/sh\n[ -e '{}' ] || exit 1\necho 'mariadb from 11.4.14-MariaDB'\n",
            ready.display()
        );
        std::fs::write(&program, script).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = program.display().to_string();
        assert!(!mysql_client(&path, ["mysql", "mariadb"]).await.mariadb);
        std::fs::write(&ready, "").unwrap();
        assert!(mysql_client(&path, ["mysql", "mariadb"]).await.mariadb);
    }

    #[test]
    fn versioned_folders_are_ordered_as_numbers() {
        let root = tempfile::tempdir().unwrap();
        for name in [
            "postgresql@9.6",
            "postgresql@17",
            "postgresql@16",
            "other",
            "postgresql@x",
        ] {
            std::fs::create_dir_all(root.path().join(name).join("bin")).unwrap();
        }
        let dirs = versioned_dirs(root.path(), "postgresql@", "bin");
        let names: Vec<String> = dirs
            .iter()
            .map(|d| {
                d.parent()
                    .unwrap()
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(names, ["postgresql@17", "postgresql@16", "postgresql@9.6"]);
    }

    #[tokio::test]
    async fn a_gzip_custom_archive_is_detected_inside_its_compression() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.sql.gz");
        let mut gz = flate2::write::GzEncoder::new(
            std::fs::File::create(&path).unwrap(),
            flate2::Compression::default(),
        );
        gz.write_all(b"PGDMP\x01\x10\x00rest of the archive")
            .unwrap();
        gz.finish().unwrap();
        let info = probe_archive(path.clone()).await.unwrap();
        assert_eq!(info.kind, ArchiveKind::PgCustom);
        assert!(info.compressed);
        assert_eq!(info.size, std::fs::metadata(&path).unwrap().len());
    }

    #[tokio::test]
    async fn a_mongodump_directory_is_recognised_at_both_levels() {
        let dir = tempfile::tempdir().unwrap();
        let shop = dir.path().join("shop");
        std::fs::create_dir(&shop).unwrap();
        std::fs::write(shop.join("items.bson.gz"), b"").unwrap();
        std::fs::write(shop.join("items.metadata.json.gz"), b"").unwrap();
        let root = probe_archive(dir.path().to_path_buf()).await.unwrap();
        assert_eq!(root.kind, ArchiveKind::MongoDirectory);
        assert!(root.compressed);
        std::fs::remove_file(shop.join("items.bson.gz")).unwrap();
        std::fs::write(shop.join("items.bson"), b"").unwrap();
        let database = probe_archive(shop).await.unwrap();
        assert_eq!(database.kind, ArchiveKind::MongoDatabaseDirectory);
        assert!(!database.compressed);
    }

    #[tokio::test]
    async fn a_directory_is_an_archive_only_with_its_table_of_contents() {
        let dir = tempfile::tempdir().unwrap();
        assert!(probe_archive(dir.path().to_path_buf()).await.is_err());
        std::fs::write(dir.path().join("toc.dat"), b"PGDMP").unwrap();
        let info = probe_archive(dir.path().to_path_buf()).await.unwrap();
        assert_eq!(info.kind, ArchiveKind::PgDirectory);
    }
}
