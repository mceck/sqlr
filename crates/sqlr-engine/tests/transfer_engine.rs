//! The data-transfer pipeline between connections and files (§8.5), on SQLite files so it
//! needs no Docker.

use crate::support;

use std::path::{Path, PathBuf};

use sqlr_core::{
    ColumnMapping, ConnectionConfig, CsvOptions, Endpoint, NodePath, Secrets, TableRef, TextFormat,
    TransferOptions, TransferSpec, Transform, Value,
};
use sqlr_driver_sqlite::SqliteDriver;
use sqlr_engine::{
    DriverRegistry, Engine, JobId, JobOutcome, LoadState, QueryId, QueryStatus, SessionStatus,
};
use support::{TIMEOUT, config, dev, no_repaint, wait_until};

/// An engine with one SQLite connection per `(id, file)`.
fn engine_with(dbs: &[(&str, &Path)]) -> Engine {
    let mut drivers = DriverRegistry::default();
    drivers.register(SqliteDriver::new());
    let engine = Engine::new(drivers, no_repaint());
    for (id, path) in dbs {
        let cfg = ConnectionConfig {
            values: [("path".to_string(), path.display().to_string())].into(),
            ..config(id, "sqlite")
        };
        engine.connect(cfg, Secrets::default(), dev());
        assert!(wait_until(TIMEOUT, || matches!(
            engine.session_status(id),
            Some(SessionStatus::Connected(_))
        )));
    }
    engine
}

fn run(engine: &Engine, conn: &str, sql: &str) -> QueryId {
    let q = engine.execute(conn, sql.into(), 1_000_000);
    assert!(wait_until(TIMEOUT, || engine
        .result(q)
        .is_some_and(|r| r.read().status != QueryStatus::Running)));
    let status = engine.result(q).unwrap().read().status.clone();
    assert!(
        matches!(status, QueryStatus::Ready { more: false }),
        "{sql}: {status:?}"
    );
    q
}

fn rows(engine: &Engine, conn: &str, sql: &str) -> Vec<Vec<Value>> {
    let q = run(engine, conn, sql);
    let result = engine.result(q).unwrap();
    let r = result.read();
    (0..r.rows.row_count())
        .map(|row| {
            (0..r.rows.columns().len())
                .map(|col| Value::from_cell(r.rows.cell(row, col).unwrap()))
                .collect()
        })
        .collect()
}

fn finished(engine: &Engine, job: JobId) -> JobOutcome {
    assert!(
        wait_until(TIMEOUT * 6, || engine
            .job(job)
            .is_some_and(|j| j.outcome.is_some())),
        "the job never finished"
    );
    engine.job(job).unwrap().outcome.unwrap()
}

fn table(name: &str) -> TableRef {
    TableRef {
        database: None,
        schema: Some("main".into()),
        name: name.into(),
    }
}

fn t(s: &str) -> Value {
    Value::Text(s.into())
}

fn spec(source: Endpoint, target: Endpoint) -> TransferSpec {
    TransferSpec {
        source,
        target,
        mapping: Vec::new(),
        options: TransferOptions::default(),
    }
}

fn src_table() -> Endpoint {
    Endpoint::Table {
        conn: "a".into(),
        table: table("src"),
    }
}

/// Connections `a` (with `src`: ids 1–3) and `b`.
fn two_dbs(dir: &Path) -> Engine {
    let engine = engine_with(&[("a", &dir.join("a.db")), ("b", &dir.join("b.db"))]);
    run(
        &engine,
        "a",
        "CREATE TABLE src (id INTEGER PRIMARY KEY, name TEXT, score REAL)",
    );
    run(
        &engine,
        "a",
        "INSERT INTO src VALUES (1, '  ann ', 1.5), (2, 'bob', NULL), (3, '', 3.0)",
    );
    engine
}

#[test]
fn table_to_table_between_connections() {
    let dir = tempfile::tempdir().unwrap();
    let engine = two_dbs(dir.path());
    run(
        &engine,
        "b",
        "CREATE TABLE dst (id INTEGER PRIMARY KEY, name TEXT, score REAL)",
    );
    let job = engine.transfer(spec(
        src_table(),
        Endpoint::Table {
            conn: "b".into(),
            table: table("dst"),
        },
    ));
    match finished(&engine, job) {
        JobOutcome::Imported {
            read,
            written,
            rejected,
            ..
        } => {
            assert_eq!((read, written), (3, 3));
            assert!(rejected.is_empty());
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        rows(&engine, "b", "SELECT id, name, score FROM dst ORDER BY id"),
        vec![
            vec![Value::Int(1), t("  ann "), Value::Float(1.5)],
            vec![Value::Int(2), t("bob"), Value::Null],
            vec![Value::Int(3), t(""), Value::Float(3.0)],
        ]
    );
}

/// The explorer shows how many rows a table has: a load reads the nodes it shows again.
#[test]
fn a_load_browses_the_loaded_nodes_again() {
    let dir = tempfile::tempdir().unwrap();
    let engine = two_dbs(dir.path());
    run(
        &engine,
        "b",
        "CREATE TABLE dst (id INTEGER, name TEXT, score REAL)",
    );
    let main = NodePath(vec!["main".into(), "tables".into()]);
    let shown = |label: &str| match engine.children("b", &main) {
        Some(LoadState::Ready(nodes)) => format!("{nodes:?}").contains(label),
        _ => false,
    };
    engine.browse("b", main.clone());
    assert!(wait_until(TIMEOUT, || shown("dst")));
    // Seen only when the node is read again.
    let other = engine_with(&[("other", &dir.path().join("b.db"))]);
    run(&other, "other", "CREATE TABLE made_elsewhere (id INTEGER)");
    assert!(!shown("made_elsewhere"));

    let job = engine.transfer(spec(
        src_table(),
        Endpoint::Table {
            conn: "b".into(),
            table: table("dst"),
        },
    ));
    let outcome = finished(&engine, job);
    assert!(
        matches!(outcome, JobOutcome::Imported { written: 3, .. }),
        "{outcome:?}"
    );
    assert!(wait_until(TIMEOUT, || shown("made_elsewhere")));
}

/// A copy beside the table: the rows are read before any is written, also when the target is
/// part of the source query, and more than one chunk of them.
#[test]
fn a_transfer_on_one_connection_reads_everything_first() {
    let dir = tempfile::tempdir().unwrap();
    let engine = two_dbs(dir.path());
    run(
        &engine,
        "a",
        "INSERT INTO src WITH RECURSIVE n(i) AS (SELECT 4 UNION ALL SELECT i + 1 FROM n WHERE i < 25000) SELECT i, 'row', i FROM n",
    );
    let job = engine.transfer(spec(
        src_table(),
        Endpoint::NewTable {
            conn: "a".into(),
            table: table("copy"),
            ddl: None,
        },
    ));
    let outcome = finished(&engine, job);
    assert!(
        matches!(outcome, JobOutcome::Imported { written: 25000, .. }),
        "{outcome:?}"
    );
    let job = engine.transfer(spec(
        Endpoint::Query {
            conn: "a".into(),
            database: None,
            sql: "SELECT id + 25000 AS id, name, score FROM copy".into(),
        },
        Endpoint::Table {
            conn: "a".into(),
            table: table("copy"),
        },
    ));
    let outcome = finished(&engine, job);
    assert!(
        matches!(outcome, JobOutcome::Imported { written: 25000, .. }),
        "{outcome:?}"
    );
    assert_eq!(
        rows(&engine, "a", "SELECT count(*), max(id) FROM copy"),
        vec![vec![Value::Int(50000), Value::Int(50000)]]
    );
}

#[test]
fn a_new_table_is_created_from_the_source_columns() {
    let dir = tempfile::tempdir().unwrap();
    let engine = two_dbs(dir.path());
    let job = engine.transfer(spec(
        src_table(),
        Endpoint::NewTable {
            conn: "b".into(),
            table: table("copy"),
            ddl: None,
        },
    ));
    assert!(matches!(
        finished(&engine, job),
        JobOutcome::Imported { written: 3, .. }
    ));
    let columns = rows(
        &engine,
        "b",
        "SELECT name, type FROM pragma_table_info('copy')",
    );
    assert_eq!(
        columns,
        vec![
            vec![t("id"), t("INTEGER")],
            vec![t("name"), t("TEXT")],
            vec![t("score"), t("REAL")],
        ]
    );
    assert_eq!(
        rows(&engine, "b", "SELECT count(*) FROM copy")[0][0],
        Value::Int(3)
    );
}

#[test]
fn a_new_table_that_gets_no_row_is_dropped_again() {
    let dir = tempfile::tempdir().unwrap();
    let engine = two_dbs(dir.path());
    let to = |ddl: &str| {
        spec(
            src_table(),
            Endpoint::NewTable {
                conn: "b".into(),
                table: table("copy"),
                ddl: Some(ddl.into()),
            },
        )
    };
    let tables = |engine: &Engine| {
        rows(
            engine,
            "b",
            "SELECT count(*) FROM sqlite_master WHERE name = 'copy'",
        )[0][0]
            .clone()
    };
    let refuses = "CREATE TABLE copy (id INTEGER, name TEXT CHECK (name <> 'bob'), score REAL)";
    let job = engine.transfer(to(refuses));
    assert!(matches!(finished(&engine, job), JobOutcome::Failed(_)));
    assert_eq!(tables(&engine), Value::Int(0));

    // The same transfer runs again once the statement is right.
    let job = engine.transfer(to("CREATE TABLE copy (id INTEGER, name TEXT, score REAL)"));
    assert!(matches!(
        finished(&engine, job),
        JobOutcome::Imported { written: 3, .. }
    ));

    // A table that was there before is not the transfer's to drop.
    run(&engine, "b", "CREATE UNIQUE INDEX one ON copy (id)");
    let job = engine.transfer(to("CREATE TABLE IF NOT EXISTS copy (id INTEGER)"));
    assert!(matches!(finished(&engine, job), JobOutcome::Failed(_)));
    assert_eq!(tables(&engine), Value::Int(1));
}

#[test]
fn a_new_table_follows_the_mapping() {
    let dir = tempfile::tempdir().unwrap();
    let engine = two_dbs(dir.path());
    let mut s = spec(
        src_table(),
        Endpoint::NewTable {
            conn: "b".into(),
            table: table("renamed"),
            ddl: None,
        },
    );
    // `id` becomes `key`, `name` keeps its name with a forced type, `score` is skipped.
    s.mapping = vec![
        ColumnMapping::new(0, Some("key".into())),
        ColumnMapping {
            target_type: Some("VARCHAR(30)".into()),
            ..ColumnMapping::new(1, Some("name".into()))
        },
        ColumnMapping::new(2, None),
    ];
    let job = engine.transfer(s);
    assert!(matches!(
        finished(&engine, job),
        JobOutcome::Imported { written: 3, .. }
    ));
    assert_eq!(
        rows(
            &engine,
            "b",
            "SELECT name, type FROM pragma_table_info('renamed')"
        ),
        vec![
            vec![t("key"), t("INTEGER")],
            vec![t("name"), t("VARCHAR(30)")]
        ]
    );
    assert_eq!(
        rows(&engine, "b", "SELECT key, name FROM renamed ORDER BY key")[1],
        vec![Value::Int(2), t("bob")]
    );
}

#[test]
fn an_edited_ddl_replaces_the_generated_one() {
    let dir = tempfile::tempdir().unwrap();
    let engine = two_dbs(dir.path());
    let job = engine.transfer(spec(
        src_table(),
        Endpoint::NewTable {
            conn: "b".into(),
            table: table("copy"),
            ddl: Some("CREATE TABLE \"copy\" (id INTEGER PRIMARY KEY, name TEXT NOT NULL DEFAULT 'x', score REAL, extra TEXT)".into()),
        },
    ));
    finished(&engine, job);
    let names = rows(&engine, "b", "SELECT name FROM pragma_table_info('copy')");
    assert_eq!(
        names.len(),
        4,
        "the edited DDL's extra column exists: {names:?}"
    );
}

#[test]
fn a_query_source_with_a_second_statement_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let engine = two_dbs(dir.path());
    run(&engine, "b", "CREATE TABLE dst (id INTEGER PRIMARY KEY)");
    let job = engine.transfer(spec(
        Endpoint::Query {
            conn: "a".into(),
            database: None,
            sql: "SELECT id FROM src; DELETE FROM src".into(),
        },
        Endpoint::Table {
            conn: "b".into(),
            table: table("dst"),
        },
    ));
    let JobOutcome::Failed(e) = finished(&engine, job) else {
        panic!("a multi-statement source must be refused");
    };
    assert!(e.message.contains("only reads"), "{}", e.message);
    // The source was not touched.
    assert_eq!(
        rows(&engine, "a", "SELECT count(*) FROM src"),
        vec![vec![Value::Int(3)]]
    );
}

#[test]
fn a_query_is_a_source_and_truncate_then_load_replaces_rows() {
    let dir = tempfile::tempdir().unwrap();
    let engine = two_dbs(dir.path());
    run(
        &engine,
        "b",
        "CREATE TABLE dst (id INTEGER PRIMARY KEY, name TEXT, score REAL)",
    );
    run(&engine, "b", "INSERT INTO dst VALUES (99, 'old', 0)");
    let mut s = spec(
        Endpoint::Query {
            conn: "a".into(),
            database: None,
            sql: "SELECT id, name, score FROM src WHERE id < 3".into(),
        },
        Endpoint::Table {
            conn: "b".into(),
            table: table("dst"),
        },
    );
    s.options.truncate_first = true;
    let job = engine.transfer(s);
    assert!(matches!(
        finished(&engine, job),
        JobOutcome::Imported { written: 2, .. }
    ));
    let ids = rows(&engine, "b", "SELECT id FROM dst ORDER BY id");
    assert_eq!(ids, vec![vec![Value::Int(1)], vec![Value::Int(2)]]);
}

#[test]
fn upsert_by_key_updates_and_inserts() {
    let dir = tempfile::tempdir().unwrap();
    let engine = two_dbs(dir.path());
    run(
        &engine,
        "b",
        "CREATE TABLE dst (id INTEGER PRIMARY KEY, name TEXT, score REAL)",
    );
    run(
        &engine,
        "b",
        "INSERT INTO dst VALUES (2, 'stale', 9.0), (50, 'keep', 1.0)",
    );
    let mut s = spec(
        src_table(),
        Endpoint::Table {
            conn: "b".into(),
            table: table("dst"),
        },
    );
    s.options.upsert_key = Some(vec!["id".into()]);
    let job = engine.transfer(s);
    assert!(matches!(
        finished(&engine, job),
        JobOutcome::Imported { written: 3, .. }
    ));
    assert_eq!(
        rows(&engine, "b", "SELECT id, name FROM dst ORDER BY id"),
        vec![
            vec![Value::Int(1), t("  ann ")],
            vec![Value::Int(2), t("bob")],
            vec![Value::Int(3), t("")],
            vec![Value::Int(50), t("keep")],
        ]
    );
}

#[test]
fn mapping_converts_types_and_applies_transforms() {
    let dir = tempfile::tempdir().unwrap();
    let engine = two_dbs(dir.path());
    run(
        &engine,
        "b",
        "CREATE TABLE dst (id INTEGER, name TEXT, score TEXT, tag TEXT)",
    );
    let mut s = spec(
        src_table(),
        Endpoint::Table {
            conn: "b".into(),
            table: table("dst"),
        },
    );
    s.mapping = vec![
        ColumnMapping::new(0, Some("id".into())),
        ColumnMapping {
            transform: Some(Transform::Trim),
            ..ColumnMapping::new(1, Some("name".into()))
        },
        ColumnMapping {
            transform: Some(Transform::Upper),
            ..ColumnMapping::new(2, Some("score".into()))
        },
        ColumnMapping {
            source: 1,
            target: Some("tag".into()),
            target_type: None,
            transform: Some(Transform::NullIfEmpty),
        },
    ];
    let job = engine.transfer(s);
    assert!(matches!(
        finished(&engine, job),
        JobOutcome::Imported { written: 3, .. }
    ));
    let got = rows(&engine, "b", "SELECT name, tag FROM dst ORDER BY id");
    // Trim cleans the name; NullIfEmpty only nulls blank text and keeps "  ann " as is.
    assert_eq!(got[0], vec![t("ann"), t("  ann ")]);
    assert_eq!(got[2], vec![t(""), Value::Null]);

    // A constant fills a column whatever the source holds.
    run(&engine, "b", "DELETE FROM dst");
    let mut s = spec(
        src_table(),
        Endpoint::Table {
            conn: "b".into(),
            table: table("dst"),
        },
    );
    s.mapping = vec![
        ColumnMapping::new(0, Some("id".into())),
        ColumnMapping {
            transform: Some(Transform::Constant("fixed".into())),
            ..ColumnMapping::new(1, Some("tag".into()))
        },
    ];
    let job = engine.transfer(s);
    finished(&engine, job);
    let got = rows(&engine, "b", "SELECT DISTINCT tag FROM dst");
    assert_eq!(got, vec![vec![t("fixed")]]);
}

#[test]
fn disable_constraints_loads_orphans_and_restores_the_setting() {
    let dir = tempfile::tempdir().unwrap();
    let engine = two_dbs(dir.path());
    run(&engine, "b", "CREATE TABLE parent (id INTEGER PRIMARY KEY)");
    run(
        &engine,
        "b",
        "CREATE TABLE dst (id INTEGER PRIMARY KEY, name TEXT, score REAL, \
         p INTEGER REFERENCES parent(id))",
    );
    let target = || Endpoint::Table {
        conn: "b".into(),
        table: table("dst"),
    };
    let mut s = spec(
        Endpoint::Query {
            conn: "a".into(),
            database: None,
            sql: "SELECT id, name, score, id AS p FROM src".into(),
        },
        target(),
    );
    s.options.disable_constraints = true;
    let job = engine.transfer(s);
    assert!(matches!(
        finished(&engine, job),
        JobOutcome::Imported { written: 3, .. }
    ));
    let enforced = rows(&engine, "b", "PRAGMA foreign_keys");
    assert_eq!(
        enforced[0][0],
        Value::Int(1),
        "foreign keys are enforced again"
    );

    // Without the option the orphans are refused.
    run(&engine, "b", "DELETE FROM dst");
    let s = spec(
        Endpoint::Query {
            conn: "a".into(),
            database: None,
            sql: "SELECT id, name, score, id AS p FROM src".into(),
        },
        target(),
    );
    let job = engine.transfer(s);
    assert!(matches!(finished(&engine, job), JobOutcome::Failed(_)));
    assert_eq!(
        rows(&engine, "b", "SELECT count(*) FROM dst")[0][0],
        Value::Int(0)
    );
}

#[test]
fn rejected_rows_are_written_to_a_file() {
    let dir = tempfile::tempdir().unwrap();
    let engine = two_dbs(dir.path());
    run(
        &engine,
        "b",
        "CREATE TABLE dst (id INTEGER PRIMARY KEY, name TEXT NOT NULL, score REAL)",
    );
    run(&engine, "b", "INSERT INTO dst VALUES (2, 'taken', 0)");
    let rejected = dir.path().join("rejected.csv");
    let mut s = spec(
        Endpoint::Query {
            conn: "a".into(),
            database: None,
            sql: "SELECT id, name, score FROM src".into(),
        },
        Endpoint::Table {
            conn: "b".into(),
            table: table("dst"),
        },
    );
    s.options.skip_bad_rows = true;
    s.options.rejected_file = Some(rejected.clone());
    let job = engine.transfer(s);
    match finished(&engine, job) {
        JobOutcome::Imported {
            read,
            written,
            rejected: bad,
            ..
        } => {
            assert_eq!((read, written), (3, 2));
            assert_eq!(bad.len(), 1);
        }
        other => panic!("{other:?}"),
    }
    let text = std::fs::read_to_string(&rejected).unwrap();
    assert!(text.starts_with("line,reason,"), "{text}");
    assert!(
        text.contains("bob"),
        "the rejected row's values are kept: {text}"
    );
}

#[test]
fn probing_a_source_reports_columns_types_and_the_first_rows() {
    let dir = tempfile::tempdir().unwrap();
    let engine = two_dbs(dir.path());
    // 150 rows: the probe stops at 100.
    run(&engine, "a", "CREATE TABLE many (id INTEGER, label TEXT)");
    let values: Vec<String> = (0..150).map(|i| format!("({i}, 'n{i}')")).collect();
    run(
        &engine,
        "a",
        &format!("INSERT INTO many VALUES {}", values.join(",")),
    );

    let probe = |source: Endpoint| {
        let job = engine.probe_source(source, TransferOptions::default());
        match finished(&engine, job) {
            JobOutcome::Probed(probe) => probe,
            other => panic!("{other:?}"),
        }
    };
    let table = probe(Endpoint::Table {
        conn: "a".into(),
        table: table("many"),
    });
    let columns: Vec<(&str, &str)> = table
        .columns
        .iter()
        .map(|c| (c.name.as_str(), c.type_name.as_str()))
        .collect();
    assert_eq!(columns, [("id", "INTEGER"), ("label", "TEXT")]);
    assert_eq!(table.rows.len(), 100);
    assert_eq!(table.rows[1], vec![Value::Int(1), t("n1")]);

    let query = probe(Endpoint::Query {
        conn: "a".into(),
        database: None,
        sql: "SELECT id FROM src ORDER BY id".into(),
    });
    assert_eq!(query.rows.len(), 3);

    let csv = dir.path().join("p.csv");
    std::fs::write(&csv, "x,y\n1,2\n").unwrap();
    let file = probe(csv_source(csv));
    assert_eq!(
        file.columns
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        ["x", "y"]
    );
    assert_eq!(file.rows, vec![vec![t("1"), t("2")]]);

    // A workbook lists its sheets.
    let book = dir.path().join("b.xlsx");
    {
        let mut workbook = rust_xlsxwriter::Workbook::new();
        workbook.add_worksheet().set_name("First").unwrap();
        let second = workbook.add_worksheet();
        second.set_name("Second").unwrap();
        second.write_string(0, 0, "h").unwrap();
        second.write_string(1, 0, "v").unwrap();
        workbook.save(&book).unwrap();
    }
    let sheets = probe(Endpoint::Workbook {
        path: book,
        sheet: Some("Second".into()),
        header: true,
    });
    assert_eq!(sheets.sheets, ["First", "Second"]);
    assert_eq!(sheets.rows, vec![vec![t("v")]]);
}

#[test]
fn the_rejected_file_is_complete_when_the_load_stops() {
    let dir = tempfile::tempdir().unwrap();
    let engine = two_dbs(dir.path());
    // Every id of the source is taken already: all three rows conflict.
    run(
        &engine,
        "b",
        "CREATE TABLE dst (id INTEGER PRIMARY KEY, name TEXT, score REAL)",
    );
    run(
        &engine,
        "b",
        "INSERT INTO dst VALUES (1, 'a', 0), (2, 'b', 0), (3, 'c', 0)",
    );
    let rejected = dir.path().join("rejected.csv");
    let mut s = spec(
        Endpoint::Query {
            conn: "a".into(),
            database: None,
            sql: "SELECT id, name, score FROM src ORDER BY id".into(),
        },
        Endpoint::Table {
            conn: "b".into(),
            table: table("dst"),
        },
    );
    s.options.skip_bad_rows = true;
    s.options.max_rejected = Some(1);
    s.options.rejected_file = Some(rejected.clone());
    let job = engine.transfer(s);
    let JobOutcome::Failed(e) = finished(&engine, job) else {
        panic!("the load stops after too many rejected rows");
    };
    assert!(
        e.message.contains("Stopped after 1 rejected row"),
        "{}",
        e.message
    );
    let text = std::fs::read_to_string(&rejected).unwrap();
    assert_eq!(
        text.lines().count(),
        2,
        "header and the rejected row: {text}"
    );
}

#[test]
fn the_default_stops_a_load_after_one_thousand_rejected_rows() {
    let dir = tempfile::tempdir().unwrap();
    let engine = two_dbs(dir.path());
    run(
        &engine,
        "b",
        "CREATE TABLE dst (id INTEGER PRIMARY KEY, name TEXT, score REAL)",
    );
    // A thousand and one more rows on both sides, all conflicting.
    for conn in ["a", "b"] {
        let table = if conn == "a" { "src" } else { "dst" };
        run(
            &engine,
            conn,
            &format!(
                "WITH RECURSIVE c(x) AS (SELECT 1000 UNION ALL SELECT x + 1 FROM c WHERE x < 2000) \
                 INSERT INTO {table} SELECT x, 'n', 0 FROM c"
            ),
        );
    }
    let mut s = spec(
        Endpoint::Query {
            conn: "a".into(),
            database: None,
            sql: "SELECT id, name, score FROM src ORDER BY id".into(),
        },
        Endpoint::Table {
            conn: "b".into(),
            table: table("dst"),
        },
    );
    s.options.skip_bad_rows = true;
    let job = engine.transfer(s);
    let JobOutcome::Failed(e) = finished(&engine, job) else {
        panic!("the load must stop at the default rejected-row limit");
    };
    assert!(
        e.message.contains("Stopped after 1000 rejected rows"),
        "{}",
        e.message
    );
}

/// A CSV of `n` rows (`id,name`).
fn big_csv(dir: &Path, n: usize) -> PathBuf {
    let path = dir.join("big.csv");
    let mut text = String::from("id,name\n");
    for i in 0..n {
        text.push_str(&format!("{i},name {i}\n"));
    }
    std::fs::write(&path, text).unwrap();
    path
}

fn csv_source(path: PathBuf) -> Endpoint {
    Endpoint::File {
        path,
        format: TextFormat::Csv(CsvOptions::default()),
    }
}

fn cancel_midway(engine: &Engine, job: JobId) {
    assert!(wait_until(TIMEOUT * 6, || engine.job(job).is_some_and(
        |j| j.progress.rows >= 2_000 || j.outcome.is_some()
    )));
    engine.cancel_job(job);
}

#[test]
fn cancel_in_commit_once_mode_rolls_everything_back() {
    let dir = tempfile::tempdir().unwrap();
    let engine = two_dbs(dir.path());
    run(&engine, "b", "CREATE TABLE dst (id INTEGER, name TEXT)");
    let mut s = spec(
        csv_source(big_csv(dir.path(), 400_000)),
        Endpoint::Table {
            conn: "b".into(),
            table: table("dst"),
        },
    );
    s.options.batch = 100;
    let job = engine.transfer(s);
    cancel_midway(&engine, job);
    assert_eq!(finished(&engine, job), JobOutcome::Cancelled);
    assert_eq!(
        rows(&engine, "b", "SELECT count(*) FROM dst")[0][0],
        Value::Int(0)
    );
}

#[test]
fn per_batch_commits_never_wait_past_the_engine_batch_cap() {
    let dir = tempfile::tempdir().unwrap();
    let engine = two_dbs(dir.path());
    run(&engine, "b", "CREATE TABLE dst (id INTEGER, name TEXT)");
    let mut s = spec(
        csv_source(big_csv(dir.path(), 400_000)),
        Endpoint::Table {
            conn: "b".into(),
            table: table("dst"),
        },
    );
    // The dialog allows 100,000 rows per batch; reads still happen in 10,000-row batches.
    s.options.batch = 100_000;
    s.options.commit_per_batch = true;
    let job = engine.transfer(s);
    assert!(wait_until(TIMEOUT * 6, || engine.job(job).is_some_and(
        |j| j.progress.rows >= 25_000 || j.outcome.is_some()
    )));
    engine.cancel_job(job);
    assert_eq!(finished(&engine, job), JobOutcome::Cancelled);
    let kept = match rows(&engine, "b", "SELECT count(*) FROM dst")[0][0] {
        Value::Int(n) => n,
        ref other => panic!("{other:?}"),
    };
    assert!(
        kept >= 20_000 && kept % 10_000 == 0,
        "commits follow the 10,000-row engine batches: {kept} rows kept"
    );
}

#[test]
fn cancel_in_per_batch_mode_keeps_and_reports_committed_batches() {
    let dir = tempfile::tempdir().unwrap();
    let engine = two_dbs(dir.path());
    run(&engine, "b", "CREATE TABLE dst (id INTEGER, name TEXT)");
    let mut s = spec(
        csv_source(big_csv(dir.path(), 400_000)),
        Endpoint::Table {
            conn: "b".into(),
            table: table("dst"),
        },
    );
    s.options.batch = 100;
    s.options.commit_per_batch = true;
    let job = engine.transfer(s);
    cancel_midway(&engine, job);
    assert_eq!(finished(&engine, job), JobOutcome::Cancelled);
    let kept = match rows(&engine, "b", "SELECT count(*) FROM dst")[0][0] {
        Value::Int(n) => n,
        ref other => panic!("{other:?}"),
    };
    assert!(kept > 0 && kept % 100 == 0, "whole batches stay: {kept}");
    let state = engine.job(job).unwrap();
    assert_eq!(state.kept, kept as u64, "the job counts what it leaves");
    let log = state.log;
    assert!(
        log.iter()
            .any(|l| l.contains(&format!("{kept} rows committed"))),
        "the summary says how many rows stay: {log:?}"
    );
}
