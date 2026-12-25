//! Nested SQL Server transactions stay usable until their outermost commit.

use crate::support;

use std::time::Duration;

use sqlr_core::{
    Change, Changeset, CsvOptions, Endpoint, Secrets, TableRef, TextFormat, TransferOptions,
    TransferSpec, Value,
};
use sqlr_engine::{
    DriverRegistry, Engine, JobOutcome, QueryStatus, SessionKey, SessionStatus, TxPhase,
};
use support::{config, dev, no_repaint, wait_until};

const TIMEOUT: Duration = Duration::from_secs(30);

fn run(engine: &Engine, key: &SessionKey, sql: &str) -> Vec<Vec<Value>> {
    let q = engine.execute_in(key, None, sql.into(), 100);
    assert!(wait_until(TIMEOUT, || engine
        .result(q)
        .is_some_and(|r| { r.read().status != QueryStatus::Running })));
    let result = engine.result(q).unwrap();
    let result = result.read();
    assert!(
        matches!(result.status, QueryStatus::Ready { .. }),
        "{sql}: {:?}",
        result.status
    );
    (0..result.rows.row_count())
        .map(|r| {
            (0..result.rows.columns().len())
                .map(|c| Value::from_cell(result.rows.cell(r, c).unwrap()))
                .collect()
        })
        .collect()
}

fn engine() -> Engine {
    let (host, port) = support::endpoint("MSSQL");
    let mut drivers = DriverRegistry::default();
    drivers.register(sqlr_driver_mssql::SqlServerDriver::new());
    let engine = Engine::new(drivers, no_repaint());
    for id in ["writer", "observer"] {
        let cfg = sqlr_core::ConnectionConfig {
            values: [
                ("host".into(), host.clone()),
                ("port".into(), port.to_string()),
                ("database".into(), "master".into()),
                ("user".into(), "sa".into()),
                ("encryption".into(), "not_supported".into()),
                ("trust_server_certificate".into(), "true".into()),
            ]
            .into(),
            ..config(id, "sqlserver")
        };
        engine.connect(
            cfg,
            Secrets([("password".into(), "yourStrong(!)Password".into())].into()),
            dev(),
        );
        assert!(wait_until(TIMEOUT, || matches!(
            engine.session_status(id),
            Some(SessionStatus::Connected(_))
        )));
    }
    engine
}

#[test]
fn nested_commits_keep_the_outer_transaction_available_to_the_toolbar() {
    sqlr_testkit::skip_container_tests!();
    let _lock = sqlr_testkit::TestLock::acquire("mssql");
    let engine = engine();
    let key = SessionKey::meta("writer");
    let observer = SessionKey::meta("observer");
    let name = sqlr_testkit::unique_name("nested_tx");
    run(
        &engine,
        &key,
        &format!("CREATE TABLE dbo.[{name}] (id INT)"),
    );
    run(&engine, &key, "BEGIN TRANSACTION");
    engine.savepoint(&key, "outer_sp".into());
    run(&engine, &key, "BEGIN TRANSACTION");
    run(&engine, &key, "BEGIN TRANSACTION");
    run(
        &engine,
        &key,
        &format!("INSERT INTO dbo.[{name}] VALUES (1)"),
    );
    run(&engine, &key, "COMMIT");
    assert_eq!(
        run(&engine, &key, "SELECT @@TRANCOUNT"),
        vec![vec![Value::Int(2)]]
    );
    let tx = engine.transaction(&key).unwrap();
    assert_eq!(
        tx.phase,
        TxPhase::Open,
        "an inner COMMIT must keep the toolbar enabled"
    );
    assert!(tx.wrote);
    assert_eq!(tx.savepoints, ["outer_sp"]);

    engine.commit(&key);
    assert_eq!(
        run(&engine, &key, "SELECT @@TRANCOUNT"),
        vec![vec![Value::Int(1)]]
    );
    assert_eq!(engine.transaction(&key).unwrap().phase, TxPhase::Open);
    engine.commit(&key);
    assert_eq!(
        run(&engine, &key, "SELECT @@TRANCOUNT"),
        vec![vec![Value::Int(0)]]
    );
    assert_eq!(engine.transaction(&key).unwrap().phase, TxPhase::Idle);
    assert_eq!(
        run(&engine, &observer, &format!("SELECT id FROM dbo.[{name}]")),
        vec![vec![Value::Int(1)]]
    );
    run(&engine, &key, &format!("DROP TABLE dbo.[{name}]"));
}

#[test]
fn rollback_clears_every_nested_level_before_the_next_transaction() {
    sqlr_testkit::skip_container_tests!();
    let _lock = sqlr_testkit::TestLock::acquire("mssql");
    let engine = engine();
    let key = SessionKey::meta("writer");
    let observer = SessionKey::meta("observer");
    let name = sqlr_testkit::unique_name("nested_rollback");
    run(
        &engine,
        &key,
        &format!("CREATE TABLE dbo.[{name}] (id INT)"),
    );
    for toolbar in [false, true] {
        run(&engine, &key, "BEGIN TRANSACTION");
        run(&engine, &key, "BEGIN TRANSACTION");
        run(
            &engine,
            &key,
            &format!("INSERT INTO dbo.[{name}] VALUES (1)"),
        );
        if toolbar {
            engine.rollback(&key);
        } else {
            run(&engine, &key, "ROLLBACK");
        }
        assert_eq!(
            run(&engine, &key, "SELECT @@TRANCOUNT"),
            vec![vec![Value::Int(0)]]
        );
        assert_eq!(engine.transaction(&key).unwrap().phase, TxPhase::Idle);
        assert!(run(&engine, &observer, &format!("SELECT id FROM dbo.[{name}]")).is_empty());
        run(&engine, &key, "BEGIN TRANSACTION");
        run(
            &engine,
            &key,
            &format!("INSERT INTO dbo.[{name}] VALUES (2)"),
        );
        engine.commit(&key);
        assert_eq!(
            run(&engine, &key, "SELECT @@TRANCOUNT"),
            vec![vec![Value::Int(0)]]
        );
        assert_eq!(engine.transaction(&key).unwrap().phase, TxPhase::Idle);
        assert_eq!(
            run(&engine, &observer, &format!("SELECT id FROM dbo.[{name}]")),
            vec![vec![Value::Int(2)]]
        );
        run(&engine, &key, &format!("DELETE FROM dbo.[{name}]"));
    }
    run(&engine, &key, &format!("DROP TABLE dbo.[{name}]"));
}

#[test]
fn begin_end_blocks_do_not_add_a_transaction_level() {
    sqlr_testkit::skip_container_tests!();
    let _lock = sqlr_testkit::TestLock::acquire("mssql");
    let engine = engine();
    let key = SessionKey::meta("writer");
    let observer = SessionKey::meta("observer");
    let name = sqlr_testkit::unique_name("block_tx");
    run(
        &engine,
        &key,
        &format!("CREATE TABLE dbo.[{name}] (id INT)"),
    );
    run(
        &engine,
        &key,
        &format!("INSERT INTO dbo.[{name}] VALUES (1)"),
    );
    run(&engine, &key, "BEGIN TRANSACTION");
    run(
        &engine,
        &key,
        &format!("BEGIN UPDATE dbo.[{name}] SET id = 2; END"),
    );
    run(&engine, &key, "COMMIT");
    assert_eq!(
        run(&engine, &key, "SELECT @@TRANCOUNT"),
        vec![vec![Value::Int(0)]]
    );
    assert_eq!(engine.transaction(&key).unwrap().phase, TxPhase::Idle);
    assert_eq!(
        run(&engine, &observer, &format!("SELECT id FROM dbo.[{name}]")),
        vec![vec![Value::Int(2)]]
    );
    run(&engine, &key, &format!("DROP TABLE dbo.[{name}]"));
}

/// A load that brings its own ids keeps them, with and without an upsert, and leaves the
/// session as it was.
#[test]
fn a_load_writes_the_ids_of_an_identity_column() {
    sqlr_testkit::skip_container_tests!();
    let _lock = sqlr_testkit::TestLock::acquire("mssql");
    let engine = engine();
    let key = SessionKey::meta("writer");
    let from = sqlr_testkit::unique_name("ids_from");
    let to = sqlr_testkit::unique_name("ids_to");
    for name in [&from, &to] {
        run(
            &engine,
            &key,
            &format!("CREATE TABLE dbo.[{name}] (id INT IDENTITY PRIMARY KEY, name VARCHAR(20))"),
        );
    }
    run(
        &engine,
        &key,
        &format!(
            "SET IDENTITY_INSERT dbo.[{from}] ON; \
             INSERT INTO dbo.[{from}] (id, name) VALUES (101, 'Grace'), (102, 'Kurt'); \
             SET IDENTITY_INSERT dbo.[{from}] OFF"
        ),
    );
    let table = |name: &str| sqlr_core::Endpoint::Table {
        conn: "writer".into(),
        table: sqlr_core::TableRef {
            database: None,
            schema: Some("dbo".into()),
            name: name.into(),
        },
    };
    for upsert_key in [None, Some(vec!["id".to_string()])] {
        let job = engine.transfer(sqlr_core::TransferSpec {
            source: table(&from),
            target: table(&to),
            mapping: Vec::new(),
            options: sqlr_core::TransferOptions {
                upsert_key,
                ..Default::default()
            },
        });
        assert!(wait_until(TIMEOUT, || engine
            .job(job)
            .is_some_and(|j| j.outcome.is_some())));
        let outcome = engine.job(job).unwrap().outcome.unwrap();
        assert!(
            matches!(
                outcome,
                sqlr_engine::JobOutcome::Imported { written: 2, .. }
            ),
            "{outcome:?}"
        );
    }
    // The server numbers the next row again.
    run(
        &engine,
        &key,
        &format!("INSERT INTO dbo.[{to}] (name) VALUES ('Ada')"),
    );
    assert_eq!(
        run(
            &engine,
            &key,
            &format!("SELECT id FROM dbo.[{to}] ORDER BY id")
        ),
        [101, 102, 103].map(|id| vec![Value::Int(id)])
    );
    for name in [&from, &to] {
        run(&engine, &key, &format!("DROP TABLE dbo.[{name}]"));
    }
}

/// `nvarchar` without a length is one character, and `decimal` has no decimals.
#[test]
fn a_new_table_gets_the_declared_types_of_its_source() {
    sqlr_testkit::skip_container_tests!();
    let _lock = sqlr_testkit::TestLock::acquire("mssql");
    let engine = engine();
    let key = SessionKey::meta("writer");
    let from = sqlr_testkit::unique_name("typed_from");
    let to = sqlr_testkit::unique_name("typed_to");
    run(
        &engine,
        &key,
        &format!("CREATE TABLE dbo.[{from}] (name NVARCHAR(40), total DECIMAL(12,3))"),
    );
    run(
        &engine,
        &key,
        &format!("INSERT INTO dbo.[{from}] VALUES (N'Zoë Müller', 12.345)"),
    );
    let table = |name: &str| sqlr_core::TableRef {
        database: None,
        schema: Some("dbo".into()),
        name: name.into(),
    };
    let job = engine.transfer(sqlr_core::TransferSpec {
        source: sqlr_core::Endpoint::Table {
            conn: "writer".into(),
            table: table(&from),
        },
        target: sqlr_core::Endpoint::NewTable {
            conn: "writer".into(),
            table: table(&to),
            ddl: None,
        },
        mapping: Vec::new(),
        options: Default::default(),
    });
    assert!(wait_until(TIMEOUT, || engine
        .job(job)
        .is_some_and(|j| j.outcome.is_some())));
    let outcome = engine.job(job).unwrap().outcome.unwrap();
    assert!(
        matches!(
            outcome,
            sqlr_engine::JobOutcome::Imported { written: 1, .. }
        ),
        "{outcome:?}"
    );
    assert_eq!(
        run(
            &engine,
            &key,
            &format!(
                "SELECT t.name, c.max_length, c.scale FROM sys.columns c \
                 JOIN sys.types t ON t.user_type_id = c.user_type_id \
                 WHERE c.object_id = OBJECT_ID('dbo.{to}') ORDER BY c.column_id"
            )
        ),
        [
            vec![
                Value::Text("nvarchar".into()),
                Value::Int(80),
                Value::Int(0)
            ],
            vec![Value::Text("decimal".into()), Value::Int(9), Value::Int(3)],
        ]
    );
    for name in [&from, &to] {
        run(&engine, &key, &format!("DROP TABLE dbo.[{name}]"));
    }
}

/// Runs `sql`, which must fail, and returns what the engine said about it.
fn fails(engine: &Engine, key: &SessionKey, sql: &str) -> Vec<String> {
    let q = engine.execute_in(key, None, sql.into(), 1000);
    assert!(wait_until(TIMEOUT, || engine
        .result(q)
        .is_some_and(|r| { r.read().status != QueryStatus::Running })));
    let result = engine.result(q).unwrap();
    let result = result.read();
    assert!(
        matches!(result.status, QueryStatus::Failed(_)),
        "{sql}: {:?}",
        result.status
    );
    result.messages.iter().map(|m| m.text.clone()).collect()
}

/// SQL Server ends the whole transaction on some errors (a failed conversion, a check of
/// JSON text). A transaction shown as open after that would let the next writes commit by
/// themselves.
#[test]
fn a_transaction_the_server_rolled_back_is_not_shown_as_open() {
    sqlr_testkit::skip_container_tests!();
    let _lock = sqlr_testkit::TestLock::acquire("mssql");
    let engine = engine();
    let key = SessionKey::meta("writer");
    let name = sqlr_testkit::unique_name("server_rollback");
    run(
        &engine,
        &key,
        &format!("CREATE TABLE dbo.[{name}] (id INT PRIMARY KEY, n VARCHAR(20))"),
    );
    let insert = format!("INSERT INTO dbo.[{name}] VALUES (1, 'x')");
    let bad = format!("UPDATE dbo.[{name}] SET id = CONVERT(INT, n)");
    let bad_read = format!("SELECT CONVERT(INT, n) FROM dbo.[{name}]");
    for failing in [&bad, &bad_read] {
        run(&engine, &key, "BEGIN TRANSACTION");
        run(&engine, &key, &insert);
        let said = fails(&engine, &key, failing);
        assert!(
            said.iter()
                .any(|m| m.contains("rolled back the whole transaction")),
            "{said:?}"
        );
        assert_eq!(engine.transaction(&key).unwrap().phase, TxPhase::Idle);
        let notices = engine.take_notices().join("\n");
        assert!(
            notices.contains("rolled back the whole transaction on writer"),
            "the insert is gone: {notices:?}"
        );
        assert!(run(&engine, &key, &format!("SELECT id FROM dbo.[{name}]")).is_empty());
    }
    // An error that leaves the transaction open leaves it open here too.
    run(&engine, &key, "BEGIN TRANSACTION");
    run(&engine, &key, &insert);
    fails(&engine, &key, &insert);
    assert_eq!(engine.transaction(&key).unwrap().phase, TxPhase::Open);

    // Pending edits: in the user's transaction, then in one of their own.
    let edit = || {
        let job = engine.apply_changeset(
            &key,
            Changeset {
                table: TableRef {
                    database: None,
                    schema: Some("dbo".into()),
                    name: name.clone(),
                },
                key_columns: vec!["id".into()],
                changes: vec![Change::Update {
                    key: vec![Value::Int(1)],
                    column: "id".into(),
                    value: Value::Text("x".into()),
                }],
            },
        );
        assert!(wait_until(TIMEOUT, || engine
            .job(job)
            .is_some_and(|j| j.outcome.is_some())));
        engine.job(job).unwrap().outcome.unwrap()
    };
    let _ = engine.take_notices();
    let outcome = edit();
    let notices = engine.take_notices().join("\n");
    assert_eq!(
        engine.transaction(&key).unwrap().phase,
        TxPhase::Idle,
        "{outcome:?} {notices}"
    );
    assert!(
        notices.contains("rolled back the whole transaction"),
        "{notices}"
    );
    run(&engine, &key, &insert);
    edit();
    assert_eq!(engine.take_notices(), Vec::<String>::new());
    assert_eq!(
        run(&engine, &key, "SELECT @@TRANCOUNT"),
        vec![vec![Value::Int(0)]]
    );
    run(&engine, &key, &format!("DROP TABLE dbo.[{name}]"));
}

/// A value this server cannot convert ends the whole transaction, savepoints included: the
/// load finds such a row before it writes it.
#[test]
fn a_load_skips_a_row_whose_value_does_not_convert() {
    sqlr_testkit::skip_container_tests!();
    let _lock = sqlr_testkit::TestLock::acquire("mssql");
    let engine = engine();
    let key = SessionKey::meta("writer");
    let name = sqlr_testkit::unique_name("skip_rows");
    run(
        &engine,
        &key,
        &format!("CREATE TABLE dbo.[{name}] (id INT, credit MONEY, code UNIQUEIDENTIFIER)"),
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rows.csv");
    let uid = "6f9619ff-8b86-d011-b42d-00c04fc964ff";
    let text = format!("id,credit,code\n1,10.25,{uid}\n2,abc,{uid}\n3,,\n4,5,no uuid\n5,1,{uid}\n");
    std::fs::write(&path, text).unwrap();
    let load = |skip_bad_rows: bool| {
        let job = engine.transfer(TransferSpec {
            source: Endpoint::File {
                path: path.clone(),
                format: TextFormat::Csv(CsvOptions::default()),
            },
            target: Endpoint::Table {
                conn: "writer".into(),
                table: TableRef {
                    database: None,
                    schema: Some("dbo".into()),
                    name: name.clone(),
                },
            },
            mapping: Vec::new(),
            options: TransferOptions {
                skip_bad_rows,
                ..Default::default()
            },
        });
        assert!(wait_until(TIMEOUT, || engine
            .job(job)
            .is_some_and(|j| j.outcome.is_some())));
        engine.job(job).unwrap().outcome.unwrap()
    };
    let outcome = load(true);
    let JobOutcome::Imported {
        written, rejected, ..
    } = &outcome
    else {
        panic!("{outcome:?}");
    };
    assert_eq!(*written, 3);
    let reasons: Vec<_> = rejected.iter().map(|(n, why)| (*n, why.as_str())).collect();
    assert_eq!(
        reasons,
        [
            (3, "The value does not fit credit (money)"),
            (5, "The value does not fit code (uniqueidentifier)")
        ]
    );
    let ids = format!("SELECT id FROM dbo.[{name}] ORDER BY id");
    let kept: Vec<Vec<Value>> = [1, 3, 5].map(|id| vec![Value::Int(id)]).into();
    assert_eq!(run(&engine, &key, &ids), kept);

    // What ends the transaction all the same is named by its own error, not by the failed
    // return to the savepoint.
    run(
        &engine,
        &key,
        &format!(
            "CREATE TRIGGER dbo.[tr_{name}] ON dbo.[{name}] AFTER INSERT AS \
             IF EXISTS (SELECT 1 FROM inserted WHERE id = 3) ROLLBACK"
        ),
    );
    let JobOutcome::Failed(e) = load(true) else {
        panic!("a load without its transaction went on");
    };
    assert!(e.message.starts_with("Line 4: "), "{e:?}");
    assert!(
        e.message.contains("the server ended the transaction"),
        "{e:?}"
    );
    assert_eq!(run(&engine, &key, &ids), kept);
    run(&engine, &key, &format!("DROP TABLE dbo.[{name}]"));
}
