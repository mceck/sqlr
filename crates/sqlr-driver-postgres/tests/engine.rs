//! The object editors' engine path against PostgreSQL 17.

// One helper for every driver suite.
#[path = "../../sqlr-engine/tests/drivers/engine_objects.rs"]
mod engine_objects;
use crate::support;

use sqlr_driver_postgres::PostgresDriver;

#[test]
fn engine_creates_alters_and_drops_a_table() {
    sqlr_testkit::skip_container_tests!("POSTGRES");
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (container, cfg, sec) = rt.block_on(support::pg());
    engine_objects::create_alter_drop(PostgresDriver::new(), cfg, sec, "public", "integer");
    rt.block_on(async move { drop(container) });
}

/// The statements of a transfer into a file run on the database the rows come from.
#[test]
fn a_transfer_writes_statements_in_the_sources_own_words() {
    use sqlr_core::{ConnectionProfile, Endpoint, TextFormat, TransferOptions, TransferSpec};
    use sqlr_engine::{DriverRegistry, Engine, SessionStatus};
    sqlr_testkit::skip_container_tests!("POSTGRES");
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (container, cfg, sec) = rt.block_on(support::pg());
    let mut drivers = DriverRegistry::default();
    drivers.register(PostgresDriver::new());
    let engine = Engine::new(drivers, std::sync::Arc::new(|| {}));
    let conn = cfg.id.clone();
    let wait = |done: &dyn Fn() -> bool| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !done() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        done()
    };
    engine.connect(cfg, sec, ConnectionProfile::builtins().remove(0));
    assert!(wait(&|| matches!(
        engine.session_status(&conn),
        Some(SessionStatus::Connected(_))
    )));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rows.sql");
    let job = engine.transfer(TransferSpec {
        source: Endpoint::Query {
            conn,
            database: None,
            sql: "SELECT '\\x00ff'::bytea AS b".into(),
        },
        target: Endpoint::File {
            path: path.clone(),
            format: TextFormat::SqlInsert {
                table: "copies".into(),
            },
        },
        mapping: Vec::new(),
        options: TransferOptions::default(),
    });
    assert!(wait(&|| engine
        .job(job)
        .is_some_and(|j| j.outcome.is_some())));
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("::bytea"), "{text}");
    rt.block_on(async move { drop(container) });
}
