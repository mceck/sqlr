//! Statements the server cannot run inside a transaction, in every commit mode.

use crate::support;

use std::time::Duration;

use sqlr_core::{CommitMode, ConnectionConfig, ConnectionProfile, Secrets};
use sqlr_engine::{DriverRegistry, Engine, QueryStatus, SessionKey, SessionStatus, TxPhase};
use support::{config, dev, no_repaint, wait_until};

const TIMEOUT: Duration = Duration::from_secs(30);

fn profile(mode: CommitMode) -> ConnectionProfile {
    ConnectionProfile {
        commit_mode: mode,
        ..dev()
    }
}

fn connected(engine: Engine, id: &str) -> (Engine, SessionKey) {
    assert!(
        wait_until(TIMEOUT, || matches!(
            engine.session_status(id),
            Some(SessionStatus::Connected(_))
        )),
        "the connection never came up: {:?}",
        engine.session_status(id)
    );
    let key = engine.session(id, Some(1));
    (engine, key)
}

fn postgres(mode: CommitMode) -> (Engine, SessionKey) {
    let (host, port) = support::endpoint("POSTGRES");
    let mut drivers = DriverRegistry::default();
    drivers.register(sqlr_driver_postgres::PostgresDriver::new());
    let engine = Engine::new(drivers, no_repaint());
    let cfg = ConnectionConfig {
        values: [
            ("host".to_string(), host),
            ("port".to_string(), port.to_string()),
            ("database".to_string(), "postgres".to_string()),
            ("user".to_string(), "postgres".to_string()),
        ]
        .into(),
        ..config("pg", "postgres")
    };
    engine.connect(
        cfg,
        Secrets([("password".to_string(), "postgres".to_string())].into()),
        profile(mode),
    );
    connected(engine, "pg")
}

fn sqlite(dir: &std::path::Path, mode: CommitMode) -> (Engine, SessionKey) {
    let mut drivers = DriverRegistry::default();
    drivers.register(sqlr_driver_sqlite::SqliteDriver::new());
    let engine = Engine::new(drivers, no_repaint());
    let mut cfg = config("lite", "sqlite");
    cfg.values
        .insert("path".into(), dir.join("outside.db").display().to_string());
    cfg.values.insert("create_if_missing".into(), "true".into());
    engine.connect(cfg, Secrets::default(), profile(mode));
    connected(engine, "lite")
}

fn run(engine: &Engine, key: &SessionKey, sql: &str) {
    let q = engine.execute_in(key, None, sql.into(), 100);
    assert!(wait_until(TIMEOUT, || engine
        .result(q)
        .is_some_and(|r| r.read().status != QueryStatus::Running)));
    let status = engine.result(q).unwrap().read().status.clone();
    assert!(
        matches!(status, QueryStatus::Ready { .. }),
        "{sql}: {status:?}"
    );
}

#[test]
fn create_and_drop_database_run_in_smart_and_manual_mode() {
    sqlr_testkit::skip_container_tests!("POSTGRES");
    for mode in [CommitMode::Smart, CommitMode::Manual] {
        let (engine, key) = postgres(mode);
        let database = sqlr_testkit::unique_name("sqlr_outside");
        // Manual mode opens a transaction for the read; it has no changes.
        run(&engine, &key, "SELECT 1");
        run(
            &engine,
            &key,
            &format!("CREATE DATABASE \"{database}\" TEMPLATE template0"),
        );
        assert_eq!(engine.transaction(&key).unwrap().phase, TxPhase::Idle);
        run(&engine, &key, &format!("DROP DATABASE \"{database}\""));
        assert_eq!(engine.transaction(&key).unwrap().phase, TxPhase::Idle);
    }
}

#[test]
fn sqlite_vacuum_and_wal_run_in_manual_mode() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, key) = sqlite(dir.path(), CommitMode::Manual);
    run(&engine, &key, "CREATE TABLE t (a)");
    run(&engine, &key, "INSERT INTO t VALUES (1)");
    // Writes pending: the statement is refused, and the transaction stays open.
    let q = engine.execute_in(&key, None, "VACUUM".into(), 100);
    assert!(wait_until(TIMEOUT, || engine
        .result(q)
        .is_some_and(|r| r.read().status != QueryStatus::Running)));
    assert!(matches!(
        engine.result(q).unwrap().read().status,
        QueryStatus::Failed(_)
    ));
    assert_eq!(engine.transaction(&key).unwrap().phase, TxPhase::Open);
    engine.commit(&key);
    assert!(wait_until(TIMEOUT, || engine
        .transaction(&key)
        .unwrap()
        .phase
        == TxPhase::Idle));
    run(&engine, &key, "VACUUM");
    run(&engine, &key, "PRAGMA journal_mode = WAL");
    assert_eq!(engine.transaction(&key).unwrap().phase, TxPhase::Idle);
}
