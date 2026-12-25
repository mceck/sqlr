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
    let load_into = |table: &str, sql: &str, upsert: bool| {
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
                    name: table.into(),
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
    let load = |sql: &str, upsert: bool| load_into("numbered", sql, upsert);
    let row = |id, name: &str| (Value::Int(id), Value::Text(name.into()));
    let outcome = load("SELECT 7 AS id, 'seven' AS name", false);
    let rows = "SELECT id, name FROM numbered ORDER BY id";
    assert_eq!(run(rows), [row(7, "seven")], "{outcome}");
    let outcome = load(
        "SELECT * FROM (VALUES (7, 'VII'), (8, 'VIII')) v(id, name)",
        true,
    );
    assert_eq!(run(rows), [row(7, "VII"), row(8, "VIII")], "{outcome}");
    // The server numbers the next row after the ids the load brought, and the load says so.
    let next = "New rows go on from 9 in \\\"id\\\"";
    assert!(outcome.contains(next), "{outcome}");
    let added = run("INSERT INTO numbered (name) VALUES ('nine') RETURNING id, name");
    assert_eq!(added, [row(9, "nine")]);
    // Ids under the counter leave it where it is, and there is nothing to say.
    let outcome = load("SELECT 1 AS id, 'one' AS name", false);
    assert!(!outcome.contains("go on"), "{outcome}");
    let added = run("INSERT INTO numbered (name) VALUES ('ten') RETURNING id, name");
    assert_eq!(added, [row(10, "ten")]);
    // A serial column, and one that counts down.
    run("CREATE TABLE \"Se rial\" (\"I d\" serial PRIMARY KEY, name text)");
    let ids = "SELECT 4 AS \"I d\", 'four' AS name";
    let outcome = load_into("Se rial", ids, false);
    assert!(outcome.contains("New rows go on from 5"), "{outcome}");
    let added = run("INSERT INTO \"Se rial\" (name) VALUES ('five') RETURNING \"I d\", name");
    assert_eq!(added, [row(5, "five")]);
    run("CREATE TABLE down (id int GENERATED BY DEFAULT AS IDENTITY (INCREMENT BY -5), name text)");
    let outcome = load_into("down", "SELECT -21 AS id, 'low' AS name", false);
    assert!(outcome.contains("New rows go on from -26"), "{outcome}");
    let added = run("INSERT INTO down (name) VALUES ('lower') RETURNING id, name");
    assert_eq!(added, [row(-26, "lower")]);
    rt.block_on(async move { drop(container) });
}

/// A partition that lives in a third schema belongs to the source's table alone: the script
/// does not attach it to the target's, and the schemas then compare the same.
#[test]
fn a_compare_leaves_out_the_partitions_of_another_schema() {
    use sqlr_engine::JobOutcome;
    sqlr_testkit::skip_container_tests!("POSTGRES");
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (container, cfg, sec) = rt.block_on(support::pg());
    let conn = cfg.id.clone();
    let engine = connected(cfg, sec);
    let run = |sql: &str| {
        let q = engine.execute_in(&SessionKey::meta(&conn), None, sql.into(), 100);
        assert!(wait(&|| engine
            .result(q)
            .is_some_and(|r| r.read().status != QueryStatus::Running)));
        let status = engine.result(q).unwrap().read().status.clone();
        assert!(
            matches!(status, QueryStatus::Ready { .. }),
            "{sql}: {status:?}"
        );
    };
    for sql in [
        "CREATE SCHEMA cmp_a",
        "CREATE SCHEMA cmp_b",
        "CREATE SCHEMA cmp_c",
        "CREATE TABLE cmp_a.sales (id int, day date) PARTITION BY RANGE (day)",
        "CREATE TABLE cmp_a.s2025 PARTITION OF cmp_a.sales \
         FOR VALUES FROM ('2025-01-01') TO ('2026-01-01')",
        "CREATE TABLE cmp_c.s2027 PARTITION OF cmp_a.sales \
         FOR VALUES FROM ('2027-01-01') TO ('2028-01-01')",
    ] {
        run(sql);
    }
    let compared = || {
        let side = |schema: &str| (conn.clone(), None, schema.to_string());
        let job = engine.compare_schemas(side("cmp_a"), side("cmp_b"));
        assert!(wait(&|| engine
            .job(job)
            .is_some_and(|j| j.outcome.is_some())));
        match engine.job(job).unwrap().outcome {
            Some(JobOutcome::Compared { diffs, left_out }) => (diffs, left_out),
            other => panic!("{other:?}"),
        }
    };
    let (diffs, left_out) = compared();
    assert_eq!(left_out, ["cmp_c.s2027"]);
    let script = engine
        .migration_script(&conn, &diffs, &Default::default(), "")
        .unwrap();
    assert!(!script.contains("s2027"), "{script}");
    for sql in script.split(";\n").map(str::trim).filter(|s| !s.is_empty()) {
        run(sql);
    }
    assert_eq!(compared().0, Vec::new(), "after:\n{script}");
    rt.block_on(async move { drop(container) });
}

/// A load sends many rows in one statement, and still names each row the server refuses.
#[test]
fn a_load_writes_many_rows_at_once_and_names_the_bad_ones() {
    use sqlr_engine::JobOutcome;
    sqlr_testkit::skip_container_tests!("POSTGRES");
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (container, cfg, sec) = rt.block_on(support::pg());
    let conn = cfg.id.clone();
    let engine = connected(cfg, sec);
    let run = |sql: &str| {
        let q = engine.execute_in(&SessionKey::meta(&conn), None, sql.into(), 100);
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
        result.rows.cell(0, 0).map(Value::from_cell)
    };
    run("CREATE TABLE many (id int PRIMARY KEY, name text NOT NULL, at timestamptz, n numeric)");
    run("CREATE TABLE statements (n int)");
    run(
        "CREATE FUNCTION counted() RETURNS trigger LANGUAGE plpgsql AS \
         $$ BEGIN INSERT INTO statements VALUES (1); RETURN NULL; END $$",
    );
    run("CREATE TRIGGER c AFTER INSERT ON many FOR EACH STATEMENT EXECUTE FUNCTION counted()");
    let load = |rows: u32, skip_bad_rows: bool, upsert: bool| {
        let job = engine.transfer(TransferSpec {
            source: Endpoint::Query {
                conn: conn.clone(),
                database: None,
                // The rows 501 and 777 repeat the id before them.
                sql: format!(
                    "SELECT CASE WHEN i IN (501, 777) THEN i - 1 ELSE i END AS id, \
                     'n' || i AS name, now() AS at, i / 3.0 AS n FROM generate_series(1, {rows}) i"
                ),
            },
            target: Endpoint::Table {
                conn: conn.clone(),
                table: TableRef {
                    database: None,
                    schema: Some("public".into()),
                    name: "many".into(),
                },
            },
            mapping: Vec::new(),
            options: TransferOptions {
                skip_bad_rows,
                truncate_first: true,
                upsert_key: upsert.then(|| vec!["id".into()]),
                ..TransferOptions::default()
            },
        });
        assert!(wait(&|| engine
            .job(job)
            .is_some_and(|j| j.outcome.is_some())));
        engine.job(job).unwrap().outcome.unwrap()
    };
    let count = |sql: &str| match run(sql) {
        Some(Value::Int(n)) => n,
        other => panic!("{other:?}"),
    };
    // No bad row: a statement for a hundred rows.
    let outcome = load(450, false, false);
    assert!(
        matches!(outcome, JobOutcome::Imported { written: 450, .. }),
        "{outcome:?}"
    );
    assert_eq!(count("SELECT count(*) FROM many"), 450);
    assert_eq!(count("SELECT count(*) FROM statements"), 5);
    // The bad rows alone are left out, under their own numbers.
    let outcome = load(1000, true, false);
    let JobOutcome::Imported {
        read,
        written,
        rejected,
        ..
    } = outcome
    else {
        panic!("{outcome:?}")
    };
    assert_eq!((read, written), (1000, 998));
    assert_eq!(
        rejected.iter().map(|(line, _)| *line).collect::<Vec<_>>(),
        [501, 777]
    );
    assert_eq!(count("SELECT count(*) FROM many"), 998);
    assert_eq!(count("SELECT count(*) FROM many WHERE name = 'n501'"), 0);
    // Without skipping, the first one stops the load and is named.
    let outcome = load(1000, false, false);
    assert!(
        matches!(&outcome, JobOutcome::Failed(e) if e.message.starts_with("Row 501: ")),
        "{outcome:?}"
    );
    assert_eq!(count("SELECT count(*) FROM many"), 998);
    // One statement cannot update a row twice; two can.
    let outcome = load(1000, false, true);
    assert!(
        matches!(outcome, JobOutcome::Imported { written: 1000, .. }),
        "{outcome:?}"
    );
    assert_eq!(count("SELECT count(*) FROM many WHERE name = 'n501'"), 1);
    rt.block_on(async move { drop(container) });
}
