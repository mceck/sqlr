//! The object editors' engine path against PostgreSQL 17.

// One helper for every driver suite.
#[path = "../../sqlr-engine/tests/drivers/engine_objects.rs"]
mod engine_objects;
use crate::support;

use sqlr_core::{Endpoint, TableRef, TextFormat, TransferOptions, TransferSpec, Value};
use sqlr_driver_postgres::PostgresDriver;
use sqlr_engine::{DriverRegistry, Engine, QueryStatus, SessionKey, SessionStatus};

#[test]
fn engine_creates_alters_and_drops_a_table() {
    sqlr_testkit::skip_container_tests!("POSTGRES");
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (container, cfg, sec) = rt.block_on(support::pg());
    engine_objects::create_alter_drop(PostgresDriver::new(), cfg, sec, "public", "integer");
    rt.block_on(async move { drop(container) });
}

fn wait(done: &dyn Fn() -> bool) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !done() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    done()
}

fn connected(cfg: sqlr_core::ConnectionConfig, sec: sqlr_core::Secrets) -> Engine {
    let mut drivers = DriverRegistry::default();
    drivers.register(PostgresDriver::new());
    let engine = Engine::new(drivers, std::sync::Arc::new(|| {}));
    let conn = cfg.id.clone();
    engine.connect(cfg, sec, sqlr_core::ConnectionProfile::builtins().remove(0));
    assert!(wait(&|| matches!(
        engine.session_status(&conn),
        Some(SessionStatus::Connected(_))
    )));
    engine
}

/// The statements of a transfer into a file run on the database the rows come from.
#[test]
fn a_transfer_writes_statements_in_the_sources_own_words() {
    sqlr_testkit::skip_container_tests!("POSTGRES");
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (container, cfg, sec) = rt.block_on(support::pg());
    let conn = cfg.id.clone();
    let engine = connected(cfg, sec);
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
                source: None,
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

/// A table written as INSERTs can be read back into the same table, computed column and
/// identity included.
#[test]
fn the_inserts_of_a_table_with_generated_columns_run() {
    sqlr_testkit::skip_container_tests!("POSTGRES");
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (container, cfg, sec) = rt.block_on(support::pg());
    let conn = cfg.id.clone();
    let engine = connected(cfg, sec);
    let key = SessionKey::meta(&conn);
    let run = |sql: &str| {
        let q = engine.execute_in(&key, None, sql.into(), 100);
        assert!(wait(&|| engine
            .result(q)
            .is_some_and(|r| r.read().status != QueryStatus::Running)));
        let result = engine.result(q).unwrap();
        let result = result.read();
        assert!(
            matches!(result.status, QueryStatus::Ready { .. }),
            "{sql}: {:?}",
            result.status
        );
        (0..result.rows.row_count())
            .map(|r| Value::from_cell(result.rows.cell(r, 0).unwrap()))
            .collect::<Vec<_>>()
    };
    run(
        "CREATE TABLE lines (id int GENERATED ALWAYS AS IDENTITY (START 5) PRIMARY KEY, \
         qty int, total int GENERATED ALWAYS AS (qty * 2) STORED)",
    );
    run("INSERT INTO lines (qty) VALUES (10), (20)");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lines.sql");
    let job = engine.transfer(TransferSpec {
        source: Endpoint::Table {
            conn,
            table: TableRef {
                database: None,
                schema: Some("public".into()),
                name: "lines".into(),
            },
        },
        target: Endpoint::File {
            path: path.clone(),
            format: TextFormat::SqlInsert {
                table: "lines".into(),
                source: None,
            },
        },
        mapping: Vec::new(),
        options: TransferOptions::default(),
    });
    assert!(wait(&|| engine
        .job(job)
        .is_some_and(|j| j.outcome.is_some())));
    let script = std::fs::read_to_string(&path).unwrap();
    run("DELETE FROM lines");
    for statement in script.lines() {
        run(statement);
    }
    let rows = run("SELECT id || ':' || qty || ':' || total FROM lines ORDER BY id");
    let text = |s: &str| Value::Text(s.into());
    assert_eq!(rows, [text("5:10:20"), text("6:20:40")], "{script}");
    rt.block_on(async move { drop(container) });
}

/// Rows keep their ids in a column PostgreSQL numbers by itself (`GENERATED ALWAYS`), which
/// refuses them in a plain `INSERT`.
#[test]
fn a_transfer_writes_the_ids_of_an_always_identity() {
    sqlr_testkit::skip_container_tests!("POSTGRES");
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (container, cfg, sec) = rt.block_on(support::pg());
    let conn = cfg.id.clone();
    let engine = connected(cfg, sec);
    let key = SessionKey::meta(&conn);
    let run = |sql: &str| {
        let q = engine.execute_in(&key, None, sql.into(), 100);
        assert!(wait(&|| engine
            .result(q)
            .is_some_and(|r| r.read().status != QueryStatus::Running)));
        let result = engine.result(q).unwrap();
        let result = result.read();
        assert!(
            matches!(result.status, QueryStatus::Ready { .. }),
            "{sql}: {:?}",
            result.status
        );
        (0..result.rows.row_count())
            .map(|r| {
                let cell = |c| Value::from_cell(result.rows.cell(r, c).unwrap());
                (cell(0), cell(1))
            })
            .collect::<Vec<_>>()
    };
    run("CREATE TABLE numbered (id int GENERATED ALWAYS AS IDENTITY PRIMARY KEY, name text)");
    let load = |sql: &str, upsert: bool| {
        let job = engine.transfer(TransferSpec {
            source: Endpoint::Query {
                conn: conn.clone(),
                database: None,
                sql: sql.into(),
            },
            target: Endpoint::Table {
                conn: conn.clone(),
                table: TableRef {
                    database: None,
                    schema: Some("public".into()),
                    name: "numbered".into(),
                },
            },
            mapping: Vec::new(),
            options: TransferOptions {
                upsert_key: upsert.then(|| vec!["id".into()]),
                ..TransferOptions::default()
            },
        });
        assert!(wait(&|| engine
            .job(job)
            .is_some_and(|j| j.outcome.is_some())));
        format!("{:?}", engine.job(job).unwrap().outcome)
    };
    let row = |id, name: &str| (Value::Int(id), Value::Text(name.into()));
    let outcome = load("SELECT 7 AS id, 'seven' AS name", false);
    let rows = "SELECT id, name FROM numbered ORDER BY id";
    assert_eq!(run(rows), [row(7, "seven")], "{outcome}");
    let outcome = load(
        "SELECT * FROM (VALUES (7, 'VII'), (8, 'VIII')) v(id, name)",
        true,
    );
    assert_eq!(run(rows), [row(7, "VII"), row(8, "VIII")], "{outcome}");
    rt.block_on(async move { drop(container) });
}
