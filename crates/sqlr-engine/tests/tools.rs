//! Native dump and restore jobs (spec §8.5), against a stand-in `sqlite3` script so the
//! runner is covered without a real database.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use sqlr_core::{ConnectionProfile, DumpOptions, Secrets};
use sqlr_engine::{DriverRegistry, Engine, JobOutcome, JobState, SessionStatus};

const TIMEOUT: Duration = Duration::from_secs(10);

fn wait_until(timeout: Duration, mut cond: impl FnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if cond() {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn connected_sqlite(dir: &std::path::Path) -> (Engine, PathBuf) {
    let db = dir.join("app.db");
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch("CREATE TABLE t (x INTEGER); INSERT INTO t VALUES (1);")
        .unwrap();
    let mut drivers = DriverRegistry::default();
    drivers.register(sqlr_driver_sqlite::SqliteDriver::new());
    let engine = Engine::new(drivers, Arc::new(|| {}));
    let cfg = sqlr_core::ConnectionConfig {
        id: "s".into(),
        name: "sqlite".into(),
        driver: "sqlite".into(),
        group: None,
        color: None,
        values: [("path".to_string(), db.display().to_string())].into(),
        profile: None,
        save_secrets: true,
        agent_access: Default::default(),
    };
    engine.connect(cfg, Secrets::default(), ConnectionProfile::development());
    assert!(
        wait_until(TIMEOUT, || matches!(
            engine.session_status("s"),
            Some(SessionStatus::Connected(_))
        )),
        "sqlite did not connect"
    );
    (engine, db)
}

#[cfg(unix)]
fn fake_tool(dir: &std::path::Path, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("fake-sqlite3");
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[cfg(unix)]
fn wait_outcome(engine: &Engine, id: sqlr_engine::JobId) -> JobState {
    assert!(
        wait_until(TIMEOUT, || engine
            .job(id)
            .is_some_and(|j| j.outcome.is_some())),
        "job never finished"
    );
    engine.job(id).unwrap()
}

#[cfg(unix)]
#[test]
fn sqlite_dump_streams_stdout_to_the_target_and_logs_it() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, _) = connected_sqlite(dir.path());
    let tool = fake_tool(
        dir.path(),
        "echo '-- fake dump'; echo 'CREATE TABLE t (x);'",
    );
    let out = dir.path().join("app.sql");
    let options = DumpOptions {
        executable: tool.display().to_string(),
        ..Default::default()
    };
    let id = engine.run_dump("s", "main", options, out.clone());
    let state = wait_outcome(&engine, id);
    assert_eq!(
        state.outcome,
        Some(JobOutcome::Dumped { path: out.clone() })
    );
    let text = std::fs::read_to_string(&out).unwrap();
    assert!(text.contains("-- fake dump"), "{text}");
    assert!(text.contains("CREATE TABLE t"), "{text}");
    assert!(
        state.log.iter().any(|l| l.starts_with("$ ")),
        "the command line is shown: {:?}",
        state.log
    );
}

#[cfg(unix)]
#[test]
fn a_cancelled_dump_leaves_no_partial_file() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, _) = connected_sqlite(dir.path());
    let tool = fake_tool(dir.path(), "sleep 10");
    let out = dir.path().join("app.sql");
    let options = DumpOptions {
        executable: tool.display().to_string(),
        ..Default::default()
    };
    let id = engine.run_dump("s", "main", options, out.clone());
    assert!(wait_until(TIMEOUT, || {
        engine.job(id).is_some_and(|j| !j.log.is_empty())
    }));
    engine.cancel_job(id);
    let state = wait_outcome(&engine, id);
    assert_eq!(state.outcome, Some(JobOutcome::Cancelled));
    assert!(!out.exists());
    let partial = dir.path().join(".app.sql.sqlr-partial");
    assert!(!partial.exists(), "partial file left behind: {partial:?}");
}

#[cfg(unix)]
#[test]
fn a_failing_dump_removes_the_partial_output() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, _) = connected_sqlite(dir.path());
    let out = dir.path().join("app.sql");
    let partial = dir.path().join(".app.sql.sqlr-partial");
    let tool = fake_tool(
        dir.path(),
        &format!("echo 'boom: {}' >&2; exit 3", partial.display()),
    );
    let options = DumpOptions {
        executable: tool.display().to_string(),
        ..Default::default()
    };
    let id = engine.run_dump("s", "main", options, out.clone());
    let state = wait_outcome(&engine, id);
    assert!(matches!(state.outcome, Some(JobOutcome::Failed(_))));
    assert!(!out.exists());
    assert!(
        state.log.contains(&format!("boom: {}", out.display())),
        "the file is named as the user chose it: {:?}",
        state.log
    );
}

#[cfg(unix)]
#[test]
fn real_sqlite3_dump_and_binary_restore_round_trip() {
    if std::process::Command::new("sqlite3")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("skipped: sqlite3 is not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (engine, _db) = connected_sqlite(dir.path());
    let backup = dir.path().join("backup.db");
    let options = DumpOptions {
        format: sqlr_core::DumpFormat::SqliteBinary,
        ..Default::default()
    };
    let id = engine.run_dump("s", "main", options, backup.clone());
    let state = wait_outcome(&engine, id);
    assert_eq!(
        state.outcome,
        Some(JobOutcome::Dumped {
            path: backup.clone()
        })
    );

    // Change the live database, then restore the copy over it.
    let db = dir.path().join("app.db");
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch("DROP TABLE t;")
        .unwrap();
    let id = engine.run_restore("s", "main", Default::default(), backup);
    let state = wait_outcome(&engine, id);
    assert!(
        matches!(state.outcome, Some(JobOutcome::Restored { .. })),
        "{:?}",
        state.outcome
    );
    let count: i64 = rusqlite::Connection::open(&db)
        .unwrap()
        .query_row("SELECT count(*) FROM t", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 1);
}

#[cfg(unix)]
#[test]
fn a_missing_executable_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, _) = connected_sqlite(dir.path());
    let options = DumpOptions {
        executable: "/definitely/not/a/tool".into(),
        ..Default::default()
    };
    let id = engine.run_dump("s", "main", options, dir.path().join("app.sql"));
    let state = wait_outcome(&engine, id);
    let Some(JobOutcome::Failed(error)) = state.outcome else {
        panic!("expected a failure, got {:?}", state.outcome);
    };
    assert!(
        error.message.contains("does not exist"),
        "{}",
        error.message
    );
}

#[cfg(unix)]
#[test]
fn a_restore_of_a_missing_file_fails() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, _) = connected_sqlite(dir.path());
    let missing = dir.path().join("missing.sql");
    let id = engine.run_restore("s", "main", Default::default(), missing);
    let state = wait_outcome(&engine, id);
    let Some(JobOutcome::Failed(error)) = state.outcome else {
        panic!("expected a failure, got {:?}", state.outcome);
    };
    assert!(
        error.message.contains("does not exist"),
        "{}",
        error.message
    );
}

#[test]
fn a_dump_without_a_connection_fails_at_once() {
    let mut drivers = DriverRegistry::default();
    drivers.register(sqlr_driver_sqlite::SqliteDriver::new());
    let engine = Engine::new(drivers, Arc::new(|| {}));
    let dir = tempfile::tempdir().unwrap();
    let id = engine.run_dump(
        "missing",
        "main",
        DumpOptions::default(),
        dir.path().join("x.sql"),
    );
    assert!(wait_until(TIMEOUT, || {
        engine.job(id).is_some_and(|j| j.outcome.is_some())
    }));
    assert!(matches!(
        engine.job(id).unwrap().outcome,
        Some(JobOutcome::Failed(_))
    ));
}

#[cfg(unix)]
#[test]
fn cancel_kills_the_tools_process_group() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, _) = connected_sqlite(dir.path());
    let pid_file = dir.path().join("child.pid");
    let tool = fake_tool(
        dir.path(),
        &format!("sleep 30 &\necho $! > {}\nwait", pid_file.display()),
    );
    let options = DumpOptions {
        executable: tool.display().to_string(),
        ..Default::default()
    };
    let id = engine.run_dump("s", "main", options, dir.path().join("app.sql"));
    assert!(wait_until(TIMEOUT, || {
        std::fs::read_to_string(&pid_file).is_ok_and(|p| p.trim().parse::<u32>().is_ok())
    }));
    let pid: u32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    engine.cancel_job(id);
    let state = wait_outcome(&engine, id);
    assert_eq!(state.outcome, Some(JobOutcome::Cancelled));
    let alive = || {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    assert!(
        wait_until(Duration::from_secs(2), || !alive()),
        "the tool's child process survived the cancel"
    );
}

#[test]
fn sqlite_backup_and_restore_use_the_online_backup_api() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, db) = connected_sqlite(dir.path());
    let backup = dir.path().join("backup.db");
    // No sqlite3 is needed: the executable below does not exist.
    let options = DumpOptions {
        format: sqlr_core::DumpFormat::SqliteBinary,
        executable: "/nonexistent/sqlite3".into(),
        ..Default::default()
    };
    let id = engine.run_dump("s", "main", options, backup.clone());
    assert!(wait_until(TIMEOUT, || engine
        .job(id)
        .is_some_and(|j| j.outcome.is_some())));
    let state = engine.job(id).unwrap();
    assert_eq!(
        state.outcome,
        Some(JobOutcome::Dumped {
            path: backup.clone()
        }),
        "{:?}",
        state.log
    );
    assert!(
        state.total.is_some_and(|t| t > 0),
        "pages total reported: {:?}",
        state.total
    );
    // Change the live (still connected) database, then restore the copy over it.
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch("DROP TABLE t;")
        .unwrap();
    let options = sqlr_core::RestoreOptions {
        executable: "/nonexistent/sqlite3".into(),
        ..Default::default()
    };
    let id = engine.run_restore("s", "main", options, backup);
    assert!(wait_until(TIMEOUT, || engine
        .job(id)
        .is_some_and(|j| j.outcome.is_some())));
    let state = engine.job(id).unwrap();
    assert!(
        matches!(state.outcome, Some(JobOutcome::Restored { .. })),
        "{:?} {:?}",
        state.outcome,
        state.log
    );
    let count: i64 = rusqlite::Connection::open(&db)
        .unwrap()
        .query_row("SELECT count(*) FROM t", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 1);
}

/// A PostgreSQL connection `pg` to the fixed test service.
#[cfg(unix)]
fn connected_postgres() -> Engine {
    let mut drivers = DriverRegistry::default();
    drivers.register(sqlr_driver_postgres::PostgresDriver::new());
    let engine = Engine::new(drivers, Arc::new(|| {}));
    connect_postgres(&engine, "pg", "postgres");
    engine
}

/// Connects `id` to `database` on the fixed PostgreSQL service.
#[cfg(unix)]
fn connect_postgres(engine: &Engine, id: &str, database: &str) {
    let (host, port) = sqlr_testkit::service("POSTGRES");
    let cfg = sqlr_core::ConnectionConfig {
        id: id.into(),
        name: id.into(),
        driver: "postgres".into(),
        group: None,
        color: None,
        values: [
            ("host".to_string(), host),
            ("port".to_string(), port.to_string()),
            ("database".to_string(), database.to_string()),
            ("user".to_string(), "postgres".to_string()),
        ]
        .into(),
        profile: None,
        save_secrets: true,
        agent_access: Default::default(),
    };
    let secrets = Secrets([("password".to_string(), "postgres".to_string())].into());
    engine.connect(cfg, secrets, ConnectionProfile::development());
    assert!(
        wait_until(Duration::from_secs(30), || matches!(
            engine.session_status(id),
            Some(SessionStatus::Connected(_))
        )),
        "postgres did not connect: {:?}",
        engine.session_status(id)
    );
}

/// A stand-in `psql` that records each invocation's arguments, one line per run, saves
/// its standard input to `stdin.out`, and fails the run whose arguments match `fail_on`.
#[cfg(unix)]
fn recording_psql(dir: &std::path::Path, fail_on: &str) -> (PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let calls = dir.join("calls.log");
    let path = dir.join("fake-psql");
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\ncat > '{}'\ncase \"$*\" in *'{fail_on}'*) echo boom >&2; exit 3;; esac\n",
            calls.display(),
            dir.join("stdin.out").display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    (path, calls)
}

#[cfg(unix)]
#[test]
fn a_recreating_plain_restore_recreates_the_database_before_running_the_script() {
    sqlr_testkit::skip_container_tests!("POSTGRES");
    let dir = tempfile::tempdir().unwrap();
    let engine = connected_postgres();
    let (psql, calls) = recording_psql(dir.path(), "never-matches");
    let input = dir.path().join("app.sql");
    std::fs::write(&input, "SELECT 1;\n").unwrap();
    let options = sqlr_core::RestoreOptions {
        recreate: true,
        executable: psql.display().to_string(),
        ..Default::default()
    };
    let id = engine.run_restore("pg", "app", options, input);
    let state = wait_outcome(&engine, id);
    assert!(
        matches!(state.outcome, Some(JobOutcome::Restored { .. })),
        "{:?} {:?}",
        state.outcome,
        state.log
    );
    let calls = std::fs::read_to_string(calls).unwrap();
    let calls: Vec<&str> = calls.lines().collect();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(calls[0].contains("dbname='postgres'"), "{}", calls[0]);
    assert!(calls[0].contains("--set=sqlr_target=app"), "{}", calls[0]);
    assert!(calls[1].contains("dbname='app'"), "{}", calls[1]);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("stdin.out")).unwrap(),
        "SELECT 1;\n",
        "the script reaches psql through its standard input"
    );
}

#[cfg(unix)]
#[test]
fn a_failed_recreate_stops_before_the_restore() {
    sqlr_testkit::skip_container_tests!("POSTGRES");
    let dir = tempfile::tempdir().unwrap();
    let engine = connected_postgres();
    let (psql, calls) = recording_psql(dir.path(), "sqlr_target");
    let input = dir.path().join("app.sql");
    std::fs::write(&input, "SELECT 1;\n").unwrap();
    let options = sqlr_core::RestoreOptions {
        recreate: true,
        executable: psql.display().to_string(),
        ..Default::default()
    };
    let id = engine.run_restore("pg", "app", options, input);
    let state = wait_outcome(&engine, id);
    assert!(
        matches!(state.outcome, Some(JobOutcome::Failed(_))),
        "{:?}",
        state.outcome
    );
    assert!(state.log.iter().any(|l| l == "boom"), "{:?}", state.log);
    assert_eq!(std::fs::read_to_string(calls).unwrap().lines().count(), 1);
}

#[cfg(unix)]
fn gzip(path: &std::path::Path, text: &str) {
    use std::io::Write;
    let mut gz = flate2::write::GzEncoder::new(
        std::fs::File::create(path).unwrap(),
        flate2::Compression::default(),
    );
    gz.write_all(text.as_bytes()).unwrap();
    gz.finish().unwrap();
}

#[cfg(unix)]
#[test]
fn a_gzip_script_is_decompressed_filtered_and_measured_on_its_way_to_psql() {
    sqlr_testkit::skip_container_tests!("POSTGRES");
    let dir = tempfile::tempdir().unwrap();
    let engine = connected_postgres();
    let (psql, _) = recording_psql(dir.path(), "never-matches");
    // A `.dump` name: the content, not the name, makes it a compressed script.
    let input = dir.path().join("app.dump");
    gzip(
        &input,
        "CREATE TABLE t (id int);\nALTER TABLE t OWNER TO ghost;\nGRANT ALL ON t TO ghost;\n\
         COPY t (id) FROM stdin;\n1\n\\.\n",
    );
    let options = sqlr_core::RestoreOptions {
        no_owner: true,
        executable: psql.display().to_string(),
        ..Default::default()
    };
    let id = engine.run_restore("pg", "app", options, input.clone());
    let state = wait_outcome(&engine, id);
    assert!(
        matches!(state.outcome, Some(JobOutcome::Restored { .. })),
        "{:?} {:?}",
        state.outcome,
        state.log
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("stdin.out")).unwrap(),
        "CREATE TABLE t (id int);\nGRANT ALL ON t TO ghost;\nCOPY t (id) FROM stdin;\n1\n\\.\n"
    );
    assert!(
        state.log.iter().any(|l| l == "Detected: SQL script (gzip)"),
        "{:?}",
        state.log
    );
    let size = std::fs::metadata(&input).unwrap().len();
    assert_eq!(state.total, Some(size));
    assert_eq!(state.progress.bytes, size);
}

#[cfg(unix)]
#[test]
fn a_failed_restore_reports_the_error_that_stopped_it() {
    sqlr_testkit::skip_container_tests!("POSTGRES");
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let engine = connected_postgres();
    let psql = dir.path().join("fake-psql");
    std::fs::write(
        &psql,
        "#!/bin/sh\ncat > /dev/null\n\
         echo 'ERROR:  42P07: relation \"PuckDraft\" already exists' >&2\n\
         echo 'STATEMENT:  CREATE TABLE public.\"PuckDraft\" (id integer);' >&2\nexit 3\n",
    )
    .unwrap();
    std::fs::set_permissions(&psql, std::fs::Permissions::from_mode(0o755)).unwrap();
    let input = dir.path().join("app.sql");
    std::fs::write(&input, "CREATE TABLE \"PuckDraft\" (id integer);\n").unwrap();
    let options = sqlr_core::RestoreOptions {
        executable: psql.display().to_string(),
        ..Default::default()
    };
    let id = engine.run_restore("pg", "app", options, input);
    let state = wait_outcome(&engine, id);
    let Some(JobOutcome::Failed(error)) = state.outcome else {
        panic!("expected a failure, got {:?}", state.outcome);
    };
    assert_eq!(
        error.message,
        "ERROR:  42P07: relation \"PuckDraft\" already exists"
    );
}

#[cfg(unix)]
#[test]
fn a_probe_reports_what_a_backup_holds() {
    let dir = tempfile::tempdir().unwrap();
    let mut drivers = DriverRegistry::default();
    drivers.register(sqlr_driver_sqlite::SqliteDriver::new());
    let engine = Engine::new(drivers, Arc::new(|| {}));
    let path = dir.path().join("backup.sql.gz");
    gzip(
        &path,
        "-- Dumped by pg_dump version 18.6\nCREATE DATABASE kep WITH TEMPLATE = template0;\n",
    );
    let id = engine.probe_archive(path);
    let state = wait_outcome(&engine, id);
    let Some(JobOutcome::ArchiveProbed(info)) = state.outcome else {
        panic!("expected a probe, got {:?}", state.outcome);
    };
    assert_eq!(info.kind, sqlr_core::ArchiveKind::Sql);
    assert!(info.compressed);
    assert_eq!(info.dumped_by.as_deref(), Some("18.6"));
    assert_eq!(info.creates_database.as_deref(), Some("kep"));
}

/// Whether the real PostgreSQL client programs are installed.
#[cfg(unix)]
fn real_pg_tools() -> bool {
    for tool in ["psql", "pg_dump", "pg_restore"] {
        let found = std::process::Command::new(tool)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success());
        if !found {
            eprintln!("skipped: {tool} is not installed");
            return false;
        }
    }
    true
}

/// Runs SQL on the test server with the real psql, as the superuser.
#[cfg(unix)]
fn admin_sql(database: &str, sql: &str) {
    let (host, port) = sqlr_testkit::service("POSTGRES");
    let out = std::process::Command::new("psql")
        .args(["--no-password", "--quiet", "--set=ON_ERROR_STOP=on"])
        .args(["--host", &host, "--port", &port.to_string()])
        .args([
            "--username",
            "postgres",
            "--dbname",
            database,
            "--command",
            sql,
        ])
        .env("PGPASSWORD", "postgres")
        .env("PGSSLMODE", "disable")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{sql}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A fresh database on the test server, named after the test.
#[cfg(unix)]
fn fresh_database(name: &str) -> String {
    let name = format!("sqlr_rt_{name}_{}", std::process::id());
    admin_sql(
        "postgres",
        &format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"),
    );
    admin_sql("postgres", &format!("CREATE DATABASE \"{name}\""));
    name
}

#[cfg(unix)]
fn dump_real(engine: &Engine, database: &str, format: sqlr_core::DumpFormat, out: PathBuf) {
    let options = DumpOptions {
        format,
        ..Default::default()
    };
    let id = engine.run_dump("pg", database, options, out);
    let state = wait_outcome(engine, id);
    assert!(
        matches!(state.outcome, Some(JobOutcome::Dumped { .. })),
        "{:?} {:?}",
        state.outcome,
        state.log
    );
}

#[cfg(unix)]
fn restore_real(
    engine: &Engine,
    database: &str,
    options: sqlr_core::RestoreOptions,
    input: PathBuf,
) -> JobState {
    let id = engine.run_restore("pg", database, options, input);
    wait_outcome(engine, id)
}

#[cfg(unix)]
fn assert_restored(state: &JobState) {
    assert!(
        matches!(state.outcome, Some(JobOutcome::Restored { .. })),
        "{:?} {:?}",
        state.outcome,
        state.log
    );
}

#[cfg(unix)]
#[test]
fn real_restores_get_past_missing_roles_compression_and_misleading_names() {
    sqlr_testkit::skip_container_tests!("POSTGRES");
    if !real_pg_tools() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let engine = connected_postgres();
    let source = fresh_database("source");
    let role = format!("sqlr_rt_owner_{}", std::process::id());
    admin_sql("postgres", &format!("DROP ROLE IF EXISTS \"{role}\""));
    admin_sql("postgres", &format!("CREATE ROLE \"{role}\""));
    admin_sql(
        &source,
        &format!(
            "CREATE TABLE notes (id int); INSERT INTO notes VALUES (1), (2); \
             ALTER TABLE notes OWNER TO \"{role}\"; GRANT SELECT ON notes TO \"{role}\";"
        ),
    );
    let plain = dir.path().join("source.sql");
    dump_real(
        &engine,
        &source,
        sqlr_core::DumpFormat::Plain,
        plain.clone(),
    );
    let custom = dir.path().join("custom.dump");
    dump_real(
        &engine,
        &source,
        sqlr_core::DumpFormat::Custom,
        custom.clone(),
    );
    admin_sql(&source, "DROP TABLE notes");
    admin_sql("postgres", &format!("DROP ROLE \"{role}\""));

    // The owner no longer exists: the plain restore fails and the diagnosis says why.
    let target = fresh_database("missing_role");
    let failed = restore_real(&engine, &target, Default::default(), plain.clone());
    let Some(JobOutcome::Failed(error)) = &failed.outcome else {
        panic!("expected a failure, got {:?}", failed.outcome);
    };
    assert!(error.message.contains("42704"), "{}", error.message);
    let diagnosis = sqlr_core::diagnose_tool_failure(
        "postgres",
        sqlr_core::ToolJob::Restore(sqlr_core::ArchiveKind::Sql),
        &failed.log,
    )
    .unwrap();
    assert_eq!(diagnosis.fix, Some(sqlr_core::ToolFix::LeaveOutOwnership));
    let mut options = sqlr_core::RestoreOptions::default();
    sqlr_core::ToolFix::LeaveOutOwnership.apply(&mut options);
    assert_restored(&restore_real(
        &engine,
        &target,
        options.clone(),
        plain.clone(),
    ));

    // The same script, gzip-compressed, into another database.
    let compressed = dir.path().join("source.sql.gz");
    gzip(&compressed, &std::fs::read_to_string(&plain).unwrap());
    let target = fresh_database("gzip");
    assert_restored(&restore_real(&engine, &target, options.clone(), compressed));

    // A custom archive named `.sql` goes to pg_restore, with an item total.
    let misnamed = dir.path().join("really-custom.sql");
    std::fs::copy(&custom, &misnamed).unwrap();
    let target = fresh_database("misnamed");
    let state = restore_real(&engine, &target, options, misnamed);
    assert_restored(&state);
    assert!(state.total.is_some_and(|t| t >= 2), "{:?}", state.total);
    assert!(state.progress.rows >= 2, "{:?}", state.progress);
}

#[cfg(unix)]
fn count_rows(engine: &Engine, conn: &str, sql: &str) {
    let q = engine.execute(conn, sql.into(), 100);
    assert!(
        wait_until(Duration::from_secs(30), || engine.result(q).is_some_and(
            |r| r.read().status != sqlr_engine::QueryStatus::Running
        )),
        "the statement never ended"
    );
    let status = engine.result(q).unwrap().read().status.clone();
    assert!(
        matches!(status, sqlr_engine::QueryStatus::Ready { .. }),
        "{status:?}"
    );
}

#[cfg(unix)]
#[test]
fn a_session_on_a_recreated_database_runs_its_next_statement() {
    sqlr_testkit::skip_container_tests!("POSTGRES");
    if !real_pg_tools() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let engine = connected_postgres();
    let target = fresh_database("recreated");
    admin_sql(
        &target,
        "CREATE TABLE kept (id int); INSERT INTO kept VALUES (7);",
    );
    let plain = dir.path().join("target.sql");
    dump_real(
        &engine,
        &target,
        sqlr_core::DumpFormat::Plain,
        plain.clone(),
    );

    // A second Connection holds a session on the target, as an open tab would.
    connect_postgres(&engine, "on_target", &target);
    count_rows(&engine, "on_target", "SELECT count(*) FROM kept");
    let options = sqlr_core::RestoreOptions {
        recreate: true,
        ..Default::default()
    };
    assert_restored(&restore_real(&engine, &target, options, plain));
    count_rows(&engine, "on_target", "SELECT count(*) FROM kept");
}

/// A MongoDB connection `m` to the fixed test service, with a password the tools must
/// read from their configuration file.
#[cfg(unix)]
fn connected_mongo() -> Engine {
    let (host, port) = sqlr_testkit::service("MONGO");
    let mut drivers = DriverRegistry::default();
    drivers.register(crate::support::mongo_sidecar());
    let engine = Engine::new(drivers, Arc::new(|| {}));
    let cfg = sqlr_core::ConnectionConfig {
        values: [
            ("host".to_string(), host),
            ("port".to_string(), port.to_string()),
            ("database".to_string(), "test".to_string()),
        ]
        .into(),
        ..crate::support::config("m", "mongodb")
    };
    engine.connect(cfg, Secrets::default(), ConnectionProfile::development());
    assert!(
        wait_until(Duration::from_secs(60), || matches!(
            engine.session_status("m"),
            Some(SessionStatus::Connected(_))
        )),
        "mongo did not connect: {:?}",
        engine.session_status("m")
    );
    engine
}

/// A stand-in MongoDB tool: records its arguments, copies its `--config` file and that
/// file's permissions, writes `dump` to an `--archive=` path and saves its standard input.
#[cfg(unix)]
fn recording_mongo_tool(dir: &std::path::Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("fake-mongo-tool");
    let d = dir.display();
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\necho \"$*\" > '{d}/args'\n\
             for a in \"$@\"; do case \"$a\" in\n\
             --config=*) f=\"${{a#--config=}}\"; cp \"$f\" '{d}/config.copy';\
             (stat -f %Lp \"$f\" 2>/dev/null || stat -c %a \"$f\") > '{d}/config.perms';;\n\
             --archive=*) echo dump > \"${{a#--archive=}}\";;\n\
             --archive) cat > '{d}/stdin.out';;\n\
             esac; done\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[cfg(unix)]
#[test]
fn a_mongo_dump_reads_its_credentials_from_a_private_config_file() {
    sqlr_testkit::skip_container_tests!("MONGO");
    let dir = tempfile::tempdir().unwrap();
    let engine = connected_mongo();
    let tool = recording_mongo_tool(dir.path());
    let target = dir.path().join("shop.archive");
    let options = DumpOptions {
        format: sqlr_core::DumpFormat::MongoArchive,
        executable: tool.display().to_string(),
        ..Default::default()
    };
    let id = engine.run_dump("m", "shop", options, target.clone());
    let state = wait_outcome(&engine, id);
    assert!(
        matches!(state.outcome, Some(JobOutcome::Dumped { .. })),
        "{:?} {:?}",
        state.outcome,
        state.log
    );
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "dump\n");
    let args = std::fs::read_to_string(dir.path().join("args")).unwrap();
    assert!(
        args.contains("--db=shop") && args.contains("--gzip"),
        "{args}"
    );
    assert!(!args.contains("mongodb://"), "{args}");
    let config = std::fs::read_to_string(dir.path().join("config.copy")).unwrap();
    assert!(config.starts_with("uri: \"mongodb://"), "{config}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("config.perms"))
            .unwrap()
            .trim(),
        "600"
    );
}

#[cfg(unix)]
#[test]
fn a_mongo_archive_restore_streams_into_the_target_database() {
    sqlr_testkit::skip_container_tests!("MONGO");
    let dir = tempfile::tempdir().unwrap();
    let engine = connected_mongo();
    let tool = recording_mongo_tool(dir.path());
    // A whole-file gzip around the archive, as `mongodump --archive --gzip` writes it.
    let input = dir.path().join("shop.archive.gz");
    {
        use std::io::Write;
        let mut gz = flate2::write::GzEncoder::new(
            std::fs::File::create(&input).unwrap(),
            flate2::Compression::default(),
        );
        gz.write_all(&[0x6d, 0xe2, 0x99, 0x81, b'r', b'e', b's', b't'])
            .unwrap();
        gz.finish().unwrap();
    }
    let options = sqlr_core::RestoreOptions {
        executable: tool.display().to_string(),
        ..Default::default()
    };
    let id = engine.run_restore("m", "copy", options, input);
    let state = wait_outcome(&engine, id);
    assert!(
        matches!(state.outcome, Some(JobOutcome::Restored { .. })),
        "{:?} {:?}",
        state.outcome,
        state.log
    );
    assert!(
        state
            .log
            .iter()
            .any(|l| l == "Detected: MongoDB archive (gzip)"),
        "{:?}",
        state.log
    );
    let args = std::fs::read_to_string(dir.path().join("args")).unwrap();
    assert!(args.contains("--nsTo=copy.$coll$"), "{args}");
    assert!(!args.contains("--gzip"), "sqlr decompresses: {args}");
    assert_eq!(
        std::fs::read(dir.path().join("stdin.out")).unwrap(),
        [0x6d, 0xe2, 0x99, 0x81, b'r', b'e', b's', b't']
    );
}
